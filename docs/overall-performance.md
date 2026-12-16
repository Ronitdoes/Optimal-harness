# Optimal runtime measurements

## What counts

Run the Windows x64 release CLI against the scripted loopback provider on newly created projects. Time starts before process creation and ends when the child exits. The server checks tool requests, replies and edit bindings. The runner also verifies the resulting files outside the timer. Each pair alternates launch order. Three warm-ups precede 30 measured pairs per workload.

Compute the geometric mean of the seven median launch-to-exit times. Divide the frozen baseline mean by the candidate mean. Only a complete cold run with 50,000 generated files counts toward the tenfold goal. The service, compatibility helpers, profiles, repeated trees, smaller projects and competitor scores have separate reports. Cold refers to a new standalone CLI process. Windows may retain OS caches.

The runner records nearest-rank p95, time to the first local provider request, per-round latency, request size and peak process working set. A round includes local transport and request preparation. Service memory is outside the client working set. Recheck any increases above 5% for median latency, 10% for p95 or 20% for memory in isolation. The recheck list identifies candidates for investigation.

## Build and implementation checks

The CLI uses a current-thread runtime for lightweight commands. Help and version return synchronously. The service retains its multithreaded runtime. Standalone workspaces open concurrently with provider setup. A durable run keeps its executable bindings and SQLite recovery boundaries. A live decision still requires a matching durable journal record. Reading the SQLite journal starts its reader pool on demand.

Search queues validated file reads and consumes results in traversal order. Pinned ancestors stay alive until dependent reads finish. Byte budgets and match limits apply in that order. Plain case-sensitive literals use a byte finder and still require valid nonbinary UTF-8 and line-by-line matches. Filename misses skip opening the file, while candidates and explicit paths require validation.

Git runs native status and both diffs concurrently against the same pinned scope and deadline. A test-only v2 index reader covers simple deleted paths. It lacks full status, filtering, ignore and diff support, so production uses native Git.

The local tuning run used Windows x64 thin LTO with either one or four codegen units on the CLI crate. Other crates retained four. In nine paired trials, one versus four gave launch medians of 23.36 and 23.64 ms, parallel reads of 77.68 and 75.92 ms, and history of 147.41 and 149.54 ms. An independent 15-pair Git check gave 163.35 and 171.74 ms. The CLI uses one unit. These tuning measurements are separate from the comparison with the saved baseline.

## Reproduce

Use PowerShell in the repository root. Save the optimized baseline **before** changing sources. The baseline and candidate must have the same feature set. These commands assume a baseline already saved in the indicated folder.

~~~powershell
cargo build --locked --release -p optimal-cli --features service
python -B scripts/perf/overall.py --baseline target/perf/overall/baseline/optimal.exe --out target/perf/overall/cold.json --resume
python -B scripts/perf/overall_report.py target/perf/overall/cold.json --out target/perf/overall/cold.md
python -B scripts/perf/overall.py --cases fix refactor --mode legacy --out target/perf/overall/legacy.json --resume
python -B scripts/perf/overall.py --mode service --out target/perf/overall/service.json
python -B scripts/perf/overall.py --mode profile --runs 3 --warmups 1 --out target/perf/overall/profile.json
python -B scripts/perf/overall.py --cases launch --out target/perf/overall/launch.json --resume
python -B scripts/perf/readers.py --out target/perf/overall/readers.json
python -B scripts/perf/overall.py --cases search search-content search-filename --large 2000 --out target/perf/overall/small.json --resume
python -B scripts/perf/overall.py --cases search-content search-filename --out target/perf/overall/large-pairs.json --resume
~~~

Each executable is copied into a read-only SHA-256 directory. A common Windows file lock prevents a second benchmark suite from starting. A successful trial updates the JSON checkpoint atomically. Resume requires identical hashes, runner, host, settings and sample order. Start a new service report after an interruption. A disposable service instance uses its own temporary database and loopback provider.

The reader experiment rotates four configurations on fresh trees, with two identical live queries per process. The first and second tool rounds are recorded separately. The adaptive mode starts with four pending files and raises the queue to 64 after a read exceeds 3 ms. For experiments set OPTIMAL_SEARCH_WORKERS between 1 and 16 or OPTIMAL_SEARCH_DEPTH between 1 and 64. The benchmark isolates its environment and only the reader experiment passes these settings through.

## Standalone and service use

~~~powershell
optimal workspace-chat --provider example --db session.sqlite --allow-write --approval-stdin . model "Edit the requested files"
optimal serve service.sqlite --instance local
optimal workspace-chat --reuse-service --service-instance local --provider example . model "Inspect this project"
~~~

The first command accepts one JSON line per emitted approval on standard input. Read the exact operation and approval_id from the request on standard error. Reply with the matching integer ID and either allow or deny, for example {"approval_id":7,"decision":"deny"}. A missing newline, unknown field, invalid decision, mismatched ID, EOF or line over 4,096 bytes fails the channel. Never infer a decision from a previous request. The external session approve and deny commands remain available.

Run the last command in another terminal after the service starts. Service mode requires a Windows build with service and workspace support. It creates a new durable session on the named service using the service's own provider configuration and desktop tool policy. It accepts follow-ups and approval input. It cannot combine with --db, --session, --branch or --resume. Interactive service questions need a desktop client. Connection failure never replays a run locally.

OPTIMAL_CACHE_MIB controls the process-wide budget for reusable compiled inputs. The default is 64 MiB, the maximum is 1,024 MiB and zero disables these caches. Separate LRU partitions use estimated charges and cap entries at 128 each. This is a retention budget, not an RSS limit. Tool fields and serialized descriptors use their exact definitions as keys. Ignore rules require a fresh validated read plus matching workspace identity and digest. Regex keys include case policy. Session projections live only within a run and check the prefix, model, provider, tools, reasoning and choice. File contents, decisions, credentials and grants are never cached here.

## Profiling

Set OPTIMAL_PROFILE=1 for an individual CLI run. A line starting with OPTIMAL_PROFILE on standard error contains nanosecond counters, tracked workspace operations, allocation calls and requested allocation bytes, cache hits and request bytes for the direct chat transport. Timers can overlap or include suboperations. The runner measures actual HTTP payload bytes at the peer. Peak working set includes the CLI process only. Keep profiling off during headline comparisons.

For a real-provider report, give the offline summarizer stderr logs from separately authorized, successful profiled sessions. It exports numeric counters only. The logs themselves may contain user or tool data and should remain private.

~~~powershell
python -B scripts/perf/provider_report.py local-stderr.log --out target/perf/overall/real-provider.json
cargo test --locked --workspace --features optimal-cli/service --no-fail-fast
cargo test --locked -p optimal-core --release incremental_history_matches_full_request_and_cost -- --nocapture
python -B -m unittest discover -s scripts/perf
~~~
