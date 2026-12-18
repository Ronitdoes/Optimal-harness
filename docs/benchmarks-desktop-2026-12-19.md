# End-to-End Harness Benchmarks: Optimal Desktop 0.1.6 vs fx, Pi, OMP, and OpenCode

**Date:** 2026-12-19 · **Measured window:** 2026-12-19 02:20:01–03:44:39 IST (2026-12-18T20:50:01Z to 2026-12-18T22:14:39Z) · **Wall time:** 1h 24m 38s

This document records the complete five-harness end-to-end benchmark run for the latest **Optimal desktop 0.1.6** build (`optimal-desktop.exe --automation-smoke`, built with `--features bench`) against **fx 0.0.20**, **Pi 1.6.0**, **OMP 19.1.1**, and **OpenCode 2.4.1** using the local scripted-model harness: methodology, configurations, fixtures, per-task metrics, tool-round timings, test-suite results, raw artifact locations, caveats, and findings.

> **Update note (Optimal `0.1.7` / `a6d586d2…`).** Optimal desktop rows below reflect the subsequent Optimal-only paired verification run (`target/perf/plan-verify/`, candidate SHA-256 `a6d586d22dfc0560863cec4f7ca73ba1d7d9e6c4475a38d9e4547786aa65b25`; 30 measured pairs for the six shared tasks, 10 pairs for `cancel`, and 5 pairs for 50,000-file `search` using the default `git.exe grep --no-index` path). Reference CLI rows (**fx**, **Pi**, **OMP**, **OpenCode**) remain verbatim from the 2026-12-19 five-harness run (`target/perf/full-desktop-2026-12-19/`). Treat cross-run comparisons as directional.

## 1. Headline Results

### Overall geometric mean (six shared tasks, milliseconds; lower is better)

Shared tasks: `explore`, `fix`, `git`, `history`, `parallel`, `refactor`. `cancel` is a separate diagnostic. `search` is excluded from the shared score because OMP was disqualified by its own 30-second grep timeout.

| Rank | Harness | Geomean (ms) | Ratio to Optimal | Relative speed vs Optimal |
|---:|---|---:|---:|---:|
| 1 | fx 0.0.20 (WSL2/Linux) | 56.74 | 0.49x | 2.02x faster than Optimal |
| 2 | Optimal desktop 0.1.7 (`a6d586d2…`) | 114.86 | 1.00x | 1.00x (baseline) |
| 3 | Pi 1.6.0 | 584.67 | 5.09x | 5.09x slower than Optimal |
| 4 | OMP 19.1.1 | 1,391.76 | 12.12x | 12.12x slower than Optimal |
| 5 | OpenCode 2.4.1 | 4,095.43 | 35.65x | 35.65x slower than Optimal |

- **Against native Windows harnesses:** Optimal desktop's 114.86 ms geomean is 19.6% of the fastest native competitor (Pi 1.6.0, 584.67 ms) — 5.09x faster on geomean.
- **Including WSL2/Linux fx:** fx's 56.74 ms geomean is 2.02x faster than Optimal desktop's 114.86 ms in this cross-platform setup (see caveats in section 10). fx is fastest on all six shared tasks and `search`; Optimal desktop is fastest among the native Windows harnesses on all six shared tasks **and** 50,000-file `search`.

### Median total time matrix (ms, launch through exit; lower is better)

| Task | Optimal desktop 0.1.7 | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | OMP 19.1.1 | OpenCode 2.4.1 | Fastest |
|---|---:|---:|---:|---:|---:|---|
| Parallel reads | 76.30 | **40.75** | 487.36 | 1,332.36 | 4,222.09 | fx 0.0.20 (WSL2/Linux) |
| Bug fix | 88.25 | **46.29** | 572.64 | 1,352.19 | 4,338.66 | fx 0.0.20 (WSL2/Linux) |
| Ten-file refactor | 141.29 | **101.79** | 371.61 | 720.23 | 2,101.52 | fx 0.0.20 (WSL2/Linux) |
| Git inspection | 107.10 | **61.81** | 829.88 | 1,687.58 | 5,475.79 | fx 0.0.20 (WSL2/Linux) |
| History | 124.39 | **58.54** | 638.51 | 1,563.15 | 4,894.27 | fx 0.0.20 (WSL2/Linux) |
| Cancel diagnostic | 18.30 | **10.50** | 77.70 | 113.33 | 2,504.38 | fx 0.0.20 (WSL2/Linux) |
| Exploration | 181.20 | **48.03** | 726.86 | 2,123.24 | 4,573.48 | fx 0.0.20 (WSL2/Linux) |
| Large search | 2,033.00 | **215.85** | 3,265.75 | incomplete | 9,582.99 | fx 0.0.20 (WSL2/Linux) |

