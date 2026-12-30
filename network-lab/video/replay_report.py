"""Build the standalone motion-recovery report from verified trial triples."""

import argparse
import base64
import json
from pathlib import Path

from score_replay import changes, load
from settle_bench import PROFILES


def render(folder, output, *, latest=False):
    data = []
    for row in load(folder, latest=latest):
        name = f"{row['network']}-500-r{row['seed'] - 90}-{row['mode']}"
        d = json.loads((folder / (name + ".json")).read_text())
        # Keep every changed presentation in a fixed window around each cut.
        # The browser shows the actual captured source time, including old IDs.
        row["charts"] = [
            [
                [round(t - end * 1000, 1), round((i / 60 - end) * 1000, 1), i]
                for t, i, _ in changes(d)
                if -250 < t - end * 1000 < 1100
            ]
            for _, end, p in PROFILES[row["network"]]
            if p == 1
        ]
        row["capture"] = d["desktop"]["captures"].get("312")
        if row["capture"] is not None:
            png = (folder / (name + ".312.png")).read_bytes()
            row["png"] = "data:image/png;base64," + base64.b64encode(png).decode()
        data.append(row)
    template = Path(__file__).with_name("replay_report.html").read_text()
    output.write_text(template.replace("__TRIALS__", json.dumps(data, allow_nan=False)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--latest", action="store_true")
    args = parser.parse_args()
    render(args.folder, args.output, latest=args.latest)
