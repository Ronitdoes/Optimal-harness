"""Render a verified checkpoint. Never score a partial or mixed run."""
import argparse
import json
import time
from pathlib import Path

from overall import CORE, summarize

LABELS = dict(parallel="Parallel reads", fix="Bug fix", refactor="Ten-file refactor",
              git="Git inspection", history="History", explore="Exploration",
              search="Large search", launch="Version command", cancel="Cancellation")
LABELS.update({"search-content": "Repeated content search", "search-filename": "Repeated filename search"})


def checked_summary(data):
    cfg = data["config"]
    builds = list(cfg["builds"])
    if cfg["mode"] in ("cold", "legacy", "service-paired") and builds != ["baseline", "candidate"]:
        raise ValueError("Expected a paired comparison")
    order = [(c, n, b) for c in cfg["cases"] for n in range(-cfg["warmups"], cfg["runs"])
             for b in builds[::1 if n % 2 == 0 else -1]]
    rows = data["samples"]
    if [(r["case"], r["iteration"], r["build"]) for r in rows] != order[:len(rows)]:
        raise ValueError("Missing, repeated or reordered samples")
    for r in rows:
        if "error" in r or r["total_ms"] <= 0:
            raise ValueError("Unverified timing")
        if r.get("approvals", 0) != {"fix": 1, "refactor": 10}.get(r["case"], 0):
            raise ValueError("A sample lacks the expected approvals")
    summary = summarize(cfg, rows)
    if summary != data.get("summary", summary):
        raise ValueError("Checkpoint summary differs from the samples")
    return summary, len(order)


def compare_services(before, after):
    """Combine two independent, complete service checkpoints for reporting only."""
    for data in (before, after):
        cfg = data["config"]
        if cfg["mode"] != "service" or list(cfg["builds"]) != ["candidate"]:
            raise ValueError("Expected single-build service runs")
        _, count = checked_summary(data)
        if len(data["samples"]) != count:
            raise ValueError("Incomplete service run")
    a, b = before["config"], after["config"]
    if dict(a, builds=None) != dict(b, builds=None):
        raise ValueError("Service settings differ")
    cfg = dict(b, builds=dict(baseline=a["builds"]["candidate"], **b["builds"]))
    rows = []
    for old, new in zip(before["samples"], after["samples"], strict=True):
        pair = [dict(old, build="baseline"), new]
        rows.extend(pair[::-1] if old["iteration"] % 2 else pair)
    return dict(config=cfg, samples=rows)