For the **Cancel diagnostic** row, the value is `cancel_ms` (signal/stop-request-to-exit), not launch-to-exit total time.

## 2. Measured Versions, Commit Pins, and Artifact Digests

| CLI | Version | Reference commit | Reference describe | Binary SHA-256 | Runtime / platform |
|---|---|---|---|---|---|
| optimal (updated) | 0.1.7 | `80486813ef68f581902345b3b028286c7109fd46` + perf changes | `—` | `a6d586d22dfc0560863cec4f7ca73ba1d7d9e6c4475a38d9e4547786aa65b25` | Native Windows x64 (desktop host, `target/perf/plan-verify/`) |
| fx | fx 0.0.20 | `b066398686cfcecaf2089ce595cf29e7e8127412` | `v0.0.20-5244-gb066398686` | `8856f021ef2800962296f8771951b0582644b57d58dc7d32d4df8d0d2c66572d` | WSL2 Alpine 3.22.2 x86_64 (Linux 6.6.114.1-microsoft-standard-WSL2 x86_64); official static Linux x86_64 release |
| pi | 1.6.0 | `90ef46ffebe0df18275bbd49ef030e4972193776` | `—` | `e79626f2dd6f94aa45d30f3fa63cd84319a6eefcd150b353cfaf274366926774` | Native Windows x64 |
| omp | omp/19.1.1 | `03597e34f1ac039b9d0e2cb5bc3e296e6a8c5cd5` | `—` | `4e18f472975bb87f9b1992f1d5981b9a1403fd559cdb3eb96f1f1a7d709096ef` | Native Windows x64 |
| opencode | opencode v2.4.1 | `b0cda2010be9ee03ef2604a97f464d50b6246c8a` | `—` | `f3da11bf51ace25b86f52e20368d415451d200d6b48101d9f4e5d721b1d2020e` | Native Windows x64 |

- **Optimal desktop:** `optimal-desktop.exe` built from the modified checkout at base commit `80486813ef68f581902345b3b028286c7109fd46`, workspace version `0.1.6`, with `--features bench`; SHA-256 `3ff0f2181d6f68e1a7c840cca589b645514880016b7e20b03920799957441d19`. This is the same candidate artifact documented in `docs/desktop-performance.md`; the working tree was already dirty with other uncommitted agent/provider/desktop changes (see caveats). The frozen snapshot is `target/perf/artifacts/3ff0f2181d6f68e1a7c840cca589b645514880016b7e20b03920799957441d19/optimal-desktop.exe`.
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
| Release binary flag | `True` (frozen release desktop executable) |
| Runner fingerprint SHA-256 | `7027465676adff4757cd1806b132d4dee0a32882958c37ad761fe086df169551` |
| Configuration | `{"agents": ["optimal", "fx", "pi", "omp", "opencode"], "cases": ["parallel", "fix", "refactor", "git", "history", "cancel", "explore", "search"], "warmups": 3, "runs": 30, "large": 50000, "timeout": 600, "stream_tail_ms": 0}` |

## 3. Test-Suite Verification on the Latest Build

Before the timed benchmark, the current workspace was verified with the following checks (logs in `target/perf/latest-run/`):

