# Windows harness performance

See [Overall runtime measurements](overall-performance.md) for the seven-workload cold-process comparison, service reuse and approval-channel benchmarks.

Use a Windows x64 machine with local NTFS storage, Git for Windows, ripgrep on PATH, Node 24, Python 3.11 or later, PowerShell 7 and the [Rust build prerequisites](phase-0.md). Run from the repository root. The installer downloads the Pi 1.6.0 and OpenCode 2.4.1 releases from npm and verifies OMP 19.1.1 against the pinned SHA-256. All three live under `target/perf/tools`. An existing managed Pi installation at that version also works.

```powershell
./scripts/perf/setup.ps1
cargo build --locked --release -p optimal-cli --features service
python -B scripts/perf/run.py --runs 1 --warmups 0 --large 200 --out target/perf/smoke
python -B scripts/perf/run.py
```

The full suite launches 1,056 CLI processes before approval helpers and reconstructs 132 large trees. Allow several hours. Keep power mode, filesystem, antivirus policy, build settings and competing workloads consistent. Each trial gets a new directory under TEMP. A separate temporary profile per CLI persists through the run. Timings exclude fixture generation, cleanup, and independent verification. They include CLI startup, background model requests, approval handling and shutdown. CLI releases are matched by version to the reference checkouts. JSON records the reference commits and artifact digests separately.

## What the numbers mean

- **Startup** measures process creation through the first task request received at the loopback server. Operating system disk caches remain intact.
- **Warm** measures the remainder of that process until exit. **First response** measures arrival of the final answer marker at the output reader. The scripted turns before that marker contain only tool calls.
- **Tool rounds** measure the gap from sending a tool batch to receiving the next model request. Each gap includes tool execution, approval, history processing and transport. A parallel batch has a single round time.
- **Memory** is the CLI process's peak Windows working set. Request bytes include auxiliary requests. A temporary job owns each CLI and its helpers.
- **Total** measures launch through process exit. Compare geometric means of median total times on shared, fully verified tasks. P95 uses nearest rank. The target is at most 80% of the best reference's overall time and at most 110% of the fastest reference per task. A partial run cannot certify this target.

The server streams OpenAI-compatible responses on an ephemeral loopback port using dummy authentication. It emits the same logical tool calls, translated to each CLI's native schema. Optimal's edits use revisions from the prior reads and require a matching approval ID and exact planned operation. The approval helper uses the native durable session CLI. Reference tools are restricted to the fixture tasks, with automatic permissions in disposable profiles. CLI update checks and provider discovery capabilities differ. This is a scripted model benchmark, not an OS network sandbox.

The small fixture contains 16 source files. Exploration adds 1,000 generated files. Large search adds 50,000 files and tests rare, common and absent markers. Other tasks read 16 files together, fix one function, refactor ten functions, inspect a staged change, an unstaged change and an untracked file, or read files across 16 turns. Verification checks returned tool data and source contents, then runs the deterministic function tests on verified source. Git review uses Optimal's native Git tool and native shell tools in the references. Cancellation sends Ctrl+C in an isolated console during a held stream. It is a separate diagnostic. Unconfirmed reference shutdown is reported separately.

## Comparing builds

```powershell
python -B scripts/perf/paired.py target/optimal-before.exe target/release/optimal.exe --case git
python -B scripts/perf/run.py --agents optimal --cases parallel --stream-tail-ms 100 --out target/perf/tail
cargo test --locked -p optimal-workspace --lib compare_bounded_search_reads -- --ignored --nocapture
python -B -m unittest discover -s scripts/perf
```

Save the earlier release executable before rebuilding. The paired command alternates order and records individual samples in `target/perf/paired-git.json`. The Rust microbenchmark compares validated reads of 512 small files in one thread and pools of four, eight and sixteen workers. It excludes model and search traversal time. Use `--stream-tail-ms` to delay the terminal event after complete tool arguments and compare the subsequent round with the default zero-delay run. The delay is included in total time and excluded from the tool gap.

### Measuring sparse searches

