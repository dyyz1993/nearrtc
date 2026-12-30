"""Package original Chromium captures and measured scores in a single HTML file."""

import argparse
import base64
import csv
import json
from pathlib import Path


def render(base, embed):
    groups = {}
    for group in ("trials", "long"):
        folder = base / group
        with (folder / "focus-results.csv").open() as file:
            for row in csv.DictReader(file):
                name = row["trial"]
                sample, rate, mode = name.split("-")
                if embed and sample != "r1":
                    continue
                trial = json.loads((folder / (name + ".json")).read_text())
                key = f"{group}-{rate}-{sample}"
                row["img"] = {}
                for slot, tick in trial["desktop"]["captures"].items():
                    filename = folder / f"{name}.{slot}.png"
                    src = str(filename.relative_to(base))
                    if embed:
                        src = (
                            "data:image/png;base64,"
                            + base64.b64encode(filename.read_bytes()).decode()
                        )
                    row["img"][slot] = [src, round(tick / 60, 3)]
                groups.setdefault(key, {})[mode] = row
    data = json.dumps(groups, allow_nan=False, separators=(",", ":")).replace("<", "\\u003c")
    return Path(__file__).with_suffix(".html").read_text().replace("__DATA__", data)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("folder", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("--embed", action="store_true", help="embed first-round PNGs for standalone use")
    args = p.parse_args()
    args.output.write_text(render(args.folder, args.embed))