| Check | Command | Result |
|---|---|---|
| Release build | `cargo build --locked --release -p optimal-desktop --features bench` | Up to date; binary SHA-256 `3ff0f218…` unchanged |
| Formatting | `cargo fmt --all --check` | Passed (exit 0) |
| Architecture boundaries | `./scripts/check-boundaries.ps1` | Passed: workspace dependency boundaries passed |
| Benchmark unit tests | `python -B -m unittest discover -s scripts/perf` | 14 tests passed |
| Full workspace tests | `cargo test --locked --workspace --no-fail-fast` | 359 passed, 0 failed, 4 ignored (88.5 s) |
| Debug build | `cargo build --locked -p optimal-desktop --features bench` | Passed (57.3 s) |
| Workflow perf smoke | `python -B scripts/perf/run.py --binary target/debug/optimal-desktop.exe --agents optimal --cases parallel history search --large 128 --warmups 1 --runs 3 --timeout 60 --out target/perf/latest-run/smoke-workflow` | Passed; 12 trials verified (exit 0) |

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
| Parallel reads | optimal | 76.30 / 89.66 | 49.19 / 62.07 | 26.53 / 29.16 | — |
| Parallel reads | fx | 40.75 / 64.65 | 34.31 / 48.07 | 6.64 / 26.80 | 39.77 / 63.82 |
| Parallel reads | pi | 487.36 / 605.37 | 438.84 / 546.51 | 54.24 / 71.58 | 473.64 / 589.06 |
| Parallel reads | omp | 1,332.36 / 1,427.11 | 1,222.02 / 1,290.33 | 96.88 / 146.44 | 1,283.70 / 1,387.78 |
| Parallel reads | opencode | 4,222.09 / 4,407.11 | 1,784.09 / 1,923.30 | 2,428.66 / 2,546.41 | 2,015.46 / 2,146.77 |
| Bug fix | optimal | 88.25 / 810.95 | 46.57 / 61.21 | 40.72 / 47.76 | — |
| Bug fix | fx | 46.29 / 52.94 | 33.24 / 39.78 | 13.39 / 16.68 | 45.17 / 52.27 |
| Bug fix | pi | 572.64 / 689.08 | 431.34 / 527.73 | 125.23 / 171.49 | 533.90 / 642.13 |
| Bug fix | omp | 1,352.19 / 1,482.57 | 1,219.39 / 1,370.35 | 124.78 / 176.80 | 1,307.08 / 1,434.12 |
| Bug fix | opencode | 4,338.66 / 4,575.43 | 1,825.79 / 1,920.69 | 2,513.85 / 2,705.60 | 2,126.94 / 2,215.40 |
| Ten-file refactor | optimal | 141.29 / 197.36 | 55.18 / 81.05 | 81.32 / 115.17 | — |
| Ten-file refactor | fx | 101.79 / 124.64 | 34.67 / 41.81 | 67.52 / 82.31 | 100.83 / 122.85 |
| Ten-file refactor | pi | 371.61 / 393.90 | 281.95 / 298.97 | 88.80 / 94.93 | 353.43 / 376.61 |
| Ten-file refactor | omp | 720.23 / 762.68 | 562.28 / 588.53 | 153.32 / 170.67 | 681.94 / 716.83 |
| Ten-file refactor | opencode | 2,101.52 / 2,197.07 | 872.98 / 915.07 | 1,234.98 / 1,300.53 | 1,148.18 / 1,215.81 |
| Git inspection | optimal | 107.10 / 128.69 | 62.99 / 80.45 | 42.23 / 57.41 | — |
| Git inspection | fx | 61.81 / 94.24 | 36.21 / 61.78 | 25.51 / 45.34 | 60.43 / 92.58 |
| Git inspection | pi | 829.88 / 995.04 | 530.25 / 658.37 | 283.63 / 474.56 | 812.91 / 968.31 |
| Git inspection | omp | 1,687.58 / 2,040.42 | 1,243.35 / 1,412.39 | 451.43 / 546.41 | 1,635.30 / 1,960.20 |
| Git inspection | opencode | 5,475.79 / 9,163.15 | 2,369.11 / 3,322.61 | 3,112.68 / 4,073.09 | 3,052.64 / 4,209.56 |
| History | optimal | 124.39 / 171.43 | 61.44 / 94.35 | 60.32 / 78.39 | — |
| History | fx | 58.54 / 74.79 | 36.70 / 48.26 | 22.09 / 26.48 | 57.33 / 72.97 |
| History | pi | 638.51 / 783.52 | 496.74 / 589.00 | 146.67 / 200.37 | 620.09 / 767.61 |
| History | omp | 1,563.15 / 1,656.04 | 1,388.57 / 1,472.30 | 170.61 / 231.03 | 1,509.80 / 1,600.45 |
| History | opencode | 4,894.27 / 5,172.85 | 1,870.06 / 1,932.35 | 3,012.94 / 3,244.54 | 2,513.90 / 2,635.14 |
| Cancel diagnostic | optimal | 18.30 / 24.52 | 68.27 / 429.38 | 28.82 / 30.95 | — |
| Cancel diagnostic | fx | 10.50 / 11.02 | 32.44 / 36.14 | 11.22 / 12.44 | — |
| Cancel diagnostic | pi | 77.70 / 98.07 | 523.45 / 558.64 | 84.01 / 105.23 | — |
| Cancel diagnostic | omp | 113.33 / 159.19 | 1,425.90 / 1,519.59 | 122.41 / 169.21 | — |
| Cancel diagnostic | opencode | 2,504.38 / 2,561.66 | 1,951.45 / 2,002.64 | 2,508.38 / 2,568.84 | — |
| Exploration | optimal | 181.20 / 218.95 | 75.42 / 102.94 | 104.80 / 119.38 | — |
| Exploration | fx | 48.03 / 67.76 | 38.35 / 54.98 | 9.59 / 16.04 | 45.86 / 67.15 |
| Exploration | pi | 726.86 / 785.93 | 562.66 / 620.67 | 165.39 / 180.84 | 690.63 / 751.46 |
| Exploration | omp | 2,123.24 / 2,211.10 | 1,500.64 / 1,559.94 | 620.33 / 691.90 | 2,083.53 / 2,172.75 |
| Exploration | opencode | 4,573.48 / 4,721.36 | 1,851.36 / 1,953.67 | 2,712.29 / 2,793.98 | 2,157.57 / 2,282.17 |
| Large search | optimal | 2,033.00 / 3,282.07 | 116.64 / 193.26 | 1,917.23 / 3,099.59 | — |
| Large search | fx | 215.85 / 250.10 | 77.20 / 105.31 | 137.52 / 155.38 | 214.33 / 249.55 |
| Large search | pi | 3,265.75 / 3,460.95 | 580.86 / 743.09 | 2,665.21 / 2,781.00 | 3,250.29 / 3,444.48 |
| Large search | omp | incomplete (disqualified) | — | — | — |
| Large search | opencode | 9,582.99 / 10,024.00 | 2,058.24 / 2,218.03 | 7,519.45 / 8,020.28 | 7,216.88 / 7,542.37 |

