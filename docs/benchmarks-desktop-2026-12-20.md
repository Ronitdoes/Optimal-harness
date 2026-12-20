# End-to-End Harness Benchmarks: Optimal Desktop 0.1.8 vs fx, Pi, OMP, and OpenCode

**Date:** 2026-12-20 · **Measured window:** 2026-12-20 01:53:53–03:20:23 IST (2026-12-19T20:23:53Z to 2026-12-19T21:50:23Z) · **Wall time:** 1h 26m 30s

This document records the complete five-harness end-to-end benchmark run for the latest **Optimal desktop 0.1.8** build (`optimal-desktop.exe --automation-smoke`, built with `--features bench`) against **fx 0.0.20**, **Pi 1.6.0**, **OMP 19.1.1**, and **OpenCode 2.4.1** using the local scripted-model harness: methodology, configurations, fixtures, per-task metrics, tool-round timings, test-suite results, raw artifact locations, caveats, and findings.

> **Relationship to earlier runs.** This report covers the 2026-12-20 full five-harness run on Optimal desktop 0.1.8 (commit `b6d3901`, binary `67a90905…`). The previous desktop run on 2026-12-19 is in [benchmarks-desktop-2026-12-19.md](benchmarks-desktop-2026-12-19.md) (build `3ff0f218…`); the older standalone-CLI run is in [benchmarks.md](benchmarks.md). The benchmark harness uses the desktop automation host (`scripts/perf/run.py` + `scripts/perf/desktop_api.py`): fresh SQLite session per trial, DesktopAPI approvals, and desktop stop request for cancellation.

## 1. Headline Results

### Overall geometric mean (six shared tasks, milliseconds; lower is better)

Shared tasks: `explore`, `fix`, `git`, `history`, `parallel`, `refactor`. `cancel` is a separate diagnostic. `search` is excluded from the shared score because OMP was disqualified by its own 30-second grep timeout.

| Rank | Harness | Geomean (ms) | Ratio to Optimal | Relative speed vs Optimal |
|---:|---|---:|---:|---:|
| 1 | fx 0.0.20 (WSL2/Linux) | 37.35 | 0.30x | 3.32x faster than Optimal |
| 2 | Optimal desktop 0.1.8 | 124.05 | 1.00x | 1.00x (baseline) |
| 3 | Pi 1.6.0 | 683.63 | 5.51x | 5.51x slower than Optimal |
| 4 | OMP 19.1.1 | 1,735.08 | 13.99x | 13.99x slower than Optimal |
| 5 | OpenCode 2.4.1 | 5,289.51 | 42.64x | 42.64x slower than Optimal |

- **Against native Windows harnesses:** Optimal desktop's 124.05 ms geomean is 18.1% of the fastest native competitor (Pi 1.6.0, 683.63 ms) — 5.51x faster on geomean.
- **Including WSL2/Linux fx:** fx's 37.35 ms geomean is 3.32x faster than Optimal desktop's 124.05 ms in this cross-platform setup (see caveats in section 10). fx is fastest on all six shared tasks and `search`; Optimal desktop is fastest among the native Windows harnesses on all six shared tasks.

### Median total time matrix (ms, launch through exit; lower is better)

| Task | Optimal desktop 0.1.8 | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | OMP 19.1.1 | OpenCode 2.4.1 | Fastest |
|---|---:|---:|---:|---:|---:|---|
| Parallel reads | 95.18 | **27.09** | 652.20 | 1,488.35 | 5,056.23 | fx 0.0.20 (WSL2/Linux) |
| Bug fix | 113.56 | **32.43** | 662.69 | 1,525.84 | 5,115.21 | fx 0.0.20 (WSL2/Linux) |
| Ten-file refactor | 144.15 | **63.07** | 633.55 | 2,022.48 | 5,434.07 | fx 0.0.20 (WSL2/Linux) |
| Git inspection | 111.73 | **40.26** | 758.99 | 1,569.43 | 5,812.83 | fx 0.0.20 (WSL2/Linux) |
| History | 122.22 | **44.45** | 651.04 | 1,698.20 | 5,330.40 | fx 0.0.20 (WSL2/Linux) |
| Cancel diagnostic | 13.27 | **10.55** | 91.63 | 121.78 | 2,719.96 | fx 0.0.20 (WSL2/Linux) |
| Exploration | 171.28 | **27.36** | 754.45 | 2,228.88 | 5,029.55 | fx 0.0.20 (WSL2/Linux) |
| Large search | 3,203.07 | **199.48** | 3,429.83 | incomplete | 10,374.72 | fx 0.0.20 (WSL2/Linux) |

For the **Cancel diagnostic** row, the value is `cancel_ms` (signal/stop-request-to-exit), not launch-to-exit total time.

## 2. Measured Versions, Commit Pins, and Artifact Digests

| CLI | Version | Reference commit | Reference describe | Binary SHA-256 | Runtime / platform |
|---|---|---|---|---|---|
| optimal | 0.1.8 | `b6d3901d66f3dd71274991034ccb39d64af320b4` | `—` | `67a9090550cd3ce06add60a4d98e2c252ab7f0648ba12419dbe7e1f4ffd6310d` | Native Windows x64 (desktop host) |
| fx | fx 0.0.20 | `b066398686cfcecaf2089ce595cf29e7e8127412` | `v0.0.20-5244-gb066398686` | `8856f021ef2800962296f8771951b0582644b57d58dc7d32d4df8d0d2c66572d` | WSL2 Alpine 3.22.2 x86_64 (Linux 6.6.114.1-microsoft-standard-WSL2 x86_64); official static Linux x86_64 release |
| pi | 1.6.0 | `90ef46ffebe0df18275bbd49ef030e4972193776` | `—` | `e79626f2dd6f94aa45d30f3fa63cd84319a6eefcd150b353cfaf274366926774` | Native Windows x64 |
| omp | omp/19.1.1 | `03597e34f1ac039b9d0e2cb5bc3e296e6a8c5cd5` | `—` | `4e18f472975bb87f9b1992f1d5981b9a1403fd559cdb3eb96f1f1a7d709096ef` | Native Windows x64 |
| opencode | opencode v2.4.1 | `b0cda2010be9ee03ef2604a97f464d50b6246c8a` | `—` | `f3da11bf51ace25b86f52e20368d415451d200d6b48101d9f4e5d721b1d2020e` | Native Windows x64 |

