"""Offline Chinese report using wire traces, Chromium captures and received video."""

import argparse
import base64
import json
import subprocess
from pathlib import Path

from score_auto import load


def example(d, path, letters):
    meta = d["desktop"]
    times = {i: t for t, i in d["pixels"] if t <= 1000 * d["seconds"]}
    right = {i: q for i, q, *_ in d["stats"][0]["quality"]}
    if letters or d["kind"] == "tail" or "last" in meta["captures"]:
        slot = "312" if letters else "last" if "last" in meta["captures"] else "600"
        index = meta["captures"][slot]
        png = path.with_suffix(f".{slot}.png").read_bytes()
        origin = "浏览器截图"
    else:
        # Only the received, ordered stream can stand in for a presented
        # NearRTC frame. Do not use TailRemote's sender dump for this.
        index = max(times)
        pos = meta["rx"].index(index)
        png = subprocess.check_output(
            [
                "ffmpeg",
                "-nostdin",
                "-v",
                "error",
                "-threads",
                "1",
                "-i",
                str(path.with_suffix(".h264")),
                "-vf",
                f"select=eq(n\\,{pos})",
                "-frames:v",
                "1",
                "-threads",
                "1",
                "-f",
                "image2pipe",
                "-c:v",
                "png",
                "-",
            ]
        )
        origin = "接收码流解码"
    if not png.startswith(b"\x89PNG"):
        raise ValueError(path)
    return {
        "id": index,
        "ms": round(times[index]),
        "right": right[index],
        "origin": origin,
        "data": base64.b64encode(png).decode(),
    }


def build(folder, target):
    groups = {}
    photos = {"letters": {}, "weak": {}, "recovered": {}}
    for name, pair in load(folder):
        rows = groups[name] = {}
        for mode, (r, curves, d, path) in pair.items():
            rows[mode] = {**r, "curves": curves, "steps": d["desktop"].get("transitions", [])}
            if r["seed"] == 91 and r["network"] == "handoff":
                photos["letters"][mode] = example(d, path, True)
                photos["weak"][mode] = example(d, path, False)
            if r["seed"] == 91 and r["network"] == "recovery":
                photos["recovered"][mode] = example(d, path, False)
    template = Path(__file__).with_suffix(".html").read_text()
    target.write_text(
        template.replace("__GROUPS__", json.dumps(groups)).replace("__PHOTOS__", json.dumps(photos))
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("folder", type=Path)
    p.add_argument("output", type=Path)
    opts = p.parse_args()
    build(opts.folder, opts.output)
