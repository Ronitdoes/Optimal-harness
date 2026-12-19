"""Paired Optimal-only comparisons with independent cold and service reports."""
import argparse
import hashlib
import json
import platform
import subprocess
import tempfile
import time
from desktop_api import benchmark
from contextlib import ExitStack, contextmanager
from pathlib import Path
from statistics import median, geometric_mean
from types import SimpleNamespace

from report import p95
from run import PERF, ROOT, configure, dump, environment, freeze, suite_lock, trial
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
            if case == "cancel" and any(not s.get("cancel_ms") or s["cancel_ms"] < 0 for s in measured):
                raise ValueError("Missing or invalid stop duration")
            metrics = results[build] = {k: stats([s[k] for s in measured]) for k in
                ("total_ms", "startup_ms", "warm_ms", "peak_bytes", "request_bytes", "cancel_ms")
                if measured[0].get(k) is not None}
            metrics["tool_round_ms"] = [stats(v) for v in zip(*(s.get("tool_round_ms", []) for s in measured), strict=True)]
            if case == "history" and len(metrics["tool_round_ms"]) >= 3:
                round_meds = [r["median"] for r in metrics["tool_round_ms"]]
                baseline_med = median(round_meds[1:])
                spikes = [
                    {"round": idx, "median_ms": round(val, 3), "baseline_ms": round(baseline_med, 3)}
                    for idx, val in enumerate(round_meds)
                    if baseline_med > 0 and val > baseline_med * 3.0
                ]
                if spikes:
                    metrics["history_spikes"] = spikes
        else:
            by_case[case] = results
    result = {"completed": by_case, "recheck": []}
    if len(config["builds"]) == 2:
        for case, pair in by_case.items():
            elapsed = "cancel_ms" if case == "cancel" else "total_ms"
            for metric, stat, limit in ((elapsed, "median", 1.05), (elapsed, "p95", 1.1),
                                        ("peak_bytes", "median", 1.2)):
                if pair["candidate"][metric][stat] > pair["baseline"][metric][stat]*limit:
                    result["recheck"].append([case, metric, stat])
    if set(by_case) == set(CORE) == set(config["cases"]):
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
def warm_service(exe, tmp, profile=False):
    home = tmp / "server"
    env = environment(home)
    if profile:
        env["OPTIMAL_PROFILE"] = "1"
    db = tmp / "server.sqlite"
    with Peer("optimal", "parallel") as peer:
        configure("optimal", env, home, db, f"http://127.0.0.1:{peer.server_port}/v1", "parallel")
        with benchmark(exe, env, tmp) as api:
            yield SimpleNamespace(api=api, peer=peer)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--baseline", type=Path, default=PERF / "overall/baseline/optimal-desktop.exe")
    p.add_argument("--candidate", type=Path, default=ROOT / "target/release/optimal-desktop.exe")
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--runs", type=int, default=30)
    p.add_argument("--warmups", type=int, default=3)
    p.add_argument("--large", type=int, default=50000)
    p.add_argument("--cases", nargs="+", choices=(*CORE, "cancel", *SEARCH_PAIRS, "launch"), default=CORE)
    p.add_argument("--mode", choices=["cold", "service", "service-paired", "legacy", "profile", "service-profile"], default="cold")
    p.add_argument("--resume", action="store_true")
    args = p.parse_args()
    persistent = args.mode.startswith("service")
    if min(args.runs, args.large) < 1 or args.warmups < 0 or len(set(args.cases)) != len(args.cases):
        p.error("Invalid sample counts or duplicate workloads")
    builds = {}
    if args.mode in ("cold", "legacy", "service-paired"):
        builds["baseline"] = freeze(args.baseline)
    builds["candidate"] = freeze(args.candidate)
    config = dict(mode=args.mode, builds={k:v.parent.name for k,v in builds.items()},
                  cases=list(args.cases), warmups=args.warmups, runs=args.runs, large=args.large,
                  host=platform.node(), os=platform.platform(),
                  runner=hashlib.sha256(b"".join(Path(__file__).with_name(name).read_bytes()
                                               for name in ("overall.py", "run.py", "desktop_api.py",
                                                            "workloads.py", "report.py"))).hexdigest())
    args.out.parent.mkdir(parents=True, exist_ok=True)
    data = {"config": config, "samples": []}
    if args.resume and args.out.exists():
        data = json.loads(args.out.read_text(encoding="utf8"))
        if data["config"] != config or persistent:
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
        with ExitStack() as stack:
            services = {}
            if persistent:
                for build, exe in builds.items():
                    # Each build keeps its own database, provider peer and host
                    # across trials. Alternate the order within each pair.
                    directory = tmp / build
                    directory.mkdir()
                    services[build] = stack.enter_context(
                        warm_service(exe, directory, args.mode == "service-profile"))
            for case, iteration, build in plan[len(rows):]:
                exe = builds[build]
                with tempfile.TemporaryDirectory(dir=tmp) as folder:
                    if case == "launch":
                        start = time.perf_counter()
                        subprocess.run([exe, "--version"], check=True, capture_output=True, timeout=30)
                        sample = dict(total_ms=(time.perf_counter()-start)*1000, peak_bytes=0)
                    else:
                        sample = trial("optimal", case, exe, tmp / build, Path(folder), args.large, 600,
                                       polling=args.mode == "legacy",
                                       profile=args.mode in ("profile", "service-profile"), service=services.get(build))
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
