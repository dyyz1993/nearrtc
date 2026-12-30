"""Pair quick desktop runs with all available controls, including mismatched costs."""

import argparse
import csv
import json
from collections import defaultdict
from pathlib import Path
from statistics import mean

from score_auto import details
from score_eco import comparable, read_text
from score_settle import recovery, scenes

MODES = ("quick", "budget", "auto", "tail", "lean", "eco")


def summarize_trace(d):
    row, curves = details(d)
    end = (d["seconds"] - 6) * 1000
    row["duration"] = d["seconds"]
    row["full_rate"] = row["changed"] == 105
    row["all_timely"] = row["timely_fps"] == 30
    row["source_skips"] = 105 - row["sent"]
    row["missed"] = row["sent"] - row["shown"]
    row["below_threshold"] = row["shown"] - row["changed"]
    row["late"] = row["changed"] - round(row["timely_fps"] * 3.5)
    row["cover_bursts"] = sum("pause_cover=" in msg for _, msg in d["events"])
    row["reverse"] = round(d["wire"][1] / (1000 * d["seconds"]), 3)
    row["first_after_link_ms"] = row["next_after_link_ms"] = None
    if d["network"] == "handoff" and row["first_ms"] is not None:
        # The two identical 120 ms outages end 70 ms after the stops.
        row["first_after_link_ms"] = row["first_ms"] - 70
        # Require a later source ID to separate the first restored motion
        # picture from the first subsequent idle submission.
        next_delays = [
            next(
                (
                    t - stop * 1000 / 60 - 70
                    for t, i in d["pixels"]
                    if stop < i < limit and t < limit * 1000 / 60
                ),
                None,
            )
            for _, _, stop, limit in scenes(d)
        ]
        if all(v is not None for v in next_delays):
            row["next_after_link_ms"] = round(mean(next_delays))
    for t in (5000, 10000, 15000, 20000, 24000, 45000, 60000):
        available = [v for ms, v in curves["texture"] if ms <= t]
        row[f"texture_at_{t}"] = available[-1] if available and t <= end else None
    for pct in (60, 70, 80):
        row[f"texture_{pct}_ms"] = recovery(curves["texture"], end, pct / 100)
    return row, curves


def load(folder, ocr=False):
    sets = defaultdict(dict)
    signatures = set()
    for path in sorted(folder.glob("*.json")):
        d = json.loads(path.read_text())
        name, mode = path.stem.rsplit("-", 1)
        net = d["network"]
        if (
            mode not in MODES
            or mode != d["desktop"]["variant"]
            or name != f"{net}-500-r{d['seed'] - 90}"
            or d["capacity"] != 0.5
            or d["fps"] != 30
            or d["view"] != "paced"
            or net not in ("sustained", "extended", "handoff", "random", "recovery")
            or d["seconds"] != {"sustained": 30, "extended": 90}.get(net, 11)
            or d["overflow"]
            or d["lost"]
        ):
            raise ValueError(f"invalid conditions in {path}")
        signatures.add(d["desktop"]["input_signature"])
        sets[name][mode] = (d, path)
    if len(signatures) != 1:
        raise ValueError("expected one shared source")
    for name, items in sets.items():
        required = {"budget", "tail"} if name.startswith("extended-") else {"quick", "tail"}
        if name.startswith("sustained-"):
            required.add("budget")
        if not required.issubset(items):
            raise ValueError(f"missing trial in {name}")
        windows = {json.dumps(d["desktop"]["windows"]) for d, _ in items.values()}
        if len(windows) != 1:
            raise ValueError(f"mismatched loss schedule in {name}")
        pair = {}
        for mode in MODES:
            if mode not in items:
                continue
            d, path = items[mode]
            try:
                row, curves = summarize_trace(d)
            except ValueError as exc:
                raise ValueError(f"{path} {exc}") from exc
            for ref in ("tail", "auto", "lean"):
                row["match_" + ref] = (
                    comparable(d["wire"], items[ref][0]["wire"]) if ref in items else None
                )
            if ocr:
                row.update(read_text(path, d["desktop"]))
            pair[mode] = (row, curves, d, path)
        yield name, pair


def summarize(rows):
    for net in sorted({r["network"] for r in rows}):
        for mode in MODES:
            subset = [r for r in rows if r["network"] == net and r["mode"] == mode]
            if not subset:
                continue
            print(net, mode, len(subset), end=" ")
            for key in (
                "forward",
                "total",
                "changed_fps",
                "timely_fps",
                "full_rate",
                "age_ms",
                "age_p95_ms",
                "max_gap_ms",
                "text",
                "first_text",
                "first_ms",
                "code_ms",
                "texture_at_1000",
                "texture_at_5000",
                "texture_45_ms",
                "texture_ms",
                "texture_end",
                "match_tail",
                "match_auto",
                "match_lean",
            ):
                values = [r[key] for r in subset if r[key] is not None]
                if values:
                    print(f"{key}={mean(values):.3f}({len(values)})", end=" ")
            print()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("folder", type=Path)
    p.add_argument("--csv", type=Path, default=Path("quick-results.csv"))
    p.add_argument("--ocr", action="store_true")
    opts = p.parse_args()
    rows = [row for _, pair in load(opts.folder, opts.ocr) for row, *_ in pair.values()]
    with opts.csv.open("w", newline="") as out:
        writer = csv.DictWriter(out, fieldnames=rows[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    summarize(rows)