- **Optimal desktop:** `optimal-desktop.exe` rebuilt with `--features bench` from clean commit `b6d3901d66f3dd71274991034ccb39d64af320b4` (workspace version `0.1.8`), SHA-256 `67a9090550cd3ce06add60a4d98e2c252ab7f0648ba12419dbe7e1f4ffd6310d`. A copy of this binary was snapshotted in the private benchmark path before trials to protect against concurrent rebuilds; target/perf/artifacts held the frozen copy during the run. The shared working tree had unrelated documentation edits at start (`dirty: true`), but source matched the clean commit; see caveats.
- **fx:** official v0.0.20 static Linux x86_64 release binary (SHA-256 `8856f021ef2800962296f8771951b0582644b57d58dc7d32d4df8d0d2c66572d`) executed at `/usr/local/bin/fx` inside the WSL2 Alpine distro `fxbench`. The `references/fx` checkout used for metadata is `b066398686cfcecaf2089ce595cf29e7e8127412` (`v0.0.20-5244-gb066398686`), 5,244 commits ahead of tag `v0.0.20` while `version.zig` still reports `0.0.20`; the tested binary is the official v0.0.20 release artifact, not a build of that HEAD commit.
- **Pi / OMP / OpenCode:** pinned reference checkouts match the installed releases and commit pins in `scripts/perf/run.py` (`REFERENCE_COMMITS`): Pi `90ef46ffebe0df18275bbd49ef030e4972193776`, OMP `03597e34f1ac039b9d0e2cb5bc3e296e6a8c5cd5`, OpenCode `b0cda2010be9ee03ef2604a97f464d50b6246c8a`.

### Host and environment

| Item | Value |
|---|---|
| Host | `RonitsLaptop` |
| OS | Windows-11-10.0.26300-SP0 (Windows 11 Home, build 26300) |
| CPU | Intel64 Family 6 Model 183 Stepping 1, GenuineIntel (24 logical cores; Intel Core i7-14650HX host) |
| RAM | 16 GB physical; WSL2 VM limit ~7.7 GB |
| Python | 3.13.5 |
| Node.js | v24.18.0 |
| Git (Windows) | git version 2.52.0.windows.1 |
| WSL2 distro | Alpine 3.22.2, kernel `Linux 6.6.114.1-microsoft-standard-WSL2 x86_64`, Python 3.12.16, git version 2.49.1 |
| Working tree dirty at start | `True` — see caveats in section 10 |
| Release binary flag | `False` (frozen release desktop executable) |
| Runner fingerprint SHA-256 | `820caac39c22ba7d439e1a7001dce5ce39e32475a167fa5921bc0e2b0ad44525` |
| Configuration | `{"agents": ["optimal", "fx", "pi", "omp", "opencode"], "cases": ["parallel", "fix", "refactor", "git", "history", "cancel", "explore", "search"], "warmups": 3, "runs": 30, "large": 50000, "timeout": 600, "stream_tail_ms": 0}` |

## 3. Test-Suite Verification on the Latest Build

Before the timed benchmark, the current workspace was verified with the following checks (logs in `target/perf/latest-run-2026-12-20/`):

| Check | Command | Result |
|---|---|---|
| Release build | `cargo build --locked --release -p optimal-desktop --features bench` | Passed; binary SHA-256 `67a90905…` |
| Formatting | `cargo fmt --all --check` | Passed (exit 0) |
| Architecture boundaries | `./scripts/check-boundaries.ps1` | Passed: workspace dependency boundaries passed |
| Benchmark unit tests | `python -B -m unittest discover -s scripts/perf` | 19 tests passed |
| Full workspace tests | `cargo test --locked --workspace --no-fail-fast` | 378 passed, 1 failed, 4 ignored (36.7 s) |
| Failing desktop test | `cargo test --locked -p optimal-desktop --bin optimal-desktop components::motion::tests::layout_reserves_one_narrow_dock_and_checks_actual_split_space -- --nocapture` | `components::motion::tests::layout_reserves_one_narrow_dock_and_checks_actual_split_space` panicked at `apps/desktop/src/components/motion.rs:506`: assertion failed: `!Layout::new(830., false, Some(Dock::Models), false).stacked` |
| Debug build | `cargo build --locked -p optimal-desktop --features bench` | Passed (54.9 s) |
| Workflow perf smoke | `python -B scripts/perf/run.py --binary target/debug/optimal-desktop.exe --agents optimal --cases parallel history search --large 128 --warmups 1 --runs 3 --timeout 60 --out target/perf/latest-run-2026-12-20/smoke-workflow` | Passed; 12 trials verified (exit 0) |
| All-harness smoke | temporary five-harness runner, `--agents optimal fx pi omp opencode --cases <all 8> --warmups 0 --runs 1 --large 200` | Passed; 40/40 trials verified (exit 0) |

## 4. Benchmark Configuration and Completeness

- **Trials:** 3 warm-up iterations (`-3, -2, -1`) followed by 30 measured iterations (`0..29`) per task per harness; 50,000-file generated search tree for `search`.
- **Order:** tasks run in the fixed order `parallel`, `fix`, `refactor`, `git`, `history`, `cancel`, `explore`, `search`. Within each iteration the starting harness rotates by `(iteration + warmups) % 5` over the order `optimal, fx, pi, omp, opencode`, so launch order is distributed evenly across warm-ups and measured runs.
- **Isolation:** each trial gets a fresh temporary directory and fixture tree; each harness gets a separate persistent profile/home directory under the temp run root. Optical desktop trials start a fresh `optimal-desktop.exe --automation-smoke` host and a fresh SQLite session; timings exclude fixture generation, cleanup, and independent verification. Windows OS disk caches remain intact.
- **Failure semantics:** the first failed trial disqualifies that harness for that task and stops its remaining repetitions, matching `scripts/perf/run.py`.
- **Total samples:** 1,288 rows in `results.json` (39 complete agent/task pairs + 1 disqualified pair).

Per-task sample inventory (each cell is rows stored / measured rows):

| Task | optimal | fx | pi | omp | opencode |
|---|---|---|---|---|---||
| Parallel reads | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 |
| Bug fix | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 |
| Ten-file refactor | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 |
| Git inspection | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 |
| History | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 |
| Cancel diagnostic | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 |
| Exploration | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 | 33 / 30 |
| Large search | 33 / 30 | 33 / 30 | 33 / 30 | 1 / 0 (error, disqualified) | 33 / 30 |

