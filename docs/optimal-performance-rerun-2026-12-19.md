# Optimal Desktop performance follow-up, 19 December 2026

The new build reduced the seven-task fresh-launch time by **5.1%**. The open-app score improved by **1.4%**, with enough uncertainty that a small slowdown is still possible. Both history comparisons showed lower end-to-end p95. Neither mode approached 10×.

| Mode | Baseline (ms) | Candidate (ms) | Speedup | Approximate 95% interval | 10× budget (ms) |
|---|---:|---:|---:|---:|---:|
| Fresh launch | 195.48 | 185.61 | 1.053× | 1.015–1.082× | 19.55 |
| Open app | 81.66 | 80.48 | 1.015× | 0.971–1.066× | 8.17 |

Each score is the geometric mean of seven task medians, weighted equally. Speedup divides baseline time by candidate time. We resampled trial pairs within each workload 5,000 times and used the 2.5th and 97.5th percentiles of the resulting ratios. The intervals describe variation on this machine. They cannot account for all time-dependent effects. The [previous investigation](optimal-performance-investigation-2026-12-19.md) used separate consecutive open-app runs. The rerun kept both hosts open and alternated which went first to reduce sensitivity to changing system load.

## Full rerun

All cells show baseline → candidate in milliseconds. Cancellation is separate and measures the time from stop request through host exit or, in the open app, through replay after inactivity. The [results CSV](optimal-performance-rerun-2026-12-19.csv) also includes startup, time after the first request, request bytes and peak memory.

| Task | Fresh median | Fresh p95 | Open median | Open p95 |
|---|---:|---:|---:|---:|
| Parallel reads | 109.34 → 99.64 | 343.83 → 124.60 | 18.49 → 18.12 | 63.94 → 32.92 |
| Bug fix | 130.56 → 124.87 | 166.71 → 138.32 | 39.10 → 39.09 | 60.44 → 68.20 |
| Ten-file refactor | 132.79 → 120.59 | 238.14 → 187.31 | 87.32 → 80.47 | 131.17 → 127.61 |
| Git inspection | 122.19 → 112.32 | 286.56 → 128.81 | 31.22 → 32.86 | 44.62 → 41.22 |
| History | 125.71 → 122.66 | 547.71 → 481.97 | 46.58 → 45.30 | 88.86 → 75.51 |
| Exploration | 189.76 → 180.28 | 204.63 → 246.73 | 87.26 → 85.58 | 152.78 → 129.08 |
| Large search | 1,974.00 → 2,036.48 | 3,946.31 → 4,005.33 | 3,022.27 → 3,010.88 | 3,461.57 → 3,948.02 |
| Cancellation | 17.83 → 15.31 | 21.85 → 23.50 | 1.60 → 1.52 | 2.59 → 2.50 |

The median peak working set decreased in all 16 comparisons. The refactor went from 26.34 to 25.36 MiB on a fresh launch and from 37.00 to 34.34 MiB in the open app. Peaks cover the host's lifetime and exclude its child processes. Request byte medians matched between builds on every task.

## What changed

**Database creation.** A host-only trace observed stalls while the baseline created its rollback journal and switched to write-ahead logging (WAL). One launch took 1,139 ms to become ready without a task. For a missing database, the new code creates the empty schema in a private file in the same directory, switches to WAL after the last schema write, closes SQLite and flushes the complete file before publishing it without replacing an existing file. Only this disposable schema has synchronous writes disabled. The live database still uses WAL and `synchronous=NORMAL`. Existing databases follow the existing validation and migration path. This optimization applies to first creation, so the fresh-database automation result cannot predict reopening a populated desktop database.

**Session setup and replay.** Configuration now reuses prepared statements and skips two lookups for a newly inserted session. Existing sessions still check workspace identity and pending questions. Automation can forward validated event payloads as raw JSON without constructing and copying a full JSON tree for each response. The ordinary typed replay API remains available. The candidate includes the earlier workspace and runtime edits, so the headline scores measure the combined build.

In 40 separate open-app pairs, median replay times fell from 1.83 to 0.84 ms for parallel reads, 1.54 to 0.70 ms for history and 3.63 to 1.54 ms for the refactor. These are individual requests. For example, the full open-app history task still includes 16 model and tool rounds.

We repeated this diagnostic after the candidate host's peak working set jumped from 23.98 to 39.25 MiB in one parallel trial and stayed higher for subsequent tasks. The spike did not recur. In the second 40-pair run the candidate used less peak memory on all five tasks, with history replay at 3.22 → 1.58 ms and refactor replay at 4.55 → 1.94 ms. Full refactor p95 went from 178.48 → 213.24 ms in the first diagnostic and 122.61 → 116.35 ms in the repeat.

**Fresh history diagnostics.** A separate 120-pair instrumented run measured median total time of 134.61 → 127.45 ms and p95 of 286.58 → 272.98 ms. Host-ready p95 improved from 115.15 to 48.21 ms. First-task setup p95 rose from 27.86 to 36.04 ms and shutdown p95 from 84.64 to 116.06 ms. Some work moved into the first live transaction. Both builds still had occasional trials over one second. The end-to-end history regression from the prior investigation did not repeat, but slow shutdowns remain.

## Rechecking the slower cases

