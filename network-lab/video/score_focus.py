"""Score real presented IDs, motion and static text. Verify paired desktop conditions."""

import argparse
import csv
import json
import os
import subprocess
from pathlib import Path

import av
import cv2
import numpy as np

from focus import HD, scale
from focus_source import LINES
from score_qhd import p95


def recognize(luma):
    # Read only the printed English test lines, preserving punctuation and case.
    crop = luma[672:870, 45:600]
    enlarged = cv2.resize(crop, None, fx=2, fy=2, interpolation=cv2.INTER_CUBIC)
    raw = cv2.imencode(".png", enlarged)[1].tobytes()
    words = subprocess.run(
        ["tesseract", "stdin", "stdout", "--psm", "6", "-l", "eng"],
        input=raw,
        stdout=subprocess.PIPE,
        check=True,
        env={**os.environ, "OMP_THREAD_LIMIT": "1"},
    ).stdout.decode()
    return " ".join(words.split())


def cer(text):
    expected = " ".join(" ".join(LINES).split())
    dist = list(range(len(expected) + 1))
    for i, c in enumerate(text):
        row = [i + 1]
        for j, d in enumerate(expected):
            row.append(min(row[-1] + 1, dist[j + 1] + 1, dist[j] + (c != d)))
        dist = row
    return round(100 * dist[-1] / len(expected), 2)


def patches(luma):
    # Fixed editor crop, excluding decorations. Return independent 8x8 windows.
    a = luma[136:864, 56:600]
    return a.reshape(91, 8, 68, 8).transpose(0, 2, 1, 3).reshape(-1, 64)


class TextScore:
    def __init__(self, reference):
        cells = patches(reference)
        self.edges = np.ptp(cells, axis=1) >= 24
        selected = cells[self.edges].astype(np.float32)
        self.mean = selected.mean(axis=1)
        self.diff = selected - self.mean[:, None]
        self.var = np.mean(self.diff**2, axis=1)

    def compare(self, luma):
        other = patches(luma)[self.edges].astype(np.float32)
        mean = other.mean(axis=1)
        diff = other - mean[:, None]
        var = np.mean(diff**2, axis=1)
        cov = np.mean(diff * self.diff, axis=1)
        c1, c2 = (0.01 * 255) ** 2, (0.03 * 255) ** 2
        return float(
            np.mean(
                (2 * mean * self.mean + c1)
                * (2 * cov + c2)
                / ((mean**2 + self.mean**2 + c1) * (var + self.var + c2))
            )
        )