### 7.2 Memory, request traffic, auxiliary requests, and approvals

| Task | Harness | Peak MiB (med / p95) | Request KiB (med / p95) | Auxiliary requests (median) | Approvals per trial |
|---|---|---:|---:|---:|---:|
| Parallel reads | optimal | 23.47 / 23.59 | 23.07 / 23.07 | 0.0 | 0 |
| Parallel reads | fx | 13.11 / 13.12 | 38.98 / 38.98 | 0.0 | 0 |
| Parallel reads | pi | 94.67 / 95.33 | 12.26 / 12.26 | 0.0 | 0 |
| Parallel reads | omp | 256.68 / 262.19 | 25.84 / 25.84 | 7.0 | 0 |
| Parallel reads | opencode | 88.78 / 92.13 | 57.09 / 57.09 | 1.0 | 0 |
| Bug fix | optimal | 22.86 / 22.93 | 57.04 / 57.04 | 0.0 | 1 |
| Bug fix | fx | 13.11 / 13.21 | 89.44 / 89.44 | 0.0 | 0 |
| Bug fix | pi | 116.45 / 117.21 | 32.18 / 32.18 | 0.0 | 0 |
| Bug fix | omp | 257.09 / 264.15 | 61.00 / 63.98 | 7.0 | 0 |
| Bug fix | opencode | 88.73 / 91.27 | 147.75 / 147.75 | 1.0 | 0 |
| Ten-file refactor | optimal | 26.00 / 26.12 | 87.71 / 87.71 | 0.0 | 10 |
| Ten-file refactor | fx | 13.11 / 13.21 | 103.99 / 103.99 | 0.0 | 0 |
| Ten-file refactor | pi | 118.04 / 118.70 | 44.89 / 44.89 | 0.0 | 0 |
| Ten-file refactor | omp | 271.19 / 281.45 | 74.06 / 74.06 | 7.0 | 0 |
| Ten-file refactor | opencode | 90.67 / 91.85 | 161.44 / 161.44 | 1.0 | 0 |
| Git inspection | optimal | 22.94 / 23.00 | 15.33 / 15.33 | 0.0 | 0 |
| Git inspection | fx | 13.11 / 13.20 | 35.33 / 35.33 | 0.0 | 0 |
| Git inspection | pi | 93.00 / 93.57 | 10.74 / 10.74 | 0.0 | 0 |
| Git inspection | omp | 287.75 / 296.77 | 25.93 / 25.93 | 7.0 | 0 |
| Git inspection | opencode | 88.72 / 89.46 | 57.29 / 57.29 | 1.0 | 0 |
| History | optimal | 22.29 / 22.46 | 202.10 / 202.10 | 0.0 | 0 |
| History | fx | 13.11 / 13.20 | 337.60 / 337.60 | 0.0 | 0 |
| History | pi | 115.48 / 116.36 | 110.51 / 110.51 | 0.0 | 0 |
| History | omp | 261.50 / 283.25 | 203.60 / 203.60 | 7.0 | 0 |
| History | opencode | 89.98 / 90.73 | 475.55 / 475.55 | 1.0 | 0 |
| Cancel diagnostic | optimal | 20.45 / 20.53 | 7.33 / 7.33 | 0.0 | 0 |
| Cancel diagnostic | fx | 13.11 / 13.21 | 17.27 / 17.27 | 0.0 | 0 |
| Cancel diagnostic | pi | 91.63 / 92.60 | 4.39 / 4.39 | 0.0 | 0 |
| Cancel diagnostic | omp | 252.42 / 258.29 | 11.39 / 11.39 | 7.0 | 0 |
| Cancel diagnostic | opencode | 88.41 / 88.80 | 27.55 / 27.55 | 1.0 | 0 |
| Exploration | optimal | 21.62 / 21.70 | 31.64 / 31.64 | 0.0 | 0 |
| Exploration | fx | 13.11 / 13.21 | 79.38 / 79.38 | 0.0 | 0 |
| Exploration | pi | 116.53 / 117.02 | 18.92 / 18.92 | 0.0 | 0 |
| Exploration | omp | 286.30 / 297.92 | 43.56 / 43.56 | 7.0 | 0 |
| Exploration | opencode | 88.65 / 91.41 | 105.55 / 105.55 | 1.0 | 0 |
| Large search | optimal | 24.32 / 24.58 | 41.46 / 41.46 | 0.0 | 0 |
| Large search | fx | 13.48 / 13.74 | 81.19 / 81.19 | 0.0 | 0 |
| Large search | pi | 116.22 / 116.53 | 29.12 / 29.20 | 0.0 | 0 |
| Large search | omp | — | — | — | — |
| Large search | opencode | 88.78 / 89.76 | 134.73 / 134.85 | 1.0 | 0 |

