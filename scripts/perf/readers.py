"""Rotate reader pools on fresh trees. Each process repeats the same live search."""
import argparse
import tempfile
from pathlib import Path
from run import freeze, suite_lock, trial, ROOT, dump
from overall import stats

SETTINGS = {"adaptive": {}, "four": {"OPTIMAL_SEARCH_WORKERS": "4", "OPTIMAL_SEARCH_DEPTH": "16"},
            "eight": {"OPTIMAL_SEARCH_WORKERS": "8", "OPTIMAL_SEARCH_DEPTH": "32"},
            "sixteen": {"OPTIMAL_SEARCH_WORKERS": "16", "OPTIMAL_SEARCH_DEPTH": "64"}}


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/optimal-desktop.exe")
    p.add_argument("--runs", type=int, default=3)
    p.add_argument("--large", type=int, default=2000)
    p.add_argument("--out", type=Path, required=True)
    args = p.parse_args()
    exe = freeze(args.binary)
    if args.runs < 1 or args.large < 1 or args.out.exists():
        p.error("Use positive counts and a new output path")
    args.out.parent.mkdir(parents=True, exist_ok=True)
    rows = []
    with tempfile.TemporaryDirectory() as folder:
        tmp = Path(folder)
        for i in range(-1, args.runs):
            names = list(SETTINGS)
            offset = i % len(names)
            for name in names[offset:] + names[:offset]:
                with tempfile.TemporaryDirectory(dir=tmp) as run:
                    sample = trial("optimal", "search-content", exe, tmp / "home", Path(run),
                                   args.large, 600, tuning=SETTINGS[name])
                rows.append(dict(setting=name, iteration=i, **sample))
                dump(args.out, dict(sha256=exe.parent.name, files=args.large, settings=SETTINGS, samples=rows))
                print(i, name, sample["tool_round_ms"], flush=True)
    for name in SETTINGS:
        pairs = [s["tool_round_ms"] for s in rows if s["iteration"] >= 0 and s["setting"] == name]
        print(name, [stats(samples) for samples in zip(*pairs, strict=True)])


if __name__ == "__main__":
    with suite_lock():
        main()
