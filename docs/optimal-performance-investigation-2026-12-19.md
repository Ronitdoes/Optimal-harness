# Optimal Desktop 0.1.7 performance investigation

**Update** — The [follow-up run](optimal-performance-rerun-2026-12-19.md) measured the later database and replay changes against the same baseline. The results below describe the first candidate.

**No additional 10× end-to-end improvement was measured.** The [published 12.12× result](benchmarks-desktop-2026-12-19.md#1-headline-results) compares Optimal with OMP on six shared tasks. Here both builds are Optimal. The seven-task score includes large search. The eighth row in the published table is the cancellation diagnostic, measured separately here too.

## Results

Each score is the geometric mean of seven median task durations in milliseconds, with equal weight per task. Speedup is baseline divided by candidate. A value above 1 means faster. Compare builds within a row because the machine's absolute timings changed substantially between passes.

| Pass | Mode | Baseline | Candidate | Speedup | 10× target |
|---|---|---:|---:|---:|---:|
| First | Fresh process | 503.00 | 503.60 | 0.9988× | 50.30 |
| First | Open app | 55.50 | 55.55 | 0.9992× | 5.55 |
| Repeat | Fresh process | 154.35 | 154.19 | 1.0010× | 15.43 |
| Repeat | Open app | 53.61 | 55.94 | 0.9584× | 5.36 |

The repeat took **4.3% longer** in the open app. The changes reduced some filesystem work and improved the parallel read step consistently in the open app. These measurements do not establish a whole-task speedup or justify accepting a persistent regression.

### Repeat by workload

All cells are baseline → candidate in milliseconds. The [full CSV](optimal-performance-2026-12-19.csv) includes both passes, median and p95 peak working set, startup, time after the first request and request bytes. The CSV uses `verified` for the first pass and `confirm` for the repeat.

| Task | Fresh median | Fresh p95 | Open median | Open p95 |
|---|---:|---:|---:|---:|
| Parallel reads | 79.16 → 78.58 | 106.03 → 108.18 | 12.38 → 12.40 | 42.39 → 33.10 |
| Bug fix | 107.56 → 106.32 | 134.74 → 144.58 | 32.47 → 33.61 | 60.70 → 53.46 |
| Ten-file refactor | 131.07 → 125.70 | 521.08 → 733.42 | 50.40 → 50.88 | 111.12 → 72.28 |
| Git inspection | 84.63 → 85.54 | 137.49 → 109.06 | 20.52 → 20.99 | 30.67 → 33.22 |
| History | 103.18 → 102.24 | 118.72 → 785.03 | 36.32 → 41.59 | 70.94 → 66.82 |
| Exploration | 116.80 → 121.45 | 151.14 → 481.30 | 49.05 → 53.08 | 83.38 → 75.49 |
| Large search | 1,833.57 → 1,857.56 | 2,275.68 → 2,000.85 | 1,718.07 → 1,743.12 | 1,811.94 → 2,105.46 |
| Cancellation | 15.84 → 16.23 | 19.85 → 22.19 | 1.46 → 1.35 | 2.05 → 1.93 |

Cancellation measures stop request through process exit on a fresh launch and through replay after inactivity on an open host. The CSV's startup and after-request columns describe the full trial even in this row. Medians of individual phases need not add up to the median total.

No median peak working set increased by more than the 20% recheck threshold. In the repeat, ten-file refactoring used 26.29 → 26.32 MiB on a fresh launch. By large search the persistent hosts had reached 43.95 → 43.94 MiB. The host peak is cumulative over its lifetime and excludes child processes.

### Independent checks

We flagged increases over 5% in median duration, 10% in p95 duration or 20% in median peak working set. These are investigation thresholds, not statistical significance tests. The first pass flagged fresh p95 for parallel reads, bug fix and history. In the open app it flagged Git median, bug fix p95 and both cancellation timings. The second pass flagged fresh p95 for refactor, history, exploration and cancellation, open-app medians for history and exploration, and open-app p95 for search.

We then alternated the two builds on each of 60 measured pairs per short task and mode, after three warm-ups each. In the open-app check both hosts stayed open. No open-app metric crossed the thresholds. Fresh p95 remained a concern for bug fix, history and cancellation.

| Task | Fresh median | Fresh p95 | Open median | Open p95 |
|---|---:|---:|---:|---:|
| Parallel reads | 114.09 → 115.83 | 201.97 → 150.59 | 22.32 → 21.64 | 39.77 → 35.13 |
| Bug fix | 143.92 → 146.77 | 161.57 → 226.98 | 43.47 → 44.41 | 61.35 → 61.77 |
| Ten-file refactor | 183.08 → 186.00 | 548.05 → 309.11 | 56.89 → 55.77 | 84.73 → 81.04 |
| Git inspection | 123.33 → 122.51 | 148.23 → 146.15 | 32.86 → 33.53 | 50.21 → 50.25 |
| History | 130.84 → 128.37 | 194.89 → 458.24 | 57.69 → 56.30 | 89.70 → 89.14 |
| Exploration | 188.66 → 185.25 | 223.30 → 208.68 | 91.53 → 91.34 | 114.14 → 116.68 |
| Cancellation | 14.86 → 14.63 | 23.35 → 30.71 | 1.94 → 1.91 | 3.33 → 3.04 |

Large search was outside this short-task check. Its open-app p95 increase of 16.2% on the repeat remains unresolved. The first fresh search pass also had a large shift in both builds, from roughly 12 seconds to 2 seconds within the same run. The cause is unknown. No cross-pass speedup should be inferred.

## What changed and where time went

- **File reads.** Overlapping sibling reads share a pinned parent directory. The last reader releases the handles. Each file still gets its own validation, identity and revision. Reads with a known length from a write-denying handle reuse that length and reject oversized or short input. The shared slot adds a lock and helps only when reads overlap in the same directory.
- **Git and search.** Native Git reuses directory enumeration to skip probes for missing ignore files within one inspection. Git metadata and the search copy path use bounded reads. Git's open-app tool round still took 15.28 → 15.61 ms in the repeat.
- **Storage.** Execution ownership and recovery run in one trip to the SQLite worker. An already configured service branch skips redundant insert attempts. Standalone session creation remains available. These changes were measured together, so the timings cannot isolate the contribution of each edit.
- **Harness.** The service profiler records per-trial counter changes. The reporter checks matching complete service runs and uses stop latency for cancellation. Verification checks the replayed cancellation outcome, Git status and both diffs, ordered search results and truncation, approvals and final file contents.

The open-app parallel read round took **6.66 → 6.20**, **6.43 → 5.99** and **10.64 → 9.82 ms** in three comparisons, about 7–8% less time. The first batch of reads in the refactor took 3.17 → 2.94, 3.08 → 2.93 and 3.61 → 3.33 ms. These rounds include transport and request preparation. On a fresh launch, the first provider request alone took a median 50.16 ms of the baseline's 79.16 ms parallel task in the repeat. Its 10× budget would be 7.92 ms for the entire task.

Separate instrumented runs with 2 warm-ups and 10 measured trials per build confirmed median directory opens fell from 25 to 10 for parallel reads and from 51 to 34 for the refactor. History stayed at 25. Git inspection file opens fell from 25 to 23. These counter runs are excluded from all timing scores.

History reads the same 16 files in 16 sequential rounds. It sent 206,949 bytes against 23,619 for a single parallel batch. Changing those turns would change the workload. The 785 ms fresh history p95 sample included 345 ms before the first request, about 28 ms in tool rounds and 406 ms after replay.

**Fresh history p95 was worse in all three comparisons.** A fourth, instrumented check with 120 measured pairs reproduced it. Median total was 142.44 → 141.14 ms and p95 was 229.89 → 527.07 ms. Of the candidate's seven slowest trials, five spent 631–979 ms waiting for the host to become ready and two spent 415–576 ms shutting down. Median combined tool time was 35.37 → 35.52 ms. A separate 180-pair control launching only `--version` had p95 of 24.78 → 25.16 ms. Both builds experienced occasional long delays in automation. These samples locate the delays but do not establish their cause. Before shipping for performance, trace process startup, database opening and shutdown on a quiet machine and isolate each production change.

For large search, the baseline open-app rare and absent searches took 812 and 801 ms in the repeat. The common marker reached its cap in 98 ms. The two exhaustive scans account for most of the 1,718 ms task. A fresh 1,000-file exploration sweep measured median search times of 314, 250, 240 and 239 ms with 4, 8, 16 and 32 workers, respectively, and 747 ms with forced in-process search (five trials each). A four-worker candidate also slowed exploration in a longer trial. We discarded it and kept the 16-worker default. Reusing a previously scanned directory gave misleading tuning results.

## Measurement and reproduction

Windows 11 x64 build 26300, Cargo 1.100.0 and Python 3.13.5. Both release builds started from `e88bae95e02e942b4808987342c4281644d38db8` with the existing provider retry edit in `crates/providers/src/transport.rs`. The candidate adds the runtime and workspace changes above.

| Artifact | SHA-256 |
|---|---|
| Baseline | `5796980669fdf3ef9fa47836620e2ee062af07d5ed9f95a9e8f7ccc97ec85ed6` |
| Candidate | `d10504fdc7f04fd2888b3c94be704ef84a39fa68393c007ab948014354ccb948` |
| Timing runner | `6364c994130556a7a41173670af9b72cd589f60ebaea7773d5b689c3c6616cc8` |

Each pass used 3 warm-ups and 30 measured trials per build, workload and mode. Both passes together verified 1,920 measured trials plus 192 warm-ups. The local scripted provider removes live model variability. These timings cover the desktop automation host, with no rendered UI or live model. Fresh trials alternate build order and time launch through exit. Open-app trials use one persistent host per build, a fresh session and workspace per trial, and reversed build order in the second pass. Fixture creation and cleanup are outside timing. Exploration adds 1,000 files and large search adds 50,000. No slow samples were removed. The p95 uses nearest rank.

Local raw artifacts are under `target/perf/speed-investigation/`. The `verified/` and `confirm/` directories contain JSON checkpoints and Markdown reports for both modes. The executable copies are `base.exe` and `verified.exe`. To reproduce, build each revision with `cargo build --locked --offline --release -p optimal-desktop --features bench -j 3` and preserve each executable separately, or use those copies. Run from the repository root with a fresh output directory.

The extra diagnostics are in `alternating-{cold,service}.json`, `counters-{base,verified}.json`, `history-check.json`, `version-control.json` and `fresh-trials.json`. The measured copy of `run.py` is in `run-measured.py`. After measurement, the initial service profiling snapshot moved ahead of starting the listener so a failed snapshot cannot leak a thread. That changes the runner hash. The snapshot remains outside the timed interval. All eight workloads were smoke-tested again in cold, service and service-profile modes with 1,000 added search files. The smoke checks do not contribute to the scores.

```powershell
$d = 'target/perf/speed-investigation'
$out = "$d/reproduction"
New-Item -ItemType Directory -Path $out -ErrorAction Stop | Out-Null
foreach ($suite in 'core', 'stop') {
    $cases = if ($suite -eq 'stop') { @('--cases', 'cancel') } else { @() }
    python -B scripts/perf/overall.py --mode cold --baseline "$d/base.exe" --candidate "$d/verified.exe" --out "$out/$suite-cold.json" @cases
    foreach ($build in 'base', 'verified') {
        python -B scripts/perf/overall.py --mode service --candidate "$d/$build.exe" --out "$out/$suite-$build.json" @cases
    }
    python -B scripts/perf/overall_report.py "$out/$suite-cold.json" --out "$out/$suite-cold.md"
    python -B scripts/perf/overall_report.py "$out/$suite-verified.json" --service-baseline "$out/$suite-base.json" --out "$out/$suite-warm.md"
}
```

The Rust workspace suite passed 367 tests with 4 ignored. The separate service-feature runtime run passed 70 tests with 1 ignored, overlapping the workspace suite. All 18 Python tests passed. Formatting, boundary checks, Clippy and a normal desktop debug build also passed. Cargo reported existing unused manifest dependencies `ignore` and `parking_lot`.