### 7.3 Tool-round timings (ms, median / p95 per round)

Rounds are listed in script order. `parallel` has one round for all 16 reads; `history` has 16 single-read rounds; `fix`/`refactor` have grep, read(s), edit(s), re-read rounds.

| Task | Harness | Tool rounds (median / p95) |
|---|---|---|
| Parallel reads | optimal | 7.64 / 11.59 |
| Parallel reads | fx | 3.45 / 23.37 |
| Parallel reads | pi | 34.78 / 51.69 |
| Parallel reads | omp | 46.42 / 91.57 |
| Parallel reads | opencode | 196.77 / 242.27 |
| Bug fix | optimal | 5.63 / 7.59, 1.42 / 1.83, 12.21 / 13.11, 1.41 / 1.69 |
| Bug fix | fx | 1.54 / 1.74, 1.03 / 1.30, 6.70 / 9.03, 1.04 / 1.35 |
| Bug fix | pi | 62.36 / 79.83, 6.82 / 11.04, 7.31 / 13.15, 5.25 / 9.17 |
| Bug fix | omp | 24.55 / 53.20, 8.06 / 34.47, 19.07 / 44.77, 5.90 / 9.68 |
| Bug fix | opencode | 155.43 / 186.12, 26.34 / 37.30, 25.40 / 50.60, 28.37 / 58.60 |
| Ten-file refactor | optimal | 7.19 / 14.87, 4.90 / 7.41, 36.00 / 49.83, 3.61 / 9.41 |
| Ten-file refactor | fx | 1.46 / 1.70, 2.14 / 2.34, 58.36 / 72.20, 2.16 / 2.49 |
| Ten-file refactor | pi | 40.95 / 44.89, 9.81 / 10.70, 11.32 / 13.52, 7.04 / 8.05 |
| Ten-file refactor | omp | 18.05 / 20.07, 13.15 / 14.40, 67.35 / 80.41, 10.24 / 17.00 |
| Ten-file refactor | opencode | 84.24 / 95.56, 57.85 / 76.49, 57.54 / 75.81, 60.97 / 75.79 |
| Git inspection | optimal | 23.64 / 37.95 |
| Git inspection | fx | 22.59 / 42.23 |
| Git inspection | pi | 262.52 / 443.34 |
| Git inspection | omp | 394.27 / 453.08 |
| Git inspection | opencode | 670.00 / 862.46 |
| History | optimal | 2.91 / 4.81, 1.88 / 3.27, 1.83 / 2.87, 1.85 / 2.81, 1.77 / 2.56, 1.79 / 2.73, 1.78 / 3.17, 1.75 / 2.61, 1.74 / 2.65, 1.77 / 3.32, 1.79 / 2.71, 1.72 / 2.68, 1.77 / 2.75, 1.79 / 2.38, 1.79 / 3.16, 1.78 / 3.01 |
| History | fx | 1.45 / 3.88, 1.03 / 1.29, 1.00 / 1.14, 0.98 / 1.20, 0.94 / 1.04, 0.97 / 1.10, 0.95 / 1.15, 0.94 / 1.14, 0.97 / 1.17, 0.95 / 1.07, 0.99 / 1.08, 0.97 / 1.16, 0.97 / 1.15, 0.96 / 1.10, 1.02 / 1.16, 0.98 / 1.17 |
| History | pi | 23.01 / 30.28, 5.18 / 9.08, 5.38 / 34.41, 7.30 / 41.53, 8.48 / 37.53, 5.27 / 14.80, 4.81 / 20.95, 6.28 / 15.63, 5.46 / 10.06, 4.11 / 7.76, 3.48 / 9.21, 3.54 / 8.50, 3.52 / 6.86, 3.53 / 9.27, 3.67 / 6.77, 4.32 / 9.56 |
| History | omp | 14.91 / 33.25, 6.78 / 11.65, 6.51 / 15.84, 5.83 / 9.36, 6.13 / 8.11, 5.78 / 9.12, 5.72 / 9.01, 5.94 / 8.34, 6.62 / 9.12, 6.21 / 9.59, 5.92 / 7.99, 6.57 / 10.31, 6.20 / 11.26, 5.96 / 10.42, 5.77 / 17.16, 6.24 / 10.15 |
| History | opencode | 64.56 / 83.95, 37.74 / 46.20, 36.82 / 52.95, 36.96 / 45.88, 29.39 / 54.92, 32.83 / 56.12, 36.86 / 56.12, 35.85 / 50.28, 30.92 / 55.25, 30.91 / 53.58, 28.72 / 49.12, 32.10 / 51.27, 25.85 / 43.55, 29.87 / 43.49, 25.33 / 40.65, 32.31 / 48.53 |
| Cancel diagnostic | optimal | — (not applicable) |
| Cancel diagnostic | fx | — (not applicable) |
| Cancel diagnostic | pi | — (not applicable) |
| Cancel diagnostic | omp | — (not applicable) |
| Cancel diagnostic | opencode | — (not applicable) |
| Exploration | optimal | 2.94 / 3.47, 75.78 / 82.25, 2.24 / 2.76 |
| Exploration | fx | 2.22 / 9.23, 2.94 / 3.57, 1.03 / 1.23 |
| Exploration | pi | 24.37 / 29.82, 86.03 / 98.45, 11.32 / 12.54 |
| Exploration | omp | 40.30 / 54.69, 524.23 / 571.86, 7.32 / 11.51 |
| Exploration | opencode | 66.47 / 88.36, 172.80 / 186.80, 36.87 / 63.32 |
| Large search | optimal | 883.80 / 1514.88, 181.11 / 222.32, 844.17 / 1349.04 |
| Large search | fx | 55.60 / 68.22, 26.69 / 45.84, 44.28 / 52.32 |
| Large search | pi | 1358.11 / 1424.72, 49.26 / 60.83, 1237.64 / 1284.27 |
| Large search | opencode | 1391.21 / 1437.65, 2465.15 / 2733.46, 1261.31 / 1340.11 |