def measure(path, data, scorer):
    pixels = data["pixels"]
    info = data["desktop"]
    ids = {i for _, i in pixels}
    if data["errors"] or not ids or not all(data["wire"]) or len(ids) != len(pixels):
        raise ValueError(path)
    if sorted(ids) != [i for _, i in pixels] or not ids.issubset(info["rx"]):
        raise ValueError("invalid frame order or missing source")
    if not all(i % 2 == 0 and 0 <= i < 480 for i in ids):
        raise ValueError("invalid desktop clock")
    static = []
    all_rx = []
    changed = 0
    previous = None
    with av.open(str(path.with_suffix(".h264"))) as decoder:
        for index, frame in zip(info["rx"], decoder.decode(video=0), strict=True):
            if (frame.width, frame.height) != HD:
                raise ValueError("wrong resolution")
            plane = frame.planes[0]
            y = np.frombuffer(plane, dtype="uint8").reshape(-1, plane.line_size)[:1080, :1920]
            all_rx.append(scorer.compare(y))
            if index not in ids:
                continue
            static.append(all_rx[-1])
            right = y[120:1016, 864:1888]
            if previous is not None and 30 <= index < 408:
                changed += int(
                    cv2.countNonZero(cv2.compare(cv2.absdiff(right, previous), 4, cv2.CMP_GE))
                    >= right.size * 0.01
                )
            previous = right.copy()
    ages = [t - i * 1000 / 60 for t, i in pixels]
    gaps = np.diff([t for t, _ in pixels])
    bins = [sum(1000 * s <= t - pixels[0][0] < 1000 * (s + 1) for t, _ in pixels) for s in range(7)]
    result = {
        "trial": path.stem,
        "kbps": round(data["capacity"] * 1000),
        "mode": info["mode"],
        "block": info["block"],
        "target_kbps": info["target"],
        "encoded_kbps": round(sum(info["sizes"]) / 1000, 2),
        "forward_kbps": round(data["wire"][0] / 8000, 2),
        "submitted": len(data["source"]),
        "received": len(info["rx"]),
        "callbacks": data["stats"][0]["callbacks"],
        "unverified": data["stats"][0]["callbacks"] - len(ids),
        "displayed": len(ids),
        "fps": round(len(ids) / 8, 3),
        "full_seconds": sum(v >= 30 for v in bins),
        "min_second": min(bins),
        "motion_fps": round(changed / 6.3, 2),
        "max_gap_ms": round(float(max(gaps)), 2),
        "age_p95_ms": p95(ages),
        "encode_p95_ms": p95(info["times"]),
        "rx_text_ssim": round(float(np.mean(all_rx)), 5),
        "text_ssim": round(float(np.mean(static)), 5),
        "text_p05": round(float(np.percentile(static, 5)), 5),
    }
    for slot in ("90", "270", "462"):
        if slot not in info["captures"]:
            result["cer_" + slot] = "missing"
            continue
        if info["captures"][slot] not in ids:
            raise ValueError("capture did not reach display")
        capture = cv2.imread(str(path.with_suffix(f".{slot}.png")), cv2.IMREAD_GRAYSCALE)
        if capture.shape != (1080, 1920):
            raise ValueError("expected full display pixels")
        result["cer_" + slot] = cer(recognize(capture))
    return result


def compare(folder, reference):
    scorer = TextScore(reference)
    rows = []
    if len(list(folder.glob("r*-direct.json"))) != len(list(folder.glob("r*-mosaic.json"))):
        raise ValueError("unpaired result")
    for direct in sorted(folder.glob("r*-direct.json")):
        mosaic = direct.with_name(direct.name.replace("direct", "mosaic"))
        pair = [json.loads(p.read_text()) for p in (direct, mosaic)]
        for k in ("network", "seed", "seconds", "protected", "capacity", "fps", "view"):
            if pair[0][k] != pair[1][k]:
                raise ValueError(f"mismatched {k}")
        if pair[0]["desktop"].get("long_gop", False) != pair[1]["desktop"].get("long_gop", False):
            raise ValueError("GOP mismatch")
        for k in ("input_signature", "target"):
            if pair[0]["desktop"][k] != pair[1]["desktop"][k]:
                raise ValueError(f"mismatched {k}")
        for path, data in zip([direct, mosaic], pair, strict=True):
            row = measure(path, data, scorer)
            print(row["trial"], row["fps"], row["text_ssim"], row["cer_270"], flush=True)
            rows.append(row)
    if not rows:
        raise ValueError("no pairs")
    return rows


if __name__ == "__main__":
    cv2.setNumThreads(1)
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("folder", type=Path)
    p.add_argument("--source", type=Path)
    args = p.parse_args()
    ref = args.folder / "reference.png"
    if args.source:
        frame = np.memmap(args.source, dtype=np.uint8, mode="r", shape=(3240, 3840))
        cv2.imwrite(str(ref), scale(frame, HD)[:1080])
    reference = cv2.imread(str(ref), cv2.IMREAD_GRAYSCALE)
    print("reference CER", cer(recognize(reference)))
    results = compare(args.folder, reference)
    with (args.folder / "focus-results.csv").open("w") as f:
        writer = csv.DictWriter(f, fieldnames=list(results[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(results)
