"""Paired Optimal-only comparisons with independent cold and service reports."""
import argparse
import hashlib
import json
import platform
import subprocess
import tempfile
import time
import uuid
from contextlib import contextmanager, nullcontext
from pathlib import Path
from statistics import median, geometric_mean
from types import SimpleNamespace

from report import p95
from run import PERF, ROOT, TrialJob, configure, dump, environment, freeze, suite_lock, trial
from workloads import CASES, Peer, SEARCH_PAIRS

CORE = tuple(case for case in CASES if case != "cancel")


def stats(values):
    return {"median": median(values), "p95": p95(values)}


def summarize(config, rows):
    by_case = {}
    for case in config["cases"]:
        results = {}
        for build in config["builds"]:
            batch = [r for r in rows if r["case"] == case and r["build"] == build]
            if sorted(r["iteration"] for r in batch) != list(range(-config["warmups"], config["runs"])):
                break
            measured = [r for r in batch if r["iteration"] >= 0]
            metrics = results[build] = {k: stats([s[k] for s in measured]) for k in
                ("total_ms", "startup_ms", "warm_ms", "peak_bytes", "request_bytes") if k in measured[0]}
            metrics["tool_round_ms"] = [stats(v) for v in zip(*(s.get("tool_round_ms", []) for s in measured), strict=True)]
        else:
            by_case[case] = results
    result = {"completed": by_case, "recheck": []}
    if len(config["builds"]) == 2:
        for case, pair in by_case.items():
            for metric, stat, limit in (("total_ms", "median", 1.05), ("total_ms", "p95", 1.1),
                                        ("peak_bytes", "median", 1.2)):
                if pair["candidate"][metric][stat] > pair["baseline"][metric][stat]*limit:
                    result["recheck"].append([case, metric, stat])
    if set(by_case) == set(CORE):
        means = result["geomean_ms"] = {b: geometric_mean(by_case[c][b]["total_ms"]["median"] for c in CORE)
                                         for b in config["builds"]}
        if "baseline" in means:
            result["speedup"] = means["baseline"]/means["candidate"]
    if (config.get("mode") == "cold" and config.get("large") == 50000
            and config["warmups"] == 3 and config["runs"] == 30 and "speedup" in result):
        result["tenfold_target_ms"] = result["geomean_ms"]["baseline"] / 10
        result["tenfold_met"] = result["speedup"] >= 10
    return result


@contextmanager
def warm_service(exe, tmp):
    home = tmp / "server"
    env = environment(home)
    db = tmp / "server.sqlite"
    name = "bench-" + uuid.uuid4().hex[:12]
    with Peer("optimal", "parallel") as peer:
        configure("optimal", env, home, db, f"http://127.0.0.1:{peer.server_port}/v1", "parallel")
        job = TrialJob()
        with subprocess.Popen([exe, "serve", db, "--instance", name], cwd=tmp, env=env,
                              stdin=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW) as proc:
            try:
                job.attach(proc)
                # Service initialization and warm-ups are outside the client timer.
                time.sleep(1)
                if proc.poll() is not None:
                    raise RuntimeError("Service startup failed")
                yield SimpleNamespace(name=name, peer=peer)
            finally:
                try:
                    if proc.poll() is None:
                        subprocess.run([exe, "service-stop", "--instance", name], cwd=tmp, env=env, timeout=10, check=True)
                        proc.wait(timeout=10)
                finally:
                    job.close()
                    if proc.poll() is None:
                        proc.kill()


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--baseline", type=Path, default=PERF / "overall/baseline/optimal.exe")
    p.add_argument("--candidate", type=Path, default=ROOT / "target/release/optimal.exe")
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--runs", type=int, default=30)
    p.add_argument("--warmups", type=int, default=3)
    p.add_argument("--large", type=int, default=50000)
    p.add_argument("--cases", nargs="+", choices=(*CORE, *SEARCH_PAIRS, "launch"), default=CORE)
    p.add_argument("--mode", choices=["cold", "service", "legacy", "profile"], default="cold")
    p.add_argument("--resume", action="store_true")
    args = p.parse_args()
    if min(args.runs, args.large) < 1 or args.warmups < 0 or len(set(args.cases)) != len(args.cases):
        p.error("Invalid sample counts or duplicate workloads")
    builds = {}
    if args.mode in ("cold", "legacy"):
        builds["baseline"] = freeze(args.baseline)
    builds["candidate"] = freeze(args.candidate)
    config = dict(mode=args.mode, builds={k:v.parent.name for k,v in builds.items()},
                  cases=list(args.cases), warmups=args.warmups, runs=args.runs, large=args.large,
                  host=platform.node(), os=platform.platform(),
                  runner=hashlib.sha256(b"".join(Path(__file__).with_name(name).read_bytes()
                                               for name in ("overall.py", "run.py", "workloads.py", "report.py"))).hexdigest())
    args.out.parent.mkdir(parents=True, exist_ok=True)
    data = {"config": config, "samples": []}
    if args.resume and args.out.exists():
        data = json.loads(args.out.read_text(encoding="utf8"))
        if data["config"] != config or args.mode == "service":
            p.error("Resume needs identical binaries, runner, host and settings and a standalone suite")
    elif args.out.exists():
        p.error("Output exists, choose --resume or another file")
    rows = data["samples"]
    plan = [(case, n, build) for case in args.cases for n in range(-args.warmups, args.runs)
            for build in list(builds)[::1 if n % 2 == 0 else -1]]
    if [(r["case"], r["iteration"], r["build"]) for r in rows] != plan[:len(rows)]:
        p.error("Incomplete or out-of-order checkpoint")
    with tempfile.TemporaryDirectory(prefix="optimal-overall-") as d:
        tmp = Path(d).resolve()
        context = warm_service(builds["candidate"], tmp) if args.mode == "service" else nullcontext()
        with context as service:
            for case, iteration, build in plan[len(rows):]:
                exe = builds[build]
                with tempfile.TemporaryDirectory(dir=tmp) as folder:
                    if case == "launch":
                        start = time.perf_counter()
                        subprocess.run([exe, "--version"], check=True, capture_output=True, timeout=30)
                        sample = dict(total_ms=(time.perf_counter()-start)*1000, peak_bytes=0)
                    else:
                        sample = trial("optimal", case, exe, tmp / build, Path(folder), args.large, 600,
                                       approval_stdin=build == "candidate" and args.mode != "legacy",
                                       profile=args.mode == "profile", service=service)
                rows.append(dict(case=case, iteration=iteration, build=build, **sample))
                data["summary"] = summarize(config, rows)
                dump(args.out, data)
                print(case, iteration, build, sample["total_ms"], flush=True)
    for exe in builds.values():
        if hashlib.sha256(exe.read_bytes()).hexdigest() != exe.parent.name:
            raise ValueError("Benchmark artifact changed, discard this report")
    print(json.dumps(data["summary"], indent=2))


if __name__ == "__main__":
    with suite_lock():
        main()
