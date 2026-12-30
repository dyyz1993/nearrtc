"""Score unique Chromium presentations. Exclude idle fills from motion FPS."""

import argparse
import csv
import itertools
import json
from pathlib import Path
from statistics import median

SCENES = (("code", 0, 90, 240), ("texture", 240, 360, 660))


def scenes(d):
    if d["network"] in ("sustained", "extended"):
        seconds = 90 if d["network"] == "extended" else 30
        if d.get("seconds") != seconds:
            raise ValueError(f"{d['network']} runs require {seconds} seconds")
        return (SCENES[0], ("texture", 240, 360, seconds * 60))
    return SCENES


def recovery(samples, limit, threshold=0.90, hold=200):
    """A displayed frame persists until replaced. Right censor at the next scene."""
    start = None
    for t, score in samples:
        if t > limit:
            break
        if start is not None and t - start >= hold:
            return round(start)
        if score < threshold:
            start = None
        elif start is None:
            start = t
    if start is not None and limit - start >= hold:
        return round(start)
    return None


def score(d):
    info = d["desktop"]
    windows = scenes(d)
    if d["errors"] or len(d["stats"]) != 1:
        raise ValueError("browser errors or restart")
    p = d["pixels"]
    q = d["stats"][0]["quality"]
    rows = []
    for (t, i), (j, r, l, delta) in zip(p, q, strict=True):
        if i != j or (rows and (t < rows[-1][0] or i <= rows[-1][1])):
            raise ValueError("misaligned presentation data")
        if i % 2 or not 0 <= i < windows[-1][-1] or str(i) not in d["source"]:
            raise ValueError("invalid source ID")
        rows.append((t, i, r, l, delta))
    if d["network"] == "handoff" and not all(d["injected"][1::2]):
        raise ValueError("empty blackout")
    result = {
        "network": d["network"],
        "kbps": round(d["capacity"] * 1000),
        "seed": d["seed"],
        "mode": info["variant"],
        "video_kbps": info["target"],
        "wire_kbps": round(d["wire"][0] / (d.get("seconds", 11) * 1000)),
        "dropped": sum(d["injected"]),
        "repaired": d["repaired"],
        "idr": len(info["keys"]),
        "idle_frames": len(info["refinements"]),
    }
    shown = changed = sent = 0
    text = []
    gaps = []
    ages = []
    curves = {}
    for name, begin, stop, end in windows:
        if str(stop) not in d["source"]:
            raise ValueError("missing stop frame")
        moving = [row for row in rows if begin < row[1] <= stop]
        changed += sum(row[4] >= 574 for row in moving)
        shown += len(moving)
        ages.extend(t - i * 1000 / 60 for t, i, *_ in moving)
        gaps.extend(b[0] - a[0] for a, b in itertools.pairwise(moving))
        sent += sum(begin < int(i) <= stop for i in d["source"])
        text.extend(row[3] for row in moving)
        limit = (end - stop) * 1000 / 60
        samples = [
            (round(t - stop * 1000 / 60, 2), right)
            for t, i, right, _, _ in rows
            if stop <= i < end and t < end * 1000 / 60
        ]
        curves[name] = samples
        result[name + "_ms"] = recovery(samples, limit)
        result[name + "_end"] = samples[-1][1] if samples else None
        result[name + "_fps"] = round(len(moving) * 60 / (stop - begin), 2)
    result.update(
        sent=sent,
        shown=shown,
        age_ms=round(median(ages)) if ages else None,
        age_p95_ms=round(sorted(ages)[(len(ages) * 95 - 1) // 100]) if ages else None,
        max_gap_ms=round(max(gaps)) if gaps else None,
        changed=changed,
        fps=round(shown / 3.5, 2),
        changed_fps=round(changed / 3.5, 2),
        text=round(median(text), 4) if text else None,
    )
    return result, curves


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--csv", type=Path, default=Path("settle-results.csv"))
    opts = parser.parse_args()
    rows = []
    signatures = set()
    pairs = {}
    for file in sorted(opts.folder.glob("*.json")):
        d = json.loads(file.read_text())
        signatures.add(d["desktop"]["input_signature"])
        name, variant = file.stem.rsplit("-", 1)
        spec = (
            d["seed"],
            d["network"],
            d["capacity"],
            d["seconds"],
            d["fps"],
            d["desktop"]["windows"],
        )
        if (
            pairs.setdefault(name, spec) != spec
            or variant != d["desktop"]["variant"]
            or d["seconds"] != 11
            or d["fps"] != 30
        ):
            raise ValueError(f"unexpected conditions for {file}")
        try:
            row, _ = score(d)
        except ValueError as e:
            raise ValueError(file) from e
        rows.append(row)
        print(
            file.stem,
            *[
                row[k]
                for k in (
                    "fps",
                    "changed_fps",
                    "wire_kbps",
                    "code_ms",
                    "code_end",
                    "texture_ms",
                    "texture_end",
                    "text",
                    "sent",
                )
            ],
        )
    if len(signatures) != 1:
        raise ValueError("missing or mismatched input")
    with opts.csv.open("w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=rows[0], lineterminator="\n")
        w.writeheader()
        w.writerows(rows)


if __name__ == "__main__":
    main()
