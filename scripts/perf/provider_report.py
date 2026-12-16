"""Aggregate explicitly captured real-provider stderr logs without copying their contents."""
import argparse
import json
from pathlib import Path

from overall import stats
from run import dump


def summarize(files):
    rows = []
    for path in files:
        with path.open(encoding="utf8", errors="replace") as log:
            for line in log:
                if line.startswith("OPTIMAL_PROFILE "):
                    values = json.loads(line.removeprefix("OPTIMAL_PROFILE "))
                    if values.get("MODEL_NS", 0) > 0:
                        rows.append(values)
    if not rows:
        raise ValueError("No model profiles found")
    return {"mode": "real-provider", "profiles": len(rows),
            "metrics": {k: stats([r[k] for r in rows]) for k in (
                "MODEL_NS", "PROVIDER_NS", "CREDENTIAL_NS", "CONTEXT_NS", "TOOL_NS", "REQUEST_BYTES",
                "SQLITE_NS", "APPROVAL_NS", "ALLOCATIONS", "ALLOCATED_BYTES", "CACHE_HITS")
                if all(type(r.get(k)) is int and r[k] >= 0 for r in rows)}}


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("logs", type=Path, nargs="+")
    p.add_argument("--out", required=True, type=Path)
    args = p.parse_args()
    args.out.parent.mkdir(parents=True, exist_ok=True)
    dump(args.out, summarize(args.logs))
