"""Check sustained motion separately from the stop-and-refine benchmark."""

import argparse
import csv
import json
from collections import defaultdict
from itertools import pairwise
from pathlib import Path
from statistics import mean, median

from score_eco import comparable
from settle_bench import MOTION_CYCLE, PROFILES


def score(d):
    net = d["network"]
    meta = d["desktop"]
    mode = meta["variant"]
    if (
        mode not in ("quick", "tail", "replay", "latest")
        or net not in ("moving", "moving_loss")
        or d["capacity"] != 0.5
        or d["view"] != "paced"
        or d["seconds"] != 20
        or d["fps"] != 30
        or d["lost"]
        or d["overflow"]
        or d["errors"]
        or len(d["stats"]) != 1
        or meta["motion_cycle"] != list(MOTION_CYCLE)
        or meta["refinements"]
        or not all(d["wire"])
        or meta["windows"] != [list(window) for window in PROFILES[net]]
        or len(d["injected"]) != len(PROFILES[net])
        or not all(d["injected"][1::2])
    ):
        raise ValueError("invalid moving trial")
    p = d["pixels"]
    ids = [i for _, i in p]
    source = set(map(int, d["source"]))
    if (
        not set(ids) <= source <= set(range(0, 1200, 2))
        or sorted(set(ids)) != ids
        or any(a[0] > b[0] for a, b in pairwise(p))
    ):
        raise ValueError("invalid motion timestamps or IDs")
    changed = []
    text = []
    for (t, i), (j, _, left, delta) in zip(p, d["stats"][0]["quality"], strict=True):
        if i != j:
            raise ValueError("misaligned browser measurements")
        text.append(left)
        if i and delta >= 574:
            changed.append((t, i))
    # The first input establishes the reference. Every later tick counts,
    # including loop boundaries, skipped encodes and missed presentations.
    seconds = 599 / 30
    ages = sorted(t - i * 1000 / 60 for t, i in changed)
    timely = sum(age <= 350 for age in ages)
    gaps = [y[0] - x[0] for x, y in pairwise(changed)]
    after = []
    for _, end, prob in PROFILES[net]:
        if prob == 1:
            # A delayed pre-outage picture cannot end the outage.
            after.append(next((round(t - end * 1000) for t, i in changed if i / 60 >= end), None))
    return {
        "network": net,
        "seed": d["seed"],
        "mode": mode,
        "video_kbps": meta["target"],
        "forward": round(d["wire"][0] / 20000, 3),
        "total": round(sum(d["wire"]) / 20000, 3),
        "sent": len(source - {0}),
        "shown": len(set(ids) - {0}),
        "changed": len(changed),
        "fps": round(len(set(ids) - {0}) / seconds, 2),
        "changed_fps": round(len(changed) / seconds, 2),
        "timely_fps": round(timely / seconds, 2),
        "text": round(median(text), 4) if text else None,
        "changed_age_p95_ms": round(ages[(len(ages) * 95 - 1) // 100]) if ages else None,
        "max_gap_ms": round(max(gaps)) if gaps else None,
        "idr": len(meta["keys"]),
        "first_cut_ms": after[0] if after else None,
        "second_cut_ms": after[1] if after else None,
        "post_cut_ms": round(mean(after)) if after and None not in after else None,
    }


def load(folder):
    groups = defaultdict(dict)
    signatures = set()
    for p in sorted(folder.glob("*.json")):
        d = json.loads(p.read_text())
        row = score(d)
        mode = row["mode"]
        name = f"{row['network']}-500-r{row['seed'] - 90}"
        if p.stem != f"{name}-{mode}":
            raise ValueError(p)
        signatures.add(d["desktop"]["input_signature"])
        groups[name][mode] = (d["wire"], row)
    if len(signatures) != 1:
        raise ValueError("expected one shared desktop capture")
    rows = []
    for name, pair in groups.items():
        if pair.keys() != {"quick", "tail"}:
            raise ValueError(f"incomplete pair {name}")
        matched = comparable(pair["quick"][0], pair["tail"][0])
        for _, row in pair.values():
            rows.append({**row, "matched": matched})
    return rows


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--csv", type=Path, default=Path("moving-results.csv"))
    opts = parser.parse_args()
    rows = load(opts.folder)
    with opts.csv.open("w", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=rows[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
