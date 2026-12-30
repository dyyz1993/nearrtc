"""Score displayed motion and sparse post-decode pixel integrity independently."""

import argparse
import csv
import hashlib
import itertools
import json
from pathlib import Path
from statistics import median

from score_mobility import recovery
from score_qhd import p95


def reference(clip):
    """Sample the same 4 x 32 luma sites as the Chromium viewer, by frame ID."""
    import av

    samples = []
    with av.open(str(clip)) as stream:
        for frame in stream.decode(video=0):
            y = frame.planes[0]
            data = memoryview(y)
            samples.append(
                [
                    data[
                        (2 * (frame.height * row // 10)) * y.line_size
                        + int((col + 0.5) * frame.width / 32)
                    ]
                    for row in range(1, 5)
                    for col in range(32)
                ]
            )
    if len(samples) != 1320:
        raise ValueError("expected 22s at 60 FPS")
    return {"sha256": hashlib.sha256(clip.read_bytes()).hexdigest(), "samples": samples}


def distorted(probe, expected):
    if len(probe) != 128 or len(expected) != 128:
        raise ValueError("missing luma samples")
    return sum(abs(a - b) >= 16 for a, b in zip(probe, expected, strict=True)) >= 4


def measure(data, ref=None):
    pixels = data["pixels"]
    source = {int(i): [v] for i, v in data["source"].items()}
    if not pixels or data["errors"] or not all(data["wire"]):
        raise ValueError("incomplete run")
    if any(i not in source or t < source[i][0] for t, i in pixels):
        raise ValueError("invalid frame timestamp")
    if any(t >= s or i >= j for (t, i), (s, j) in itertools.pairwise(pixels)):
        raise ValueError("pixel order")
    if data["seconds"] != 22 or data["case"] != "steady":
        raise ValueError("incorrect scenario")
    gaps = [b[0] - a[0] for a, b in itertools.pairwise(pixels)]
    stat = data["stats"][0]

    def count(a, b):
        return sum(a * 60 <= i < b * 60 for _, i in pixels)

    # Non-overlapping whole seconds starting at the first visible picture.
    bins = [
        sum(i * 1000 <= t - pixels[0][0] < (i + 1) * 1000 for t, _ in pixels) for i in range(21)
    ]
    result = {
        "network": data.get("network", "clean"),
        "sent": len(source),
        "shown": len(pixels),
        "fps": round(len(pixels) / 22, 2),
        "min_display_second": min(bins),
        "seconds_ge58": sum(n >= 58 for n in bins),
        "min_source_second": min(count(i, i + 1) for i in range(22)),
        "age_p95_ms": p95([t - source[i][0] for t, i in pixels]),
        "gap_p95_ms": p95(gaps),
        "max_gap_ms": round(max(gaps), 1),
        "over_200ms": sum(x > 200 for x in gaps),
        "mbps": round(data["wire"][0] / 22e6, 3),
        "read_p95_ms": p95(stat["frameRead"]),
        "unread_callbacks": stat["callbacks"] - len(pixels),
        "repaired": data.get("repaired"),
        "queue_drops": data.get("overflow", 0),
        "injected": sum(data.get("injected", [])),
    }
    if data.get("live"):
        # Reference the input clock, including scheduling and live encoding.
        result["input_age_p95_ms"] = p95([t - i * 1000 / 60 for t, i in pixels])
        result["encode_and_schedule_p95_ms"] = p95(
            [v[0] - i * 1000 / 60 for i, v in source.items()]
        )
    if result["network"] in ("stairs", "crush"):
        windows = (
            [(5, 9), (10, 14), (18, 22)]
            if result["network"] == "stairs"
            else [(5, 11), (12, 17), (18, 22)]
        )
        for a, b in windows:
            result[f"fps_{a}_{b}"] = round(count(a, b) / (b - a), 2)
    if result["network"] == "loss" and data.get("live"):
        if not all(data["injected"]):
            raise ValueError("missing live impairment")
        result["random_fps"] = round(count(4, 8) / 4, 2)
        for name, end, until in [("cut60", 11210, 15620), ("cut250", 15870, 23000)]:
            result[name + "_fresh_ms"] = recovery(pixels, source, end, until) or "DNF"
    if result["network"] == "loss" and not data.get("live"):
        if not all(data["injected"]) or not ref or ref["sha256"] != data["sha256"]:
            raise ValueError("unverified impairment or reference")
        if [i for _, i in pixels] != [sample[0] for sample in stat["samples"]]:
            raise ValueError("missing pixel probe")
        bad = set()
        for i, w, h, fmt, *values in stat["samples"]:
            if (w, h, fmt) != (2560, 1440, "I420"):
                raise ValueError("incorrect sample format")
            if distorted(values, ref["samples"][i]):
                bad.add(i)
        clean = [p for p in pixels if p[1] not in bad]
        result["suspect_pictures"] = len(bad)
        result["random_fps"] = round(count(4, 8) / 4, 2)
        for name, end, until in [
            ("random", 8000, 11150),
            ("cut60", 11210, 15620),
            ("cut250", 15870, 23000),
        ]:
            result[name + "_clean_ms"] = recovery(clean, source, end, until) or "DNF"
    return result


def compare(directory):
    refs = {}
    rows = []
    pairs = {}
    for path in sorted(directory.glob("*.json")):
        group, kind = path.stem.rsplit("_", 1)
        if group.startswith("dev"):
            continue
        data = json.loads(path.read_text())
        if data["kind"] != kind:
            raise ValueError(path.name)
        log = path.with_suffix(".log")
        if log.exists() and "Traceback" in log.read_text():
            raise ValueError("runtime error")
        ref = None
        if data.get("network") == "loss":
            label = "rapid" if data.get("rapid") else "normal"
            if label not in refs:
                refs[label] = json.loads((directory.parent / f"{label}-luma.json").read_text())
            ref = refs[label]
        pairs.setdefault(group, {})[kind] = data
        rows.append({"trial": group, "kind": kind, **measure(data, ref)})
    for group, pair in pairs.items():
        if "near" not in pair or ("tail" not in pair and not group.startswith("fec")):
            raise ValueError(f"incomplete pair {group}")
        if group.startswith("fec"):
            tail = pairs[group.replace("fec", "steady")]["tail"]
        else:
            tail = pair["tail"]
        near = pair["near"]
        for key, default in (
            ("sha256", None),
            ("network", "clean"),
            ("capacity", 18),
            ("seed", 10),
            ("view", None),
        ):
            if near.get(key, default) != tail.get(key, default):
                raise ValueError(f"mismatched {key} in {group}")
        if list(near["source"]) != list(tail["source"]):
            raise ValueError("different source IDs")
    return rows


def write_csv(path, rows):
    with path.open("w") as f:
        writer = csv.DictWriter(
            f, fieldnames=list(dict.fromkeys(k for row in rows for k in row)), lineterminator="\n"
        )
        writer.writeheader()
        writer.writerows(rows)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("folder", type=Path)
    p.add_argument("--clips", type=Path)
    args = p.parse_args()
    if args.clips:
        for kind, suffix in [("normal", ""), ("rapid", "-rapid")]:
            clip = args.clips / ("q12-60" + suffix + ".h264")
            if clip.exists():
                (args.folder / f"{kind}-luma.json").write_text(json.dumps(reference(clip)))
    else:
        rows = compare(args.folder / "rounds")
        write_csv(args.folder / "motion-results.csv", rows)
        live = []
        for path in sorted((args.folder / "live").glob("*.json")):
            d = json.loads(path.read_text())
            if not d.get("live"):
                raise ValueError("expected live encode")
            live.append({"trial": path.stem, **measure(d)})
        if live:
            write_csv(args.folder / "live-results.csv", live)
        for prefix in ("steady", "fec", "loss", "rapid"):
            for side in ("near", "tail"):
                group = [r for r in rows if r["trial"].startswith(prefix) and r["kind"] == side]
                if group:
                    print(
                        prefix,
                        side,
                        len(group),
                        {
                            k: median(r[k] for r in group)
                            for k in (
                                "fps",
                                "age_p95_ms",
                                "max_gap_ms",
                                "mbps",
                                "random_fps",
                                "cut60_clean_ms",
                                "cut250_clean_ms",
                            )
                            if k in group[0] and all(r[k] != "DNF" for r in group)
                        },
                    )
