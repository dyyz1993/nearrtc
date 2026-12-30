"""Generate a standalone receiver report with unmodified PNG examples."""

import argparse
import base64
import json
from pathlib import Path

from score_eco import breakdown, comparable
from score_settle import score


def build(folder, target):
    groups = {}
    images = {}
    eco = any(folder.glob("*-eco.json"))
    lean = eco or any(folder.glob("*-lean.json"))
    primary = "eco" if eco else "lean" if lean else "settle"
    traffic = {}
    example = "random-500-r1" if lean else "random-1000-r1"
    for path in sorted(folder.glob("*.json")):
        data = json.loads(path.read_text())
        row, curves = score(data)
        key, mode = path.stem.rsplit("-", 1)
        if eco:
            row.update(breakdown(data))
            traffic.setdefault(key, {})[mode] = data["wire"]
        groups.setdefault(key, {})[mode] = {**row, "curves": curves}
        if eco and key == "handoff-500-r1" and mode in ("eco", "lean", "tail"):
            shot = path.with_suffix(".312.png")
            if shot.exists():
                images.setdefault("text", {})[mode] = base64.b64encode(shot.read_bytes()).decode()
        if key != example or mode not in (primary, "tail"):
            continue
        images[mode] = []
        times = {i: t for t, i in data["pixels"]}
        for slot, index in data["desktop"]["captures"].items():
            if int(slot) not in (72, 108, 196, 312, 390, 600, 92, 138, 362, 408):
                continue
            png = path.with_suffix(f".{slot}.png").read_bytes()
            scene = "code" if index < 240 else "texture"
            ms = round(times[index] - (1500 if scene == "code" else 6000))
            images[mode].append([scene, ms, base64.b64encode(png).decode()])
    if any(
        "tail" not in v or not {"settle", "lean", "eco"}.intersection(v) for v in groups.values()
    ):
        raise ValueError("unpaired trial")
    for name, wire in traffic.items():
        groups[name]["eco"]["matched"] = comparable(wire["eco"], wire["tail"])
    template = Path(__file__).with_name("settle_report.html").read_text()
    target.write_text(
        template.replace("/*EXAMPLE*/", example)
        .replace("/*RATE*/", "500 kbps" if lean else "1 Mbps")
        .replace("/*DATA*/", json.dumps(groups))
        .replace("/*IMAGES*/", json.dumps(images))
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("target", type=Path)
    opts = parser.parse_args()
    build(opts.folder, opts.target)
