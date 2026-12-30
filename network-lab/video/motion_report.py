"""Render a self-contained interactive chart after score_motion.py."""

import argparse
import csv
import itertools
import json
from pathlib import Path


def render(folder):
    trials = {}
    for subdir, filename in [("rounds", "motion-results.csv"), ("live", "live-results.csv")]:
        with (folder / filename).open() as file:
            for row in csv.DictReader(file):
                side = row.get("kind", "near")
                trial = row["trial"]
                name = trial + "_" + side if subdir == "rounds" else trial
                raw = json.loads((folder / subdir / (name + ".json")).read_text())
                pixels = raw["pixels"]
                row["counts"] = [
                    sum(i * 60 <= index < (i + 1) * 60 for _, index in pixels) for i in range(22)
                ]
                row["gaps"] = [
                    round(
                        max(
                            (
                                b - a
                                for (a, _), (b, index) in itertools.pairwise(pixels)
                                if i * 60 <= index < (i + 1) * 60
                            ),
                            default=0,
                        )
                    )
                    for i in range(22)
                ]
                key = "live-" + trial if subdir == "live" else trial
                trials.setdefault(key, {})[side] = row
    for name, pair in trials.items():
        if name.startswith("fec"):
            pair["tail"] = trials[name.replace("fec", "steady")]["tail"]
    data = json.dumps(trials, allow_nan=False).replace("<", "\\u003c")
    return Path(__file__).with_suffix(".html").read_text().replace("__DATA__", data)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.write_text(render(args.folder))