def render(data):
    cfg = data["config"]
    summary, count = checked_summary(data)
    complete = summary["completed"]
    measured = len(data["samples"])
    fixture = (f' The search fixture adds {cfg["large"]:,} files.'
               if any(c.startswith("search") for c in cfg["cases"]) else '')
    lines = [f'# Optimal {cfg["mode"]} performance', '',
             f'{measured} of {count} trials verified, including warm-ups. '
             f'Each workload has {cfg["warmups"]} warm-ups and {cfg["runs"]} measured runs per build.{fixture}', '']
    if cfg["mode"].startswith("service"):
        lines += ["Each build uses a separate persistent host. Peak memory covers its lifetime.", ""]
    if cfg["mode"] == "service-paired":
        lines += ["The two hosts alternate which build runs first in each pair.", ""]
    if "cancel" in cfg["cases"]:
        end = "replay after inactivity" if cfg["mode"].startswith("service") else "host exit"
        lines += [f"Cancellation uses stop to {end} in the comparison. Process details show total time.", ""]
        if "cancel" in complete and len(cfg["builds"]) == 1:
            duration = complete["cancel"]["candidate"]["cancel_ms"]
            lines += [f'Stop latency was {duration["median"]:.2f} ms at the median '
                      f'and {duration["p95"]:.2f} ms at p95.', '']
    if measured != count:
        lines += ['**In progress.** Only completed workloads are shown. The overall score is pending.', '']
        for case in cfg["cases"]:
            if case in complete:
                continue
            for build in cfg["builds"]:
                runs = [r for r in data["samples"] if r["case"] == case and r["build"] == build]
                if runs:
                    finished = sum(r["iteration"] >= 0 for r in runs)
                    lines.append(f'- {LABELS[case]} ({build}) — {len(runs) - finished}/{cfg["warmups"]} warm-ups, '
                                 f'{finished}/{cfg["runs"]} measured runs. Last launch took {runs[-1]["total_ms"]/1000:.2f} s.')
        lines.append('')
    elif "tenfold_met" in summary:
        means = summary["geomean_ms"]
        lines += [f'**{summary["speedup"]:.3f}× overall** across {len(CORE)} equally weighted workloads. '
                  f'The geometric mean of median launch-to-exit times went from {means["baseline"]:,.2f} ms '
                  f'to {means["candidate"]:,.2f} ms. The tenfold target was {summary["tenfold_target_ms"]:,.2f} ms. '
                  f'The result {"met" if summary["tenfold_met"] else "missed"} the target.', '']
    elif "speedup" in summary and cfg["mode"] in ("service", "service-paired"):
        lines += [f'**{summary["speedup"]:.3f}× overall** across seven service workloads.', '']
    else:
        lines += ['Diagnostic run. Excluded from the seven-workload headline.', '']
    if list(cfg["builds"]) == ["baseline", "candidate"]:
        lines += ['| Workload | Before median (ms) | After median (ms) | Speedup | Before p95 (ms) | After p95 (ms) |',
                  '|---|---:|---:|---:|---:|---:|']
        for case, builds in complete.items():
            metric = "cancel_ms" if case == "cancel" else "total_ms"
            a, b = (builds[k][metric] for k in ("baseline", "candidate"))
            lines.append(f'| {LABELS[case]} | {a["median"]:,.2f} | {b["median"]:,.2f} | '
                         f'{a["median"]/b["median"]:.2f}× | {a["p95"]:,.2f} | {b["p95"]:,.2f} |')
        lines.append('')
    lines += ['## Process and transport details', '',
              'Each cell shows median / nearest-rank p95. Startup ends at the first provider request. '
              'Peak working set covers the desktop host. Round times include transport and request preparation.', '',
              '| Workload | Build | Total (ms) | Startup (ms) | Peak (MiB) | Request bytes |',
              '|---|---|---:|---:|---:|---:|']
    def pair(v, scale=1, places=2):
        if v is None:
            return '—'
        return ' / '.join(f'{v[stat]/scale:,.{places}f}' for stat in ('median', 'p95'))
    for case, builds in complete.items():
        for build, row in builds.items():
            peak = None if case == "launch" else row.get("peak_bytes")
            lines.append(f'| {LABELS[case]} | {build} | {pair(row["total_ms"])} | '
                         f'{pair(row.get("startup_ms"))} | {pair(peak, 1048576)} | '
                         f'{pair(row.get("request_bytes"), 1, 0)} |')
    lines.extend(['', '## Tool rounds in milliseconds', ''])
    for case, builds in complete.items():
        for build, row in builds.items():
            if row["tool_round_ms"]:
                timings = ", ".join(pair(v) for v in row["tool_round_ms"])
                lines.append(f'- {LABELS[case]} ({build}) — {timings}')
    if 'search' in complete:
        lines += ['', 'The three large-search rounds cover a rare, common and absent marker in that order.']
    if summary["recheck"]:
        lines += ['', '## Independent rechecks required', '']
        lines.extend(f'- {LABELS[c]} — {m} {s}' for c, m, s in summary['recheck'])
    elif len(cfg["builds"]) == 2 and complete:
        lines += ['', 'No completed workload crossed the 5% median time, 10% p95 time or 20% median memory thresholds.']
    lines += ['', '## Build identifiers', '']
    lines.extend(f'- {name} SHA-256 `{digest}`' for name, digest in cfg["builds"].items())
    lines.extend([f'- Runner SHA-256 `{cfg["runner"]}`', ''])
    return '\n'.join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("checkpoint", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--service-baseline", type=Path, help="Completed service checkpoint for the original build")
    parser.add_argument("--watch", action="store_true", help="Update the report as new trials finish")
    args = parser.parse_args()
    if args.service_baseline and args.watch:
        parser.error("Service comparison requires two completed runs")
    if args.out.resolve() in [p.resolve() for p in (args.checkpoint, args.service_baseline) if p]:
        parser.error("Choose an output distinct from the input")
    args.out.parent.mkdir(parents=True, exist_ok=True)
    previous = None
    while True:
        stamp = args.checkpoint.stat().st_mtime_ns
        if stamp != previous:
            data = json.loads(args.checkpoint.read_text(encoding="utf8"))
            if args.service_baseline:
                data = compare_services(json.loads(args.service_baseline.read_text(encoding="utf8")), data)
            output = render(data)
            args.out.write_text(output, encoding="utf8")
            previous = stamp
            updated = time.monotonic()
            if not args.watch or len(data["summary"]["completed"]) == len(data["config"]["cases"]):
                break
        if time.monotonic() - updated > 1200:
            raise SystemExit("No checkpoint change for 20 minutes")
        time.sleep(15)