Only one pair was disqualified: **OMP / search** failed on iteration `-3` with `grep increment_15: Grep timed out after 30s; narrow paths or pattern, or scope with "glob" first Working...` (OMP's own grep timeout). Its remaining 32 search repetitions were skipped by design. All other 39 agent/task pairs contributed 30 measured trials each.

## 5. Tasks, Fixtures, and Verification

All harnesses run the same logical scripted conversation against an ephemeral `127.0.0.1` OpenAI-compatible chat-completions peer. The peer emits SSE streams containing scripted tool calls translated to each harness's native tool names and argument schema, validates the exact arguments and every returned tool result, and after process/host exit independently verifies final file contents. For `fix` and `refactor`, verified edited Python functions are executed outside the timer (`increment_i(41) == 42`).

| Task | Fixture | Scripted turns (logical operations) | Verification and approvals |
|---|---|---|---|
| `parallel` | 16 source files `src/f00.py`–`f15.py` | 1 turn: 16 parallel `read` calls for all 16 files | Each read must contain `module_XX`, `increment_XX`, original `return value - 1`; source tree unchanged. 0 approvals. |
| `fix` | 16 source files | 4 turns: grep `increment_00`; read `f00`; edit `f00` (`return value - 1` → `+ 1`); re-read `f00` | Read results before/after and final file contents checked; edited function executed. Optimal edit is revision-bound and requires 1 approval through the DesktopAPI. |
| `refactor` | 16 source files | 4 turns: grep `increment_00`; read `f00`–`f09` (10 calls); edit those 10 files; re-read them | All results and final contents checked; all 10 functions executed. Optimal requires 10 revision-bound approvals. |
| `git` | Git repo with committed `src/`, staged `staged.txt` (`STAGED_MARK`), unstaged edit to `src/f01.py` (`UNSTAGED_MARK`), untracked `new.txt` | 1 turn: git status + staged diff + unstaged diff (Optimal desktop `git_diff`; others native shell/bash running `git status --porcelain=v1 && git diff --cached && git diff`) | Output must contain `STAGED_MARK`, `UNSTAGED_MARK`, `new.txt`; final source tree checked (`f01` remains `UNSTAGED_MARK`). 0 approvals. |
| `history` | 16 source files | 16 sequential turns, one read per turn for each file | Every read and final source contents verified. 0 approvals. |
| `cancel` | 16 source files | Peer sends initial SSE chunk with assistant role then holds the stream open; harness cancels: Optimal desktop sends a `stop` request through the DesktopAPI; Windows CLI references get console Ctrl+C; fx gets SIGINT | Separate diagnostic; requires cancellation event, no final answer marker, prompt shutdown, no files created/changed (`src` only). Timed from signal/stop-request to exit (`cancel_ms`), not normal total. |
| `explore` | 16 source files + 1,000 generated `tree/groupXXX/itemXXXXX.txt` files | 3 turns: list directory; grep `increment_14`; read `f14` | Directory listing includes `src` and `tree`; grep result includes `increment_14` and `f14.py`; read result checked. 0 approvals. |
| `search` | 16 source files + 50,000 generated tree files | 3 turns: grep `increment_15` (rare); grep `common_marker` (common); grep `absent_marker` (absent) | Rare result must include `f15.py`; common must include matching `item` lines; absent must not be truncated and must report no matches. OMP disqualified by the 30s grep timeout. 0 approvals. |

### Harness configuration

| Harness | Invocation / configuration | Permissions and edits |
|---|---|---|
| **Optimal desktop** | `optimal-desktop.exe --automation-smoke` (built with `--features bench`), launched in the fixture root with isolated `providers.json` pointing at loopback `bench/fixture` (`toolCall: true`, context 128000, output 8192). Harness speaks the authenticated DesktopAPI pipe: `configure` fresh SQLite session/branch, `start` prompt, `wait_run` (or `pending` polling fallback), `resolve` approval decisions, `replay` messages, `stop` on cancellation. | Desktop session records every conversation in SQLite; writes require durable approval and revisions; DesktopAPI resolves 1 approval for `fix` and 10 for `refactor`. Memory is peak working set of the desktop host process. |
| **Pi** | `node <pi-1.6.0>/dist/bundle/cli.js -p --no-session --model bench/fixture --no-extensions --tools read,grep,ls[,edit][,bash] PROMPT`; isolated `PI_CODING_AGENT_DIR`/HOME; `PI_SKIP_VERSION_CHECK=1`, `PI_EDIT_VARIANT=replace` | Noninteractive automatic permissions; tools restricted by `--tools` (`bash` only for git). |
| **OMP** | `omp.exe -p --no-session --model bench/fixture --no-tools --offline --auto-approve --tools read,grep[,edit][,bash] PROMPT`; isolated HOME | `--auto-approve`, restricted tools; offline. |
| **OpenCode** | `opencode.exe run --model bench/fixture PROMPT`; `OPENCODE_CONFIG_CONTENT` config with provider `bench` (`@ai-sdk/openai-compatible`, loopback baseURL, key `fixture`), `autoupdate:false`, `snapshot:false`; autoupdate/models fetch/default plugins/Claude Code disabled | Config permissions: `execute` denied; `edit` allowed only for `fix`/`refactor`; `shell` allowed only for `git`; otherwise denied. |
| **fx** | `fx ask --provider bench --model fixture --permission-mode full-access --no-save --json PROMPT` in WSL2; `~/.fx/settings.json` with provider `bench`, protocol `openai-chat-completions`, loopback `base_url`, `auth: {type: none}`, `model_metadata.fixture` (context 128000, output 8192, tool use true); `HOME` isolated per profile | `--full-access` disables fx permission checks; `--no-save` prevents session writes. Tool mapping: `read_file`, `glob_files`, `grep_files`, `edit_file` (`old_string`/`new_string`), `shell action=run`. |

All child trials use a restricted environment (`PATH`, `PATHEXT`, system variables plus isolated HOME/USERPROFILE/APPDATA/TEMP and provider keys); `NO_COLOR=1`, `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=null`, `GIT_TERMINAL_PROMPT=0`. Native reference CLIs run in Windows Job Objects; fx is reaped with `os.wait4` inside WSL so only the fx process and its children are measured.

## 6. Metrics and Definitions

| Metric | Definition |
|---|---|
| `total_ms` | Wall-clock from immediately before process/host creation through exit/shutdown (includes startup, provider requests, tool execution, approval handling, SQLite session recording, replay and shutdown). Headline metric. |
| `startup_ms` | Process/host creation to arrival of the first task request at the loopback peer. |
| `warm_ms` | First task provider request to process/host exit. |
| `first_response_ms` | Launch to first observation of the final response marker (`BENCHMARK_COMPLETE`) in CLI output or replayed desktop messages. For desktop, replay is queried after completion; for fx `--json`, final JSON is emitted at the end; these are not streaming-first-token measures. |
| `tool_round_ms` | For each scripted tool batch: gap from the peer finishing/sending the tool-call response to receiving the next model request. Includes tool execution, approval, history processing, transport. A parallel batch has one round time. |
| `peak_bytes` | Native Windows processes (Optimal desktop host, Pi, OMP, OpenCode): peak working set via `GetProcessMemoryInfo` for that process. fx: Linux `ru_maxrss` from `wait4` (×1024). |
| `request_bytes` | Sum of HTTP POST body bytes received by the peer, including auxiliary/title requests. |
| `auxiliary_requests` | Number of auxiliary requests (title/probe/background) handled by the peer; does not advance the scripted task. |
| `approvals` | Number of edit approvals handled through the DesktopAPI by Optimal (`fix`: 1, `refactor`: 10, all others 0). |
| `cancel_ms` | For `cancel` only: cancellation signal/stop-request time to process/host exit. |

Statistics use ordinary median and nearest-rank p95 (`sorted(values)[ceil(0.95*n)-1]`) over the 30 measured iterations; warm-ups are excluded. Overall score is the geometric mean of the six shared-task median total times (`explore`, `fix`, `git`, `history`, `parallel`, `refactor`).

## 7. Detailed Per-Task Metrics (median / p95)

All times in milliseconds. Memory in MiB (`median / p95`), request payloads in KiB (`median / p95`). For `cancel`, the Total column is `cancel_ms` (signal/stop-request-to-exit) and `first_response_ms` is zero/undefined because no final marker is allowed. `—` means unavailable.

### 7.1 Total, startup, warm, and first-output timings (ms, median / p95)

| Task | Harness | Total (med / p95) | Startup (med / p95) | Warm (med / p95) | First output (med / p95) |
|---|---|---:|---:|---:|---:|
| Parallel reads | optimal | 95.18 / 125.16 | 63.20 / 96.51 | 31.88 / 44.98 | 78.40 / 113.26 |
| Parallel reads | fx | 27.09 / 37.57 | 19.91 / 24.35 | 6.97 / 17.42 | 25.45 / 36.08 |
| Parallel reads | pi | 652.20 / 887.84 | 581.66 / 795.36 | 66.34 / 88.63 | 632.14 / 858.42 |
| Parallel reads | omp | 1,488.35 / 2,554.90 | 1,370.83 / 2,310.72 | 117.30 / 296.97 | 1,443.43 / 2,454.20 |
| Parallel reads | opencode | 5,056.23 / 9,710.99 | 1,941.85 / 2,891.34 | 3,158.03 / 6,969.36 | 2,178.72 / 3,207.36 |
| Bug fix | optimal | 113.56 / 147.22 | 63.90 / 89.66 | 49.01 / 60.95 | 94.44 / 126.47 |
| Bug fix | fx | 32.43 / 57.10 | 20.87 / 37.85 | 11.53 / 21.40 | 31.17 / 56.20 |
| Bug fix | pi | 662.69 / 778.08 | 528.13 / 627.15 | 136.28 / 156.15 | 625.84 / 735.33 |
| Bug fix | omp | 1,525.84 / 1,733.36 | 1,392.72 / 1,540.65 | 136.12 / 204.94 | 1,477.42 / 1,688.08 |
| Bug fix | opencode | 5,115.21 / 5,470.29 | 1,967.00 / 2,122.19 | 3,136.49 / 3,391.05 | 2,314.02 / 2,506.90 |
| Ten-file refactor | optimal | 144.15 / 169.92 | 65.03 / 79.91 | 77.35 / 93.49 | 125.34 / 144.56 |
| Ten-file refactor | fx | 63.07 / 96.19 | 22.11 / 39.26 | 40.65 / 55.71 | 62.59 / 94.33 |
| Ten-file refactor | pi | 633.55 / 745.44 | 488.19 / 588.19 | 142.17 / 167.40 | 592.65 / 699.23 |
| Ten-file refactor | omp | 2,022.48 / 2,240.56 | 1,577.32 / 1,716.53 | 456.29 / 541.91 | 1,971.04 / 2,184.84 |
| Ten-file refactor | opencode | 5,434.07 / 5,721.07 | 1,957.38 / 2,177.24 | 3,442.80 / 3,721.40 | 2,565.47 / 2,788.12 |
| Git inspection | optimal | 111.73 / 129.28 | 64.02 / 75.04 | 47.72 / 59.09 | 96.17 / 112.96 |
| Git inspection | fx | 40.26 / 61.13 | 20.74 / 32.95 | 19.66 / 27.92 | 38.67 / 59.84 |
| Git inspection | pi | 758.99 / 911.28 | 508.53 / 648.67 | 262.06 / 325.76 | 747.18 / 898.93 |
| Git inspection | omp | 1,569.43 / 1,745.15 | 1,219.87 / 1,365.14 | 364.03 / 389.82 | 1,529.98 / 1,699.02 |
| Git inspection | opencode | 5,812.83 / 5,966.69 | 2,419.65 / 2,535.06 | 3,399.56 / 3,521.12 | 3,106.18 / 3,254.46 |
| History | optimal | 122.22 / 144.81 | 66.20 / 83.23 | 54.97 / 68.79 | 105.10 / 123.14 |
| History | fx | 44.45 / 59.34 | 20.83 / 33.30 | 22.68 / 26.35 | 42.90 / 58.00 |
| History | pi | 651.04 / 825.24 | 503.87 / 649.95 | 138.39 / 193.50 | 633.85 / 806.98 |
| History | omp | 1,698.20 / 1,812.05 | 1,500.14 / 1,623.78 | 176.23 / 232.88 | 1,651.59 / 1,780.51 |
| History | opencode | 5,330.40 / 5,690.73 | 2,039.33 / 2,133.75 | 3,288.57 / 3,620.29 | 2,710.00 / 2,872.59 |
| Cancel diagnostic | optimal | 13.27 / 17.39 | 67.21 / 82.47 | 24.17 / 27.72 | — |
| Cancel diagnostic | fx | 10.55 / 10.82 | 19.19 / 24.63 | 11.26 / 12.55 | — |
| Cancel diagnostic | pi | 91.63 / 115.20 | 515.53 / 572.18 | 99.04 / 122.65 | — |
| Cancel diagnostic | omp | 121.78 / 153.23 | 1,517.15 / 1,621.06 | 129.66 / 162.73 | — |
| Cancel diagnostic | opencode | 2,719.96 / 2,976.41 | 2,033.93 / 2,140.28 | 2,728.27 / 2,987.32 | — |
| Exploration | optimal | 171.28 / 186.14 | 65.56 / 77.12 | 105.04 / 118.28 | 152.92 / 167.83 |
| Exploration | fx | 27.36 / 50.98 | 18.66 / 37.03 | 9.51 / 15.01 | 26.55 / 48.76 |
| Exploration | pi | 754.45 / 826.57 | 579.36 / 649.17 | 165.39 / 199.63 | 703.74 / 770.46 |
| Exploration | omp | 2,228.88 / 2,499.14 | 1,553.10 / 1,779.23 | 661.19 / 804.08 | 2,177.24 / 2,448.67 |
| Exploration | opencode | 5,029.55 / 8,671.01 | 1,953.87 / 2,069.81 | 3,073.84 / 6,478.45 | 2,252.18 / 2,542.50 |
| Large search | optimal | 3,203.07 / 5,074.44 | 89.93 / 171.66 | 3,097.79 / 4,992.42 | 3,181.42 / 4,937.58 |
| Large search | fx | 199.48 / 257.19 | 58.93 / 74.33 | 140.22 / 196.75 | 197.86 / 255.40 |
| Large search | pi | 3,429.83 / 4,920.20 | 617.68 / 720.07 | 2,798.06 / 4,277.85 | 3,417.67 / 4,717.21 |
| Large search | omp | incomplete (disqualified) | — | — | — |
| Large search | opencode | 10,374.72 / 18,383.93 | 2,060.34 / 3,177.61 | 8,320.23 / 16,504.52 | 7,698.53 / 13,827.75 |

### 7.2 Memory, request traffic, auxiliary requests, and approvals

| Task | Harness | Peak MiB (med / p95) | Request KiB (med / p95) | Auxiliary requests (median) | Approvals per trial |
|---|---|---:|---:|---:|---:|
| Parallel reads | optimal | 23.60 / 23.71 | 23.07 / 23.07 | 0.0 | 0 |
| Parallel reads | fx | 13.11 / 13.20 | 38.98 / 38.98 | 0.0 | 0 |
| Parallel reads | pi | 95.19 / 95.52 | 12.35 / 12.35 | 0.0 | 0 |
| Parallel reads | omp | 254.88 / 268.82 | 24.64 / 24.64 | 7.0 | 0 |
| Parallel reads | opencode | 89.12 / 90.63 | 57.09 / 57.09 | 1.0 | 0 |
| Bug fix | optimal | 23.46 / 23.52 | 57.04 / 57.04 | 0.0 | 1 |
| Bug fix | fx | 13.10 / 13.20 | 89.44 / 89.44 | 0.0 | 0 |
| Bug fix | pi | 116.96 / 118.17 | 32.40 / 32.40 | 0.0 | 0 |
| Bug fix | omp | 255.50 / 267.68 | 61.00 / 61.00 | 7.0 | 0 |
| Bug fix | opencode | 89.46 / 91.23 | 147.75 / 147.75 | 1.0 | 0 |
| Ten-file refactor | optimal | 25.81 / 26.01 | 87.71 / 87.71 | 0.0 | 10 |
| Ten-file refactor | fx | 13.11 / 13.21 | 103.99 / 103.99 | 0.0 | 0 |
| Ten-file refactor | pi | 119.13 / 119.79 | 45.11 / 45.11 | 0.0 | 0 |
| Ten-file refactor | omp | 297.86 / 305.98 | 74.06 / 74.06 | 7.0 | 0 |
| Ten-file refactor | opencode | 89.06 / 90.33 | 161.44 / 161.44 | 1.0 | 0 |
| Git inspection | optimal | 23.58 / 23.61 | 15.33 / 15.33 | 0.0 | 0 |
| Git inspection | fx | 13.11 / 13.20 | 35.33 / 35.33 | 0.0 | 0 |
| Git inspection | pi | 93.39 / 93.80 | 10.83 / 10.83 | 0.0 | 0 |
| Git inspection | omp | 258.73 / 264.80 | 25.93 / 25.93 | 7.0 | 0 |
| Git inspection | opencode | 89.06 / 89.99 | 57.29 / 57.29 | 1.0 | 0 |
| History | optimal | 22.33 / 22.43 | 202.10 / 202.10 | 0.0 | 0 |
| History | fx | 13.11 / 13.21 | 337.60 / 337.60 | 0.0 | 0 |
| History | pi | 115.91 / 116.94 | 111.25 / 111.25 | 0.0 | 0 |
| History | omp | 254.62 / 263.11 | 203.60 / 203.60 | 7.0 | 0 |
| History | opencode | 88.95 / 90.74 | 475.55 / 475.55 | 1.0 | 0 |
| Cancel diagnostic | optimal | 21.08 / 21.13 | 7.33 / 7.33 | 0.0 | 0 |
| Cancel diagnostic | fx | 13.10 / 13.12 | 17.27 / 17.27 | 0.0 | 0 |
| Cancel diagnostic | pi | 92.55 / 93.18 | 4.43 / 4.43 | 0.0 | 0 |
| Cancel diagnostic | omp | 248.11 / 253.94 | 11.39 / 11.39 | 7.0 | 0 |
| Cancel diagnostic | opencode | 89.07 / 89.74 | 27.55 / 27.55 | 1.0 | 0 |
| Exploration | optimal | 22.21 / 22.31 | 31.64 / 31.64 | 0.0 | 0 |
| Exploration | fx | 13.11 / 13.21 | 79.38 / 79.38 | 0.0 | 0 |
| Exploration | pi | 116.86 / 117.62 | 19.10 / 19.10 | 0.0 | 0 |
| Exploration | omp | 284.64 / 290.00 | 43.56 / 43.56 | 7.0 | 0 |
| Exploration | opencode | 89.27 / 91.06 | 105.55 / 105.55 | 1.0 | 0 |
| Large search | optimal | 24.72 / 24.81 | 41.46 / 41.46 | 0.0 | 0 |
| Large search | fx | 13.49 / 13.64 | 81.19 / 81.19 | 0.0 | 0 |
| Large search | pi | 116.89 / 117.20 | 29.28 / 29.38 | 0.0 | 0 |
| Large search | omp | — | — | — | — |
| Large search | opencode | 89.09 / 90.02 | 134.73 / 134.83 | 1.0 | 0 |

### 7.3 Tool-round timings (ms, median / p95 per round)

Rounds are listed in script order. `parallel` has one round for all 16 reads; `history` has 16 single-read rounds; `fix`/`refactor` have grep, read(s), edit(s), re-read rounds.

| Task | Harness | Tool rounds (median / p95) |
|---|---|---|
| Parallel reads | optimal | 10.68 / 21.02 |
| Parallel reads | fx | 3.52 / 14.89 |
| Parallel reads | pi | 44.63 / 57.82 |
| Parallel reads | omp | 58.33 / 165.10 |
| Parallel reads | opencode | 218.45 / 356.07 |
| Bug fix | optimal | 7.89 / 10.28, 2.36 / 3.08, 10.22 / 12.89, 3.40 / 4.21 |
| Bug fix | fx | 1.73 / 6.13, 1.16 / 1.38, 4.43 / 7.07, 1.14 / 1.43 |
| Bug fix | pi | 70.52 / 82.09, 7.46 / 9.73, 8.84 / 10.43, 6.23 / 9.26 |
| Bug fix | omp | 28.76 / 71.67, 11.67 / 36.47, 22.52 / 89.34, 6.88 / 51.13 |
| Bug fix | opencode | 192.98 / 223.62, 41.40 / 73.01, 46.42 / 61.00, 43.96 / 65.18 |
| Ten-file refactor | optimal | 7.84 / 10.18, 5.39 / 7.22, 29.06 / 37.20, 7.13 / 8.21 |
| Ten-file refactor | fx | 1.67 / 6.39, 2.37 / 4.59, 30.25 / 39.44, 2.24 / 2.94 |
| Ten-file refactor | pi | 63.73 / 94.80, 10.38 / 13.18, 13.19 / 16.64, 8.98 / 24.52 |
| Ten-file refactor | omp | 61.52 / 155.52, 79.58 / 180.96, 233.16 / 308.82, 19.98 / 34.93 |
| Ten-file refactor | opencode | 184.32 / 225.78, 132.76 / 152.97, 143.42 / 187.83, 119.53 / 162.25 |
| Git inspection | optimal | 29.74 / 40.30 |
| Git inspection | fx | 17.00 / 25.98 |
| Git inspection | pi | 248.06 / 301.90 |
| Git inspection | omp | 316.32 / 336.64 |
| Git inspection | opencode | 664.61 / 732.68 |
| History | optimal | 2.98 / 4.27, 2.01 / 3.48, 1.89 / 3.57, 1.94 / 3.49, 1.84 / 3.14, 1.95 / 3.60, 1.86 / 4.40, 1.82 / 2.42, 1.80 / 2.54, 1.83 / 3.03, 1.86 / 2.74, 1.93 / 3.25, 1.92 / 3.09, 1.96 / 3.23, 1.79 / 2.07, 1.88 / 2.92 |
| History | fx | 1.50 / 4.05, 1.04 / 1.15, 1.02 / 1.21, 1.01 / 1.16, 1.00 / 1.19, 0.98 / 1.20, 0.98 / 1.25, 0.96 / 1.25, 1.01 / 1.31, 0.99 / 1.26, 0.99 / 1.42, 1.02 / 1.21, 1.03 / 1.10, 1.01 / 1.15, 1.01 / 1.14, 1.01 / 1.10 |
| History | pi | 24.17 / 34.06, 5.63 / 9.67, 6.43 / 12.79, 6.87 / 43.66, 6.53 / 29.55, 5.61 / 15.47, 5.24 / 7.37, 6.48 / 18.73, 5.50 / 10.41, 4.84 / 12.76, 4.01 / 5.89, 4.07 / 5.99, 3.79 / 4.44, 3.92 / 4.77, 3.95 / 8.27, 4.93 / 12.36 |
| History | omp | 15.43 / 21.86, 7.46 / 18.50, 7.01 / 11.63, 6.42 / 13.25, 6.65 / 12.54, 6.03 / 10.65, 6.02 / 13.37, 6.23 / 11.96, 7.08 / 11.64, 6.72 / 11.28, 6.63 / 13.20, 6.80 / 10.50, 6.62 / 10.32, 6.66 / 10.56, 6.69 / 10.26, 6.51 / 9.20 |
| History | opencode | 66.28 / 84.59, 40.66 / 58.59, 40.11 / 55.41, 40.80 / 53.55, 38.89 / 54.24, 40.01 / 62.36, 42.14 / 59.09, 38.02 / 59.38, 40.45 / 61.36, 40.89 / 63.79, 40.10 / 53.99, 36.03 / 58.35, 29.02 / 44.13, 35.05 / 42.73, 32.04 / 50.17, 32.77 / 63.01 |
| Cancel diagnostic | optimal | — (not applicable) |
| Cancel diagnostic | fx | — (not applicable) |
| Cancel diagnostic | pi | — (not applicable) |
| Cancel diagnostic | omp | — (not applicable) |
| Cancel diagnostic | opencode | — (not applicable) |
| Exploration | optimal | 3.21 / 4.02, 78.43 / 92.42, 2.29 / 2.59 |
| Exploration | fx | 2.29 / 7.08, 2.87 / 3.25, 1.03 / 1.77 |
| Exploration | pi | 26.65 / 33.95, 81.57 / 105.29, 7.73 / 9.30 |
| Exploration | omp | 48.14 / 145.90, 543.25 / 699.01, 9.00 / 25.08 |
| Exploration | opencode | 69.87 / 102.56, 181.58 / 238.74, 25.41 / 50.05 |
| Large search | optimal | 1562.79 / 2278.83, 168.48 / 228.94, 1332.98 / 2381.24 |
| Large search | fx | 56.56 / 73.96, 35.20 / 44.63, 43.76 / 53.56 |
| Large search | pi | 1447.37 / 2407.35, 44.58 / 58.58, 1286.25 / 1737.57 |
| Large search | opencode | 1455.69 / 2548.95, 2741.99 / 6373.06, 1339.59 / 1965.26 |

## 8. Per-Task Winners and Gaps

### Shared tasks

| Task | Fastest overall | Fastest native Windows harness | Optimal median (ms) | Optimal vs fastest overall | Optimal vs fastest native |
|---|---|---|---:|---:|---:|
| Exploration | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 171.28 | 6.260x | 0.227x |
| Bug fix | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 113.56 | 3.502x | 0.171x |
| Git inspection | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 111.73 | 2.775x | 0.147x |
| History | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 122.22 | 2.750x | 0.188x |
| Parallel reads | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 95.18 | 3.513x | 0.146x |
| Ten-file refactor | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 144.15 | 2.286x | 0.228x |

### Diagnostic tasks

- **Large search:** fastest was fx at **199.48 ms** median, followed by Pi **3,429.83 ms**, OpenCode **10,374.72 ms**, and Optimal desktop **3,203.07 ms** (p95 **5,074.44 ms**). Optimal desktop was **16.06x slower than fx** and **0.93x slower than Pi** on this 50,000-file three-grep task. Its first grep round alone had a median of **1,562.79 ms** (p95 **2,278.83 ms**). OMP was disqualified by its own 30s grep timeout. Search is excluded from the shared geomean.
- **Cancellation diagnostic:** fx exited first at **10.50 ms** after SIGINT (direct signal exit, status `-2`), then Optimal desktop **19.04 ms** after a desktop `stop` request, Pi **77.70 ms**, OMP **113.33 ms**, and OpenCode **2,504.38 ms** after console Ctrl+C. This is a separate diagnostic and excluded from the geomean.

### Native Windows target check

The repository's stated competitive target in `docs/performance.md` is at most 80% of the best reference's overall time and at most 110% of the fastest reference per task. Against the three native Windows references (Pi, OMP, OpenCode), this run satisfies both: Optimal desktop's shared-task geomean is **18.1%** of Pi's fastest-native geomean, and Optimal desktop is between **0.146x** and **0.228x** of the fastest native reference on every shared task (closest is `refactor` at **0.228x** of Pi's time). Against the cross-platform WSL2 fx numbers, Optimal desktop is slower than fx on all six shared tasks (2.286x–6.260x), so the target is not met in the blended five-harness ranking.

## 9. Key Observations

- **Optimal desktop vs native Windows harnesses:** Optimal desktop is fastest on all six shared tasks among native Windows harnesses — **5.51x** faster than Pi on geomean, **13.99x** faster than OMP, and **42.64x** faster than OpenCode. Its geomean is **124.05 ms** vs Pi **683.63 ms**, OMP **1,735.08 ms**, and OpenCode **5,289.51 ms**.
- **fx (WSL2/Linux):** fastest geomean at **37.35 ms** (3.32x faster than Optimal desktop) and fastest on all six shared tasks plus `search`. As in the earlier run, fx benefits from Linux process startup/ext4 and `--full-access`; see caveats.
- **Search improved dramatically:** large 50,000-file `search` is **3.20 s** median (first grep round ~1.6 s), vs Pi **3.43 s**, OpenCode **10.37 s**, and fx **199.48 ms**. Optimal is still slower than fx (16.06x) but is now slightly faster than Pi and **7.74x faster than the previous desktop build** (24.79 s) and **7.93x faster than the older standalone CLI** (25.39 s).
- **Refactor:** Optimal desktop finishes in **144.15 ms** median vs fx **63.07 ms** and Pi **633.55 ms**; its 10-edit tool round is **29.06 ms** median (p95 37.20 ms) including 10 DesktopAPI approvals (vs fx edit round 30.25 ms). The desktop edit path is dramatically faster than the older CLI's 476.77 ms edit round, reflecting both the new build and the changed execution model.
- **Startup:** Optimal desktop median startup ranges **63.2–89.9 ms**, fx **18.7–58.9 ms**, Pi **488.2–617.7 ms**, OMP **1,219.9–1,577.3 ms**, OpenCode **1,941.9–2,419.6 ms** across tasks.
- **Memory:** Optimal desktop peak working set **21.1–25.8 MiB**; fx **13.1–13.5 MiB** (Linux max RSS); Pi **93–119 MiB**; OMP **248–298 MiB**; OpenCode **89–89 MiB** (Windows working set for native processes).
- **Reliability:** every trial except OMP `search` verified successfully; all 1,288 rows are stored in `results.json`.

## 10. Reproduction and Artifacts

### Current desktop harness in the repository

The native four-harness harness is `scripts/perf/run.py` with `scripts/perf/desktop_api.py`, `scripts/perf/workloads.py`, and `scripts/perf/report.py` (see `docs/performance.md`):

```powershell
./scripts/perf/setup.ps1
cargo build --locked --release -p optimal-desktop --features bench
python -B scripts/perf/run.py --runs 1 --warmups 0 --large 200 --out target/perf/smoke
python -B scripts/perf/run.py
```

Defaults are `--agents optimal pi omp opencode --cases parallel fix refactor git history cancel explore search --warmups 3 --runs 30 --large 50000 --timeout 600`; the current binary default is `target/release/optimal-desktop.exe`.

### Five-harness run used for this report

- A temporary unified runner (`C:\Users\ASUS\AppData\Local\Temp\opencode\bench5\run5.py`, updated against the current desktop-capable `scripts/perf/run.py`) extended the loop to include `fx` alongside the four native harnesses. It reuses `scripts/perf/run.py`'s `metadata`, `freeze`, `trial`, `dump`, and `suite_lock`; native Optimal trials therefore use the desktop automation host via `scripts/perf/desktop_api.py`.
- For fx, each trial invokes a WSL2 helper (`/root/bench5/fx_trial.py`, copied with the same `scripts/perf/workloads.py` logic) that creates the fixture on WSL ext4, runs a loopback `workloads.Peer` server, launches `/usr/local/bin/fx`, verifies `--json` output and final files, and returns timings/peak RSS. Native trials and the WSL fx trial are interleaved in the same iteration rotation; only the fx process is timed, not `wsl.exe` startup or fixture generation.
- The runner used the same `scripts/perf/report.py` statistics to build summary/geomean JSON, plus a combined five-agent Markdown report.
- **Raw artifacts (`target/perf/full-desktop-2026-12-20/`):**
  - `results.json` — all 1,288 sample rows, metadata, config, failures.
  - `summary.json` — per-harness/per-task medians, p95, rounds, startup, warm, memory, requests.
  - `geomean.json` — shared cases and geometric means.
  - `leaderboard.md` — generated detailed report.
  - `run.log` — full chronological trial log (DONE at `2026-12-18T22:14:39Z`).
  - `target/perf/full/` — raw artifacts of the prior 2026-12-18 standalone-CLI five-CLI run.
  - `target/perf/latest-run-2026-12-20/` — build/test logs for this verification (`build-release.log`, `cargo-test-workspace.log`, `smoke-workflow/`).
- **Runner fingerprint recorded in this run:** `820caac39c22ba7d439e1a7001dce5ce39e32475a167fa5921bc0e2b0ad44525`.

## 11. Caveats and Threats to Validity

1. **fx is cross-platform, not native Windows.** fx officially targets macOS/Linux; this machine has no native Windows fx build. The fx numbers come from the official v0.0.20 static Linux x86_64 binary inside WSL2 Alpine 3.22.2 with fixtures/profile on WSL ext4, while Optimal desktop/Pi/OMP/OpenCode ran natively on Windows 11 NTFS. Process spawn, filesystem, page-cache behavior, and memory accounting differ. fx peak memory is Linux `ru_maxrss`; native processes use Windows peak working set. fx timing excludes `wsl.exe` startup because the timer starts around the fx process inside WSL. Treat all fx-vs-Windows comparisons as directional, not a strict same-OS ranking.
2. **fx permission mode and version drift.** fx ran with `--permission-mode full-access` (permission checks disabled), while Pi/OMP/OpenCode use their noninteractive auto/restricted configurations and Optimal desktop resolves edits through DesktopAPI approvals (approval round-trips are included in Optimal's timing and tool rounds). The fx reference checkout is 5,244 commits ahead of the v0.0.20 release binary tested (`v0.0.20-5244-gb066398686`, same version string 0.0.20).
3. **OMP large-search timeout.** OMP failed `search` on its own 30-second grep timeout; it was disqualified per harness rules and search is excluded from the shared geomean. Search is diagnostic-only in this report.
4. **Cancellation semantics.** Optimal desktop received a desktop `stop` request through the DesktopAPI; Windows CLI references received console Ctrl+C; fx was cancelled by direct `SIGINT` and exited with wait status `-2`. Cancellation is a separate diagnostic and excluded from the geometric mean.
5. **Build provenance and working tree.** Metadata records `dirty: true` because unrelated documentation edits (`docs/phases.md`, `docs/macos-linux-release.md`) were present in the shared working tree at run start; source matched clean commit `b6d3901`. The tested binary was rebuilt from that commit with `--features bench`, hashed (`67a90905…`), and snapshotted before trials; the benchmark run itself made no source or benchmark-harness edits. Initial warm-up outliers (e.g. 3.5 s first launch) reflect cold-start conditions handled by the three warm-ups.
6. **Trend across runs.** This build's shared geomean is **124.05 ms**, 19.4% below the 2026-12-19 desktop run (153.98 ms), and search fell from 24.79 s to 3.20 s. Those are separate full runs under different commits/conditions; do not treat cross-run deltas as strictly paired.
7. **Scripted model, not a live provider.** Measurements use a deterministic loopback chat-completions server with dummy auth, so they capture host/process startup, tool loop, permissions, SQLite session recording, history handling, search/edit execution, and transport overhead — not real LLM inference latency, network conditions, or provider behavior. OS disk caches are not flushed between trials.
8. **Scope exclusions.** This report does not cover Optimal's baseline-vs-candidate paired comparison, polling/legacy mode, service reuse, profile mode, Optimal-only repeated search pairs, reader experiments, or desktop microbenchmarks; see `docs/desktop-performance.md`, `docs/overall-performance.md`, `docs/performance.md`, and `target/perf/opt-final/`.

9. **One desktop unit test fails in this commit.** The full workspace suite has one deterministic failure (`components::motion::tests::layout_reserves_one_narrow_dock_and_checks_actual_split_space`, `apps/desktop/src/components/motion.rs:506`); all other 378 tests pass and 4 were ignored. The failure was present before and during the benchmark and does not involve the scripted benchmark verification, but it means the latest build is not fully green on the entire test suite.

## 12. Reproduction Checklist

- Build and freeze Optimal desktop release CLI: `cargo build --locked --release -p optimal-desktop --features bench`; record its SHA-256 and keep the working tree unchanged during measurement.
- Run verification: `cargo fmt --all --check`, `./scripts/check-boundaries.ps1`, `python -B -m unittest discover -s scripts/perf`, `cargo test --locked --workspace --no-fail-fast`.
- Install pinned references with `./scripts/perf/setup.ps1`; verify Pi 1.6.0, OMP 19.1.1, OpenCode 2.4.1, and fx 0.0.20 artifact digests match the hashes in section 2.
- Prepare WSL2 Alpine with Python 3, git, and `/usr/local/bin/fx`; run fixtures/profiles on ext4; launch through an isolated HOME per run.
- Run `scripts/perf/run.py` for the native four-harness comparison, and run fx with the same scripted peer, fixtures, prompts, verifications, 3 warm-ups/30 measured trials/50,000-file search tree, interleaved in the same rotation if comparing on one machine.
- Validate that all 40 agent/task pairs are either complete (30 measured rows) or explicitly diagnosed as disqualified, recompute medians/p95/geomean from raw `results.json`, and retain raw artifacts with hashes.

---

Generated from the verified run artifacts in `target/perf/full-desktop-2026-12-20/` on 2026-12-20.
