"""Alternate two Optimal builds on the same native machine."""
import argparse
import statistics
import tempfile
from pathlib import Path

from report import p95
from run import PERF, dump, trial, freeze, suite_lock
from workloads import CASES, SEARCH_PAIRS, fixture


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--case", choices=(*CASES, *SEARCH_PAIRS), required=True)
    parser.add_argument("--large", type=int, default=50000)
    parser.add_argument("--reuse-tree", action="store_true",
                        help="Use one pre-read project for both builds in a paired search")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--runs", type=int, default=30)
    parser.add_argument("--warmups", type=int, default=3)
    options = parser.parse_args()
    if options.large < 1 or options.runs < 1 or options.warmups < 0:
        parser.error("invalid fixture size or trial count")
    if options.reuse_tree and options.case not in SEARCH_PAIRS:
        parser.error("--reuse-tree requires a read-only paired search")
    out = options.out or PERF / f"paired-{options.case}.json"
    out.parent.mkdir(exist_ok=True, parents=True)
    options.before, options.after = freeze(options.before), freeze(options.after)
    rows = []
    with tempfile.TemporaryDirectory() as tmp:
        root = None
        if options.reuse_tree:
            root = Path(tmp) / "repo"
            fixture(root, options.case, options.large)
            # Neither measured build should pay the one-time first read of each file.
            with tempfile.TemporaryDirectory(dir=tmp) as d:
                trial("optimal", "search-content", options.before, Path(tmp) / "home",
                      Path(d), options.large, 1200, prepared_root=root)
        for n in range(-options.warmups, options.runs):
            for build in (["before", "after"] if n % 2 == 0 else ["after", "before"]):
                with tempfile.TemporaryDirectory(dir=tmp) as d:
                    result = trial("optimal", options.case, getattr(options, build), Path(tmp) / "home",
                                   Path(d), options.large, 1200 if options.case in SEARCH_PAIRS else 600,
                                   prepared_root=root)
                    rows.append(dict(iteration=n, build=build, sha256=getattr(options, build).parent.name, **result))
                    dump(out, rows)
                    if options.case in SEARCH_PAIRS:
                        print(n, build, "first / repeat ms", *result["tool_round_ms"], flush=True)
            if n >= 0 and ((n+1) % 5 == 0 or n+1 == options.runs):
                for build in ["before", "after"]:
                    samples = [r for r in rows if r["iteration"] >= 0 and r["build"] == build]
                    rounds = list(zip(*(r["tool_round_ms"] for r in samples), strict=True))
                    print(n+1, build, "median tool rounds", list(map(statistics.median, rounds)),
                          "p95", list(map(p95, rounds)),
                          "total", statistics.median(r["total_ms"] for r in samples), flush=True)


if __name__ == "__main__":
    with suite_lock():
        main()
