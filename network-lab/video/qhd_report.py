"""Generate a standalone comparison from the paired viewer traces and SSIM samples."""

import argparse
import csv
import json
from collections import Counter
from pathlib import Path

from score_qhd import compare


def render(folder):
    paths = sorted((folder / "runs").glob("*.json"))
    pairs = {}
    for row in compare(paths):
        name = row["run"]
        kind = row["kind"]
        raw = json.loads((folder / "runs" / f"{name}_{kind}.json").read_text())
        source = raw["source"]
        samples = [(round(t, 1), round(t - source[str(index)], 1)) for t, index in raw["pixels"]]
        counts = Counter(int(t // 1000) for t, _ in samples)
        pairs.setdefault(name, {})[kind] = {
            **row,
            "ages": samples,
            "counts": [counts[i] for i in range(raw["seconds"] + 1)],
        }
    with (folder / "quality-results.csv").open() as f:
        quality = list(csv.DictReader(f))
    data = json.dumps([pairs, quality], allow_nan=False, separators=(",", ":")).replace(
        "<", "\\u003c"
    )
    return Path(__file__).with_name("qhd_report.html").read_text().replace("__RESULTS__", data)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.write_text(render(args.folder))
