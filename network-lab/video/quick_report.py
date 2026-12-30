"""Build an offline viewer for paired recovery measurements."""

import argparse
import json
from pathlib import Path

from auto_report import example
from score_quick import load


def build(folder, target, moving=()):
    groups = {}
    photos = {}
    for name, pair in load(folder):
        group = groups[name] = {}
        for mode, (r, curves, data, path) in pair.items():
            group[mode] = {
                **r,
                "curves": curves,
                "wire": data["wire"],
                "steps": data["desktop"].get("transitions", []),
            }
            if r["seed"] != (101 if r["network"] == "extended" else 91) or mode not in (
                "quick",
                "budget",
                "auto",
                "tail",
            ):
                continue
            if r["network"] == "handoff":
                photos.setdefault("letters", {})[mode] = example(data, path, True)
            if r["network"] in ("handoff", "recovery", "sustained", "extended"):
                photos.setdefault(r["network"], {})[mode] = example(data, path, False)
    template = Path(__file__).with_suffix(".html").read_text()
    motion = {}
    reference = None
    for directory in moving:
        from score_moving import load as load_moving

        rows = load_moving(directory)
        (target_rate,) = {r["video_kbps"] for r in rows if r["mode"] == "tail"}
        quick = [
            {k: v for k, v in r.items() if k != "matched"} for r in rows if r["mode"] == "quick"
        ]
        if target_rate in motion or (reference is not None and quick != reference):
            raise ValueError("moving comparisons must reuse Quick and vary TailRemote targets")
        reference = quick
        motion[target_rate] = rows
    template = template.replace("__MOVING__", json.dumps(motion))
    target.write_text(
        template.replace("__DATA__", json.dumps(groups)).replace("__PHOTOS__", json.dumps(photos))
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("folder", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("--moving", type=Path, nargs="+", default=[])
    opts = p.parse_args()
    build(opts.folder, opts.output, opts.moving)
