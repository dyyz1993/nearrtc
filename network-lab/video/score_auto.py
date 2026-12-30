"""Check paired pause runs and score genuinely new frames after each cut."""

import argparse
import csv
import json
from collections import defaultdict
from pathlib import Path
from statistics import mean

from score_eco import comparable, read_text
from score_settle import recovery, scenes, score

MODES = ("auto", "eco", "lean", "tail")


def details(d):
    row, curves = score(d)
    scale = d["seconds"] * 1000
    first = []
    delays = []
    on_time = 0
    observations = list(zip(d["pixels"], d["stats"][0]["quality"], strict=True))
    for name, begin, stop, end in scenes(d):
        for (t, i), (_, _, _, change) in observations:
            if begin < i <= stop and change >= 574 and t - i * 1000 / 60 <= 350:
                on_time += 1
        # Do not score the old picture frozen across a blackout. For a cut
        # the source's stop frame itself may arrive late via retransmission.
        new = [
            (t - stop * 1000 / 60, text)
            for (t, i), (_, _, text, _) in observations
            if stop <= i < end and t < end * 1000 / 60
        ]
        row[name + "_first_text"] = new[0][1] if new else None
        row[name + "_first_ms"] = round(new[0][0]) if new else None
        if new:
            delays.append(new[0][0])
            first.append(new[0][1])
    row["first_text"] = round(mean(first), 5) if len(first) == 2 else None
    row["first_ms"] = round(mean(delays)) if len(delays) == 2 else None
    row["timely_fps"] = round(on_time / 3.5, 2)
    for pct in (40, 45, 50):
        row[f"texture_{pct}_ms"] = recovery(curves["texture"], (d["seconds"] - 6) * 1000, pct / 100)
    for t in (1000, 1500, 2000, 3000):
        shown = [s for when, s in curves["texture"] if when <= t]
        row[f"texture_at_{t}"] = shown[-1] if shown else None
    row["forward"] = round(d["wire"][0] / scale, 3)
    row["total"] = round(sum(d["wire"]) / scale, 3)
    row["repeat_bytes"] = (
        d.get("repeat_bits", 0) // 8 if row["mode"] in ("auto", "quick", "budget") else None
    )
    row["repairs"] = (
        sum("tail_repair=" in msg for _, msg in d["events"])
        if row["mode"] in ("auto", "quick", "budget")
        else None
    )
    row["detail_ms"] = next(
        (
            round(1000 * (tick - 180) / 30)
            for tick, phase, *_ in d["desktop"].get("transitions", [])
            if phase == "detail" and tick >= 180
        ),
        None,
    )
    if row["mode"] in ("auto", "quick", "budget") and (
        sum(d["media_bits"]) != d["wire"][0] or not 0 <= d["repeat_bits"] <= sum(d["media_bits"])
    ):
        raise ValueError("unaccounted media traffic")
    return row, curves


def load(folder, ocr=False):
    groups = defaultdict(dict)
    signatures = set()
    for path in sorted(folder.glob("*.json")):
        d = json.loads(path.read_text())
        name, mode = path.stem.rsplit("-", 1)
        if (
            mode != d["desktop"]["variant"]
            or name != f"{d['network']}-{round(1000 * d['capacity'])}-r{d['seed'] - 90}"
        ):
            raise ValueError(path)
        signatures.add(d["desktop"]["input_signature"])
        groups[name][mode] = (d, path)
    if len(signatures) != 1:
        raise ValueError("expected one shared source")
    for name, items in groups.items():
        if set(items) != set(MODES):
            raise ValueError(f"incomplete trial {name}")
        specs = {
            (
                d["network"],
                d["seed"],
                d["capacity"],
                d["seconds"],
                d["fps"],
                d["view"],
                json.dumps(d["desktop"]["windows"]),
            )
            for d, _ in items.values()
        }
        if len(specs) != 1:
            raise ValueError(f"different conditions in {name}")
        pair = {}
        for mode in MODES:
            d, path = items[mode]
            if d["seconds"] != 11 or d["fps"] != 30 or d["overflow"]:
                raise ValueError(path)
            try:
                r, curves = details(d)
            except ValueError as exc:
                raise ValueError(f"{path} {exc}") from exc
            for ref in ("eco", "tail", "lean"):
                r["match_" + ref] = comparable(items["auto"][0]["wire"], items[ref][0]["wire"])
            if ocr:
                r.update(read_text(path, d["desktop"]))
            pair[mode] = (r, curves, d, path)
        yield name, pair


def summarize(rows):
    for net in sorted({r["network"] for r in rows}):
        for mode in MODES:
            rs = [r for r in rows if r["network"] == net and r["mode"] == mode]

            def summary(key, rs=rs):
                values = [r[key] for r in rs if r.get(key) is not None]
                return (round(mean(values), 3), len(values)) if values else None

            print(
                net,
                mode,
                len(rs),
                {
                    k: summary(k)
                    for k in (
                        "forward",
                        "total",
                        "changed_fps",
                        "timely_fps",
                        "age_ms",
                        "age_p95_ms",
                        "text",
                        "first_text",
                        "first_ms",
                        "texture_at_1000",
                        "texture_at_1500",
                        "texture_end",
                        "code_ms",
                        "texture_40_ms",
                        "texture_45_ms",
                        "texture_50_ms",
                        "texture_ms",
                        "code_end",
                        "cer_312",
                        "detail_ms",
                        "repairs",
                        "match_eco",
                        "match_tail",
                        "match_lean",
                    )
                },
            )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("folder", type=Path)
    p.add_argument("--csv", type=Path, default=Path("auto-results.csv"))
    p.add_argument("--ocr", action="store_true")
    opts = p.parse_args()
    rows = [row for _, pair in load(opts.folder, opts.ocr) for row, *_ in pair.values()]
    with opts.csv.open("w", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=rows[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    summarize(rows)