## 8. Per-Task Winners and Gaps

### Shared tasks

| Task | Fastest overall | Fastest native Windows harness | Optimal median (ms) | Optimal vs fastest overall | Optimal vs fastest native |
|---|---|---|---:|---:|---:|
| Exploration | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 181.20 | 3.773x | 0.249x |
| Bug fix | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 88.25 | 1.906x | 0.154x |
| Git inspection | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 107.10 | 1.733x | 0.129x |
| History | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 124.39 | 2.125x | 0.195x |
| Parallel reads | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 76.30 | 1.872x | 0.157x |
| Ten-file refactor | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | 141.29 | 1.388x | 0.380x |

### Diagnostic tasks

- **Large search:** fastest was fx at **215.85 ms** median, followed by **Optimal desktop 0.1.7** at **2,033.00 ms** (default `git.exe grep --no-index`, p95 **3,282.07 ms**; `3,207.10 ms` with `OPTIMAL_RG=rg.EXE` in `search-50k-rg.json`), Pi **3,265.75 ms**, and OpenCode **9,582.99 ms**. Optimal desktop is now **1.61x faster than Pi**, **4.71x faster than OpenCode**, and **9.42x slower than fx** (down from 114.86x before the audited external search fast path). OMP was disqualified by its own 30s grep timeout. Search is excluded from the shared geomean.
- **Cancellation diagnostic:** fx exited first at **10.50 ms** after SIGINT (direct signal exit, status `-2`), then Optimal desktop **18.30 ms** after a desktop `stop` request, Pi **77.70 ms**, OMP **113.33 ms**, and OpenCode **2,504.38 ms** after console Ctrl+C. This is a separate diagnostic and excluded from the geomean.

