"""Compare text and scene detail in actual browser captures of the same source."""

import argparse
import base64
import csv
import hashlib
import json
from pathlib import Path

import cv2
import numpy as np

from focus import HD, scale
from score_focus import TextScore, cer, recognize


def texture_ssim(ref, image):
    """8x8 local luma SSIM on the whole motion viewport."""

    def moments(a):
        return cv2.resize(a, (128, 112), interpolation=cv2.INTER_AREA)

    x, y = [a[120:1016, 864:1888].astype(np.float32) for a in (ref, image)]
    a, b = moments(x), moments(y)
    xy = moments(x * y) - a * b
    spread = moments(x * x) + moments(y * y) - a * a - b * b
    return float(
        np.mean(
            (2 * a * b + 6.5025)
            * (2 * xy + 58.5225)
            / ((a * a + b * b + 6.5025) * (spread + 58.5225))
        )
    )


def score(folder, system, frames, signature, rate, n):
    name = f"r{n}-{rate}-" + ("direct" if system == "tail" else "mosaic")
    path = folder / (name + ".json")
    is_near = system in ("near", "long")
    log = json.loads(path.read_text())
    info = log["desktop"]
    if (
        log["errors"]
        or log["seconds"] != 8
        or log["capacity"] != rate / 1000
        or info["target"] != rate * 3 // 4
        or info["input_signature"] != signature
        or log["kind"] != ("near" if is_near else "tail")
        or (is_near and info.get("long_gop", False) != (system == "long"))
        or log["fps"] != 30
        or log["protected"]
        or log["network"] != "clean"
        or (not is_near and info["encoder"] != "TailRemote sw_x264")
    ):
        raise ValueError(path)
    ids = [i for _, i in log["pixels"]]
    if not ids or sorted(set(ids)) != ids or any(str(i) not in log["source"] for i in ids):
        raise ValueError("bad display sequence")
    stream = path.with_suffix(".h264" if is_near else ".tx.h264")
    if not is_near and hashlib.sha256(stream.read_bytes()).hexdigest() != log["sha256"]:
        raise ValueError("encoded bytes mismatch")
    rows = []
    for slot in ("90", "270", "462"):
        index = info["captures"][slot]
        if index not in ids or index % 2 or not int(slot) <= index < int(slot) + 30:
            raise ValueError("invalid capture")
        png = path.with_suffix(f".{slot}.png")
        image = cv2.imread(str(png), cv2.IMREAD_GRAYSCALE)
        if image.shape != (1080, 1920):
            raise ValueError("wrong dimensions")
        ref = scale(frames[index // 2], HD)[:1080]
        # Browser PNG uses full swing grayscale. Convert studio range reference.
        ref = np.clip((ref.astype(np.float32) - 16) * 255 / 219, 0, 255).round().astype(np.uint8)
        row = {
            "system": system,
            "kbps": rate,
            "run": n,
            "slot": slot,
            "id": index,
            "video_target": info["target"],
            "video_actual_kbps": round(sum(info["sizes"]) / 1000, 2),
            "forward_kbps": round(log["wire"][0] / 8000, 2),
            "fps": round(len(ids) / 8, 3),
            "text_ssim": round(TextScore(ref).compare(image), 4),
            "detail_ssim": round(texture_ssim(ref, image), 4),
            "cer": cer(recognize(image)),
        }
        rows.append({**row, "png": base64.b64encode(png.read_bytes()).decode()})
    return rows


def build(args):
    cv2.setNumThreads(1)
    frames = np.memmap(args.focus / "desk.i420", mode="r", dtype=np.uint8, shape=(240, 3240, 3840))
    signature = hashlib.sha256(frames[::30].tobytes()).hexdigest()
    rows = []
    for n in (1, 2):
        for rate in (1000, 500):
            for key in ("tail", "filtered", "near", "long"):
                root = args.focus / "trials" if key == "near" else args.tail / "tests"
                if key == "long":
                    root = args.focus / "long"
                rows.extend(score(root, key, frames, signature, rate, n))
    with (args.tail / "readability.csv").open("w") as file:
        writer = csv.DictWriter(
            file,
            fieldnames=[k for k in rows[0] if k != "png"],
            extrasaction="ignore",
            lineterminator="\n",
        )
        writer.writeheader()
        writer.writerows(rows)
    html = Path(__file__).with_suffix(".html").read_text()
    (args.tail / "blind.html").write_text(
        html.replace("__ROWS__", json.dumps(rows, allow_nan=False))
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("focus", type=Path)
    p.add_argument("tail", type=Path)
    build(p.parse_args())