The Optimal-only cases `search-filename` and `search-content` each issue the same query twice in a fresh CLI process. The server checks that both tool responses contain exactly one expected result from `src/f15.py` without truncation. Paired output lists the first and repeated tool rounds in milliseconds, in that order. Use separate output files for each comparison.

```powershell
foreach ($case in 'search-filename', 'search-content') {
    python -B scripts/perf/paired.py target/perf/search-before.exe target/perf/search-adaptive.exe --case $case --large 2000 --warmups 0 --runs 4 --out "target/perf/$case-2000.json"
    python -B scripts/perf/paired.py target/perf/search-before.exe target/perf/search-adaptive.exe --case $case --large 50000 --reuse-tree --warmups 0 --runs 4 --out "target/perf/$case-50000.json"
}
```

By default each process gets newly generated files. With `--reuse-tree`, the runner creates a single temporary project and pre-reads it with an unmeasured content search before alternating builds. This measures repeated use of an existing project. The first round is the first query in that process. Remove `--reuse-tree` to include the cost of first access to newly generated files. Neither mode clears Windows filesystem caches. Keep the two executable paths unchanged throughout the run.

### Search diagnostics on 15 December 2026

Four alternating pairs of Windows release builds ran each query twice. For 2,000 files each process received a fresh project. For 50,000 files both modes used the same pre-read project. A separate benchmark was running concurrently and host load varied substantially. Each p95 below is the largest of four samples. Treat these as local diagnostics.

| Generated files | Query | Round | Before median (ms) | After median (ms) | Before p95 (ms) | After p95 (ms) |
|---:|---|---|---:|---:|---:|---:|
| 2,000 | Filename | First | 24,543.86 | 49.03 | 36,252.70 | 100.14 |
| 2,000 | Filename | Repeat | 778.58 | 38.14 | 1,741.08 | 77.14 |
| 2,000 | Content | First | 1,732.08 | 1,426.55 | 2,721.69 | 2,295.88 |
| 2,000 | Content | Repeat | 259.60 | 195.42 | 571.22 | 534.15 |
| 50,000 | Filename | First | 5,860.65 | 285.45 | 5,902.82 | 293.77 |
| 50,000 | Filename | Repeat | 5,856.87 | 288.38 | 6,895.08 | 297.90 |
| 50,000 | Content | First | 4,575.39 | 5,070.22 | 16,058.98 | 12,756.04 |
| 50,000 | Content | Repeat | 4,899.99 | 10,338.78 | 16,951.88 | 13,324.67 |

The large content run slowed during testing. A separate six-pair recheck on a pre-read tree gave the following results. The slowdown did not repeat. The variation between runs limits the conclusions about content performance.

| 50,000-file content recheck | Before median (ms) | After median (ms) | Before p95 (ms) | After p95 (ms) |
|---|---:|---:|---:|---:|
| First | 11,486.35 | 10,296.58 | 11,989.42 | 11,181.67 |
| Repeat | 11,349.37 | 10,274.94 | 11,926.22 | 10,626.85 |

An additional fresh 50,000-file filename trial timed out on the original executable at 1,200 seconds after the first response. The changed build took 1,602 ms and 1,103 ms for the two rounds. The incomplete pair is excluded from the tables.

Six additional pairs compared the adaptive reader pool with a fixed four-worker pool on fresh 2,000-file content searches. Adaptive reads won on first access (1,436 vs 3,297 ms median) and lost on repeats (182 vs 126 ms). The adaptive configuration had the lower median process time for both queries combined (1,700 vs 3,508 ms).

### Harness cross-checks

All eight original harness cases passed verification in four alternating pairs using the 2,000-file search fixture. Under concurrent load, two 20-pair follow-ups for parallel reads and bug fixes showed timing changes that varied with the run and executable name. The following comparisons used separate copies named `optimal.exe` after the other benchmark finished. They include three warm-ups and 30 measured pairs, with elapsed time measured from launch through exit.