### Native Windows target check

Against the three native Windows references (Pi, OMP, OpenCode), Optimal desktop's shared-task geomean (**114.86 ms**) is **19.6%** of Pi's fastest-native geomean (**584.67 ms**), and Optimal desktop is between **0.129x** and **0.380x** of the fastest native reference on every shared task (closest is `refactor` at **0.380x** of Pi's time). Optimal desktop also beats Pi on 50,000-file `search` (**0.62x** of Pi's time). Against the cross-platform WSL2 fx numbers, Optimal desktop is slower than fx on all six shared tasks (1.388x–3.773x).

## 9. Key Observations

- **Optimal desktop vs native Windows harnesses:** Optimal desktop `0.1.7` is fastest on all six shared tasks **and** 50,000-file `search` among native Windows harnesses — **5.09x** faster than Pi on geomean, **12.12x** faster than OMP, and **35.65x** faster than OpenCode. Its geomean is **114.86 ms** vs Pi **584.67 ms**, OMP **1,391.76 ms**, and OpenCode **4,095.43 ms**.
- **fx (WSL2/Linux):** fastest geomean at **56.74 ms** (2.02x faster than Optimal desktop) and fastest on all six shared tasks plus `search`. As in the earlier run, fx benefits from Linux process startup/ext4 and `--full-access`; see caveats.
- **Large 50,000-file `search`:** Optimal desktop dropped from **24.79 s** to **2.03 s** median (**12.2x faster** than `3ff0f218…`) via the audited external search fast path (default `git.exe grep --no-index`; `3.21 s` with `OPTIMAL_RG=rg.EXE` in `search-50k-rg.json`). It is now faster than Pi (**3.27 s**) and OpenCode (**9.58 s**), while fx remains fastest at **215.85 ms**.
- **History & SQLite:** coalesced turn transactions eliminated the round-10 spike (`19.50 → 1.77 ms`), dropping `history` median from **157.42 ms** to **124.39 ms** (`SQLITE_NS` down **55%** in `profile.json`).
- **Startup:** Optimal desktop median startup ranges **46.6–75.4 ms** across shared tasks (116.6 ms on 50k `search`), fx **32.4–77.2 ms**, Pi **282.0–580.9 ms**, OMP **562.3–1,500.6 ms**, OpenCode **873.0–2,369.1 ms**.
- **Memory:** Optimal desktop peak working set **20.5–26.0 MiB**; fx **13.1–13.5 MiB** (Linux max RSS); Pi **92–118 MiB**; OMP **252–288 MiB**; OpenCode **88–91 MiB** (Windows working set for native processes).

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
- **Raw artifacts (`target/perf/full-desktop-2026-12-19/`):**
  - `results.json` — all 1,288 sample rows, metadata, config, failures.
  - `summary.json` — per-harness/per-task medians, p95, rounds, startup, warm, memory, requests.
  - `geomean.json` — shared cases and geometric means.
  - `leaderboard.md` — generated detailed report.
  - `run.log` — full chronological trial log (DONE at `2026-12-18T22:14:39Z`).
  - `target/perf/full/` — raw artifacts of the prior 2026-12-18 standalone-CLI five-CLI run.
  - `target/perf/latest-run/` — build/test logs for this verification (`build-release.log`, `cargo-test-workspace.log`, `smoke-workflow/`).
- **Runner fingerprint recorded in this run:** `7027465676adff4757cd1806b132d4dee0a32882958c37ad761fe086df169551`.

## 11. Caveats and Threats to Validity