The main rerun flagged a median increase over 5% for open-app Git and a p95 increase over 10% for open-app bug fix, open-app large search and fresh exploration. No median peak memory increase crossed 20%. The following checks used new workspaces and the same two executables. They are excluded from the scores above.

| Check | Measured pairs | Median (ms) | p95 (ms) |
|---|---:|---:|---:|
| Git inspection, open | 80 | 32.33 → 32.19 | 49.55 → 46.49 |
| Bug fix, open | 80 | 40.98 → 40.34 | 66.21 → 63.64 |
| Large search, open | 30 | 4,398.95 → 4,276.39 | 5,929.93 → 4,764.90 |
| Exploration, fresh | 80 | 182.78 → 173.12 | 222.54 → 258.37 |
| Exploration, fresh with profiling | 200 | 245.26 → 236.62 | 310.46 → 304.10 |
| Exploration, fresh without profiling | 200 | 251.99 → 243.18 | 542.03 → 553.93 |

**Exploration still has a slower p95 in ordinary runs.** In the 80-pair check, four of the candidate's five slowest samples spent 160–284 ms before the first request. The search round itself had similar p95 at 81.53 → 82.37 ms. In the larger instrumented check, host-ready p95 improved from 73.66 to 66.10 ms while time to first request rose from 121.15 to 130.55 ms at p95. In the final 200 pairs without profiling, the candidate's median improved by 3.5% and p95 increased by 2.2%, below the 10% recheck threshold. Both builds had frequent stalls, with 29 baseline and 23 candidate trials over 500 ms. Absolute times varied too much to infer a change from one pass to another.

The open-app flags did not repeat. Large search is especially variable. The slowest open-app candidate trial spent 6.82 of 7.03 seconds in the rare and absent searches. In the main run the same two scans took median times of 1.54 and 1.32 seconds respectively. Even eliminating all setup and replay would leave those scans far above a 301 ms tenfold target for the task. The next useful experiment is to separate filesystem traversal and external search process time on a fixed-power machine, while checking fresh workspaces for correct exclusions, ordering, truncation and concurrent changes.

## Reproduction

The main comparison used 3 warm-ups followed by 30 measured pairs per core task and 90 pairs for cancellation in each mode. All 1,200 measured trials and 96 warm-ups passed verification. Each trial creates a fresh workspace, including 1,000 added files for exploration and 50,000 for large search. Setup and cleanup are outside timing. The scripted loopback provider measures the automation host without rendered UI or live model latency. The open hosts have independent databases. A pipe idle for over 50 seconds is closed before the next task to avoid the server's 60-second timeout. The next request includes reconnect time. We retained outliers and used nearest-rank p95.

Windows 11 x64 build 26300. Both builds include the pre-existing provider retry change on top of `e88bae95e02e942b4808987342c4281644d38db8`. The Rust build command was `cargo build --locked --offline --release -p optimal-desktop --features bench -j 3`. Other desktop, provider and context-inspection work appeared in the shared working tree after compilation. The performance numbers refer to the frozen binaries below and exclude that later work.

| Artifact | SHA-256 |
|---|---|
| Original baseline | `5796980669fdf3ef9fa47836620e2ee062af07d5ed9f95a9e8f7ccc97ec85ed6` |
| Follow-up candidate | `305e3c3c701fa55ff52d894eda33bc9453479495c14ca3049bebf9c6bcbf03ba` |
| Runner | `dc4aeea768cc59a20c1fdefe20c80e6ca96174a98d461da24395a362ecf62a4d` |

The combined workspace passed 377 Rust tests with 4 ignored and all 19 Python tests. The candidate also passed its targeted runtime and desktop tests, formatting, dependency boundaries and Clippy. Cargo warned about the existing unused `ignore` and `parking_lot` manifest entries. Tests cover concurrent database creation, preserving an existing destination, reopening the standalone image, SQLite integrity, normal WAL settings, replay equivalence across cursors, and keeping the paired service hosts separate.

Local checkpoints, logs, the CSV of individual measured trials (`pairs.csv`), and diagnostic scripts are in `target/perf/speed-investigation/tail/`. The main checkpoints use the prefixes `core-` and `stop-`. The uninstrumented rechecks are in `check-short.json`, `check-search.json`, `check-explore.json` and `check-explore-200.json`. The separate diagnostics are in `rpc.json`, `rpc-repeat.json`, `history-check.json`, `explore-check.json` and `host.json`. Run from the repository root with the two saved executables and an unused output directory.

```powershell
$d = 'target/perf/speed-investigation'
$out = "$d/repeat-tail"
New-Item -ItemType Directory -Path $out -ErrorAction Stop | Out-Null
foreach ($name in 'stop-cold', 'stop-service-paired', 'core-service-paired', 'core-cold') {
    $suite, $mode = $name -split '-', 2
    $extra = if ($suite -eq 'stop') { @('--cases', 'cancel', '--runs', '90') } else { @() }
    python -B scripts/perf/overall.py --mode $mode --baseline "$d/base.exe" --candidate "$d/tail/next.exe" --out "$out/$name.json" @extra
    if ($LASTEXITCODE) { throw "Failed $name" }
    python -B scripts/perf/overall_report.py "$out/$name.json" --out "$out/$name.md"
    if ($LASTEXITCODE) { throw "Failed to verify $name" }
}
```
