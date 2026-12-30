"""Compare matched 1440p viewer logs including stalls and failures to recover."""

import argparse
import csv
import itertools
import json
import math
import sys
from collections import defaultdict
from pathlib import Path

from score_mobility import recovery


def p95(samples):
    return round(sorted(samples)[math.ceil(len(samples) * 0.95) - 1], 1)


def measure(d):
    source = {int(k): [v] for k, v in d["source"].items()}
    pixels = d["pixels"]
    fps = d["fps"]
    seconds = d["seconds"]
    if d["errors"] or not pixels or list(source) != list(range(0, 60 * seconds, 60 // fps)):
        raise ValueError("invalid run")
    if any(t >= u or i >= j for (t, i), (u, j) in itertools.pairwise(pixels)):
        raise ValueError("reordered presentation")
    if any(i not in source or t < source[i][0] for t, i in pixels):
        raise ValueError("invalid picture or clock")
    if not all(d["wire"]):
        raise ValueError("missing return path")
    events = {k: t for t, k in d["events"]}
    case = d["case"]
    restored = ""
    if case != "steady":
        if abs(events["offline"] - 4.1) > 0.15 or abs(events["online"] - 4.9) > 0.15:
            raise ValueError("outage mistimed")
        if not any(t < 4100 for t, _ in pixels):
            raise ValueError("no prior video")
        if case == "dual":
            old, new = d["moves"]
            if any(a[0] == b[0] for a, b in zip(old, new, strict=True)):
                raise ValueError("unchanged peer IP")
        for role in ("host", "viewer"):
            if case in (role, "both") and f"{role}_stopped" not in events:
                raise ValueError("missing restart")
        if d["kind"] == "near" and any(
            events.get(f"{role} media_started", 0) < 4.9 for role in ("tx", "rx")
        ):
            raise ValueError("missing replacement pair")
        restored = recovery(pixels, source, 4900, math.inf)
        if restored is None:
            restored = "DNF"
    ages = [t - source[i][0] for t, i in pixels]
    intervals = [b[0] - a[0] for a, b in itertools.pairwise(pixels)]
    return {
        "fresh_ms": restored,
        "shown": len(pixels),
        "fps": round(len(pixels) / seconds, 2),
        "age_p95_ms": p95(ages),
        "interval_p95_ms": p95(intervals),
        "gaps_over_200ms": sum(t > 200 for t in intervals),
        "longest_gap_ms": round(max(intervals), 1),
        "source_late_p95_ms": p95([t[0] - i * 1000 / 60 for i, t in source.items()]),
        "forward_mbps": round(d["wire"][0] / seconds / 1e6, 3),
    }


def compare(files):
    groups = defaultdict(dict)
    for path in sorted(files):
        data = json.loads(path.read_text())
        if path.with_suffix(".log").exists():
            log = path.with_suffix(".log").read_text()
            if "Traceback" in log or "Fatal error" in log:
                raise ValueError(f"invalid proxy log {path}")
        run, kind = path.stem.rsplit("_", 1)
        if kind != data["kind"] or kind in groups[run]:
            raise ValueError("unexpected endpoint")
        groups[run][kind] = data
    for run, pair in groups.items():
        if set(pair) != {"near", "tail"}:
            raise ValueError(f"missing peer for {run}")
        common = ("case", "mbps", "fps", "seconds", "sha256")
        for field in common:
            if pair["near"][field] != pair["tail"][field]:
                raise ValueError(f"mismatched {field} in {run}")
        for kind, data in pair.items():
            yield {
                "run": run,
                "kind": kind,
                "case": data["case"],
                "budget_mbps": data["mbps"],
                "source_fps": data["fps"],
                **measure(data),
            }


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("files", nargs="+", type=Path)
    writer = None
    for row in compare(p.parse_args().files):
        if writer is None:
            writer = csv.DictWriter(sys.stdout, fieldnames=list(row), lineterminator="\n")
            writer.writeheader()
        writer.writerow(row)


if __name__ == "__main__":
    main()