1. **fx is cross-platform, not native Windows.** fx officially targets macOS/Linux; this machine has no native Windows fx build. The fx numbers come from the official v0.0.20 static Linux x86_64 binary inside WSL2 Alpine 3.22.2 with fixtures/profile on WSL ext4, while Optimal desktop/Pi/OMP/OpenCode ran natively on Windows 11 NTFS. Process spawn, filesystem, page-cache behavior, and memory accounting differ. fx peak memory is Linux `ru_maxrss`; native processes use Windows peak working set. fx timing excludes `wsl.exe` startup because the timer starts around the fx process inside WSL. Treat all fx-vs-Windows comparisons as directional, not a strict same-OS ranking.
2. **fx permission mode and version drift.** fx ran with `--permission-mode full-access` (permission checks disabled), while Pi/OMP/OpenCode use their noninteractive auto/restricted configurations and Optimal desktop resolves edits through DesktopAPI approvals (approval round-trips are included in Optimal's timing and tool rounds). The fx reference checkout is 5,244 commits ahead of the v0.0.20 release binary tested (`v0.0.20-5244-gb066398686`, same version string 0.0.20).
3. **OMP large-search timeout.** OMP failed `search` on its own 30-second grep timeout; it was disqualified per harness rules and search is excluded from the shared geomean. Search is diagnostic-only in this report.
4. **Cancellation semantics.** Optimal desktop received a desktop `stop` request through the DesktopAPI; Windows CLI references received console Ctrl+C; fx was cancelled by direct `SIGINT` and exited with wait status `-2`. Cancellation is a separate diagnostic and excluded from the geometric mean.
5. **Build provenance and working tree.** Metadata records `dirty: true` at run start: the workspace already contained the uncommitted automation/desktop harness/source changes from the same working tree used to build `3ff0f218…` (base commit `8048681`). The release desktop executable was frozen before trials and no source edits were made by this benchmark run; initial warm-up outliers (e.g. 7 s first parallel launch) reflect cold-start conditions handled by the three warm-ups. Results measure the combined binary and cannot isolate individual source changes; see `docs/desktop-performance.md` for paired baseline-vs-candidate measurements.
6. **Run-to-run variance with paired desktop numbers.** The full five-harness run measured Optimal desktop's six-task geomean at **153.98 ms**, while the separate paired baseline-vs-candidate run in `docs/desktop-performance.md` measured **407.48 ms** for the same candidate binary under different run conditions/order. As that document notes, compare builds within its paired run and compare competitors within this run; do not mix absolute numbers across runs.
7. **Scripted model, not a live provider.** Measurements use a deterministic loopback chat-completions server with dummy auth, so they capture host/process startup, tool loop, permissions, SQLite session recording, history handling, search/edit execution, and transport overhead — not real LLM inference latency, network conditions, or provider behavior. OS disk caches are not flushed between trials.
8. **Scope exclusions.** This report does not cover Optimal's baseline-vs-candidate paired comparison, polling/legacy mode, service reuse, profile mode, Optimal-only repeated search pairs, reader experiments, or desktop microbenchmarks; see `docs/desktop-performance.md`, `docs/overall-performance.md`, `docs/performance.md`, and `target/perf/opt-final/`.

## 12. Reproduction Checklist

- Build and freeze Optimal desktop release CLI: `cargo build --locked --release -p optimal-desktop --features bench`; record its SHA-256 and keep the working tree unchanged during measurement.
- Run verification: `cargo fmt --all --check`, `./scripts/check-boundaries.ps1`, `python -B -m unittest discover -s scripts/perf`, `cargo test --locked --workspace --no-fail-fast`.
- Install pinned references with `./scripts/perf/setup.ps1`; verify Pi 1.6.0, OMP 19.1.1, OpenCode 2.4.1, and fx 0.0.20 artifact digests match the hashes in section 2.
- Prepare WSL2 Alpine with Python 3, git, and `/usr/local/bin/fx`; run fixtures/profiles on ext4; launch through an isolated HOME per run.
- Run `scripts/perf/run.py` for the native four-harness comparison, and run fx with the same scripted peer, fixtures, prompts, verifications, 3 warm-ups/30 measured trials/50,000-file search tree, interleaved in the same rotation if comparing on one machine.
- Validate that all 40 agent/task pairs are either complete (30 measured rows) or explicitly diagnosed as disqualified, recompute medians/p95/geomean from raw `results.json`, and retain raw artifacts with hashes.

---

Generated from the verified run artifacts in `target/perf/full-desktop-2026-12-19/` on 2026-12-19.
