import json
import math
from statistics import geometric_mean, median


def p95(values):
    return sorted(values)[math.ceil(len(values) * .95) - 1]


def summarize(data):
    cfg = data["config"]
    rows = {}
    for agent in cfg["agents"]:
        rows[agent] = {}
        for case in cfg["cases"]:
            samples = [r for r in data["samples"] if r["agent"] == agent and r["case"] == case]
            measured = [s for s in samples if s["iteration"] >= 0]
            expected = list(range(-cfg["warmups"], cfg["runs"]))
            if any("error" in s for s in samples) or sorted(s["iteration"] for s in samples) != expected:
                continue
            times = [s["cancel_ms"] if case == "cancel" else s["total_ms"] for s in measured]
            row = rows[agent][case] = {"median": median(times), "p95": p95(times)}
            rounds = list(zip(*(s.get("tool_round_ms", []) for s in measured), strict=True))
            row["rounds"] = [median(values) for values in rounds]
            row["rounds_p95"] = [p95(values) for values in rounds]
            for key in ("startup_ms", "warm_ms", "peak_bytes", "request_bytes", "first_response_ms"):
                values = [s[key] for s in measured if s[key] is not None]
                row[key] = median(values) if values else 0
                row[key + "_p95"] = p95(values) if values else None
    return rows


def report(data, out, baseline):
    rows = summarize(data)
    common = set.intersection(*(set(cases) for cases in rows.values())) - {"cancel"}
    scores = {agent: geometric_mean(cases[c]["median"] for c in common)
              for agent, cases in rows.items() if common}
    cfg = data["config"]
    full = (cfg["runs"] >= 30 and cfg["warmups"] >= 3 and cfg.get("large") == 50000
            and data.get("release_binary") and not cfg.get("stream_tail_ms")
            and len(common) == 7 and len(scores) == 4 and "cancel" in rows["optimal"])
    fixture = (f' Generated search tree of {cfg.get("large", 0):,} files.'
               if "search" in cfg["cases"] else "")
    lines = ["# Windows harness timings", "",
             "Full comparison" if full else "Diagnostic run. No competitive target can be certified.",
             "", f'{cfg["warmups"]} warm-ups, {cfg["runs"]} measured trials per task.{fixture}',
             "", "All times in ms. Cancellation is a separate diagnostic.",
             "", "| Task | CLI | Median | p95 | Startup | Warm | First output | Peak MiB | Request KiB |",
             "|---|---|---:|---:|---:|---:|---:|---:|---:|"]
    for case in data["config"]["cases"]:
        for name, cases in rows.items():
            if case not in cases:
                lines.append(f"| {case} | {name} | incomplete |")
                continue
            r = cases[case]
            lines.append(f"| {case} | {name} | {r['median']:.2f} | {r['p95']:.2f} | {r['startup_ms']:.2f} | "
                         f"{r['warm_ms']:.2f} | {r['first_response_ms']:.2f} | "
                         f"{r['peak_bytes']/2**20:.2f} | {r['request_bytes']/1024:.1f} |")
    shared = "Shared tasks include " + ", ".join(sorted(common)) + "." if common else "No complete shared tasks."
    lines += ["", "## Geometric means", "", shared]
    for name in sorted(scores, key=scores.get):
        lines.append(f"- {name} {scores[name]:.2f} ms")
    if len(scores) == 4:
        best = min(s for a, s in scores.items() if a != 'optimal')
        lines += ["", f"Optimal uses {100*scores['optimal']/best:.1f}% of the fastest competitor's time."]
        within = scores["optimal"] <= .80 * best
        for ratio, case in sorted(((rows['optimal'][c]['median']/min(t[c]['median'] for a,t in rows.items()
                            if a != 'optimal'), c) for c in common), reverse=True):
            lines.append(f"- {case} {ratio:.3f}x best reference" + (" (over 10% slower)" if ratio > 1.1 else ""))
            within &= ratio <= 1.1
        if full:
            lines += ["", "**Target met**" if within else "**Target missed**"]
    partial = []
    for case in set(rows.get("optimal", {})) - common - {"cancel"}:
        completed = [(r[case]["median"], name) for name, r in rows.items()
                     if name != "optimal" and case in r]
        if completed:
            best, name = min(completed)
            elapsed = rows["optimal"][case]["median"]
            partial.append((elapsed - best, case, name, elapsed / best))
    if partial:
        lines += ["", "## Incomplete comparisons", "",
                  "Excluded from the ranking. Gaps use the fastest verified reference for each task."]
        for gap, case, name, ratio in sorted(partial, reverse=True):
            lines.append(f"- {case} {ratio:.3f}x {name} ({gap:+.2f} ms)")
    lines += ["", "## Tool round times in ms", "", "Each round shows median / p95.", ""]
    for case in cfg["cases"]:
        for name, cases in rows.items():
            if case in cases and cases[case]["rounds"]:
                times = ", ".join(f"{m:.2f} / {p:.2f}" for m, p in zip(
                    cases[case]["rounds"], cases[case]["rounds_p95"]))
                lines.append(f"- {case} ({name}) {times}")
    lines += ["", "## Builds", ""]
    for agent, meta in data.get("builds", {}).items():
        label = meta["version"]
        lines.append(f'- {agent} {label} ({meta["commit"]}), sha256 `{meta["binary_sha256"]}`')
    for sample in data["samples"]:
        if "error" in sample:
            reason = "timeout" if any(w in sample["error"].lower() for w in ("timed out", "timeout")) else "failed verification"
            lines.append(f'- Incomplete {sample["agent"]} {sample["case"]} ({reason}). See results.json for the failure.')
    alerts = []
    if baseline:
        old = json.loads(baseline.read_text(encoding="utf8"))
        if any(old.get(k) != data.get(k) for k in ("host", "cpu", "cores", "os", "config", "release_binary")):
            raise ValueError("incompatible baseline host or workload")
        prev = summarize(old)["optimal"]
        for case, row in rows["optimal"].items():
            if case not in prev:
                raise ValueError(f"baseline missing {case}")
            for metric, factor in (("median", 1.05), ("p95", 1.1)):
                if row[metric] > prev[case][metric] * factor:
                    alerts.append(f"{case} {metric}")
    lines += ["", "## Regression candidates", "", *[f"- {s}" for s in alerts]]
    (out / "leaderboard.md").write_text("\n".join(lines) + "\n", encoding="utf8")
    (out / "summary.json").write_text(json.dumps(rows, indent=2), encoding="utf8")
    (out / "alerts.json").write_text(json.dumps(alerts), encoding="utf8")
    return alerts