| Task | Before median (ms) | After median (ms) | Before p95 (ms) | After p95 (ms) |
|---|---:|---:|---:|---:|
| Parallel reads | 83.70 | 84.36 | 92.02 | 97.35 |
| Bug fix | 400.67 | 387.34 | 924.84 | 790.40 |
| Ten-file refactor | 1,365.78 | 1,508.12 | 4,408.48 | 2,131.02 |
| Ten-file refactor recheck | 1,404.60 | 1,321.85 | 1,910.36 | 1,788.75 |

The first refactor comparison exceeded the 5% median regression threshold. The second 30-pair run did not reproduce it. The edit round accounted for most of the time in both runs.

The separate cross-CLI run in `target/perf/full` used a release path that changed during its refactor trials. Its Optimal refactor row may contain more than one executable version. Use the independent paired results above for this comparison.

## Reporting and regression checks

The default comparison writes raw `results.json`, `summary.json` with medians and p95 values, `leaderboard.md` and `alerts.json` under `target/perf/latest`. Use `--baseline path/to/results.json` with the same host and configuration. The first failed trial disqualifies that CLI for that scenario and stops its remaining repetitions. The report still shows gaps against completed references outside the ranking.

Exit 1 indicates failed Optimal verification or a runner error. Exit 2 indicates a regression candidate. Exit 3 indicates an incomplete reference comparison, and exit 4 indicates both an incomplete reference comparison and a regression candidate. Run `./scripts/perf/weekly.ps1` to rerun candidates, flag matching regressions above 5% median or 10% p95, and keep the previous baseline if either run regresses. A reference failure fails the weekly job but allows a fully verified Optimal run to serve as the Optimal regression baseline.

For GitHub Actions, register a dedicated Windows runner labeled `optimal-perf` with a persistent work directory. Manual dispatch works independently of scheduling. To move the weekly comparison to GitHub, disable the local schedule and set the repository variable `OPTIMAL_PERF_WEEKLY` to `true`. The workflow runs Sundays at 04:00 India time after it reaches the default branch. Pull requests use hosted runners with smaller fixtures and deterministic correctness checks.

## Local paired measurements

On 15 December 2026 the Windows x64 development machine ran three warm-ups and 30 measured trials per release executable, alternating the order. Each row compares two successive builds of Optimal based on `071fd3c`. The Git pair covers the workspace changes including concurrent diffs. The refactor pair covers the approval polling and SQLite inspection changes. Timings include CLI startup and exit.

| Task | Before median | After median | Before p95 | After p95 | Median reduction |
|---|---:|---:|---:|---:|---:|
| Git review | 872.27 ms | 706.30 ms | 1,152.45 ms | 934.68 ms | 19.0% |
| Ten-file refactor | 1,521.97 ms | 997.76 ms | 1,937.47 ms | 1,560.00 ms | 34.4% |

The Git tool round fell from 556.58 to 402.77 ms and the edit round from 1,250.69 to 753.38 ms. These are within-machine measurements of two groups of changes. They cannot establish a lead over the other CLIs or isolate each individual change.

### Remaining losses in a single diagnostic pass

The same day, a separate run used the final release build and all three pinned references on Windows 11 build 26300 with 24 logical processors. Reproduce the workload with the command below. Each CLI ran once per task. These numbers identify where to investigate and have no statistical confidence attached.

```powershell
python -B scripts/perf/run.py --cases search explore refactor parallel history fix git cancel --warmups 0 --runs 1 --out target/perf/diagnostic
```

| Task by time lost | Optimal | Fastest completed reference | Gap |
|---|---:|---:|---:|
| 50,000-file search | 83,510 ms | Pi 13,791 ms | +69,719 ms |
| Exploration | 1,096 ms | Pi 953 ms | +143 ms |
| Ten-file refactor | 890 ms | Pi 862 ms | +27 ms |

OMP's grep timed out at 30 seconds, excluding large search from the shared ranking. Optimal's rare, common and absent search rounds took 66,306 ms, 44 ms and 10,553 ms. The first full traversal dominates. Exploration also exceeded the per-task limit. Optimal was fastest in parallel reading, bug fix, Git review and history. The geometric means across the six completed shared tasks were 356 ms for Optimal, 1,019 ms for Pi, 2,887 ms for OMP and 7,027 ms for OpenCode. The full competitive target remains unverified.
