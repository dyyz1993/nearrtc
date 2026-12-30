"""Static-text SSIM of the slot captures a two-host bench trial leaves behind.

    python3 -B multihost/text_ssim.py --source lab/focus/desk.i420 <trials-dir>...  > ssim.jsonl

The near arms keep the presented frame at each snapshot slot (window.desktopPNGs)
and the TailRemote arm screenshots #screen at the same slots (PR #34); both land
in <name>.<slot>.png. The scorer is score_focus.TextScore against the focus
source's first frame, i.e. the same static-text measure the single-host runs
reported.
"""

import argparse
import json
import sys
from pathlib import Path

import cv2
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from focus import HD, scale  # noqa: E402
from score_focus import TextScore  # noqa: E402


def main():
    cv2.setNumThreads(1)
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--source", type=Path, required=True, help="focus/desk.i420")
    p.add_argument("folders", type=Path, nargs="+")
    args = p.parse_args()
    frame = np.memmap(args.source, dtype=np.uint8, mode="r", shape=(3240, 3840))
    scorer = TextScore(scale(frame, HD)[:1080])
    seen = set()
    for folder in args.folders:
        for png in sorted(folder.glob("*.png")):
            # <name>.<slot>.png: the slot is the second-to-last suffix.
            stem = png.name.rsplit(".", 2)[0]
            if stem in seen:
                continue
            slots = [
                q for q in folder.glob(stem + ".*.png") if q.name.split(".")[-2].isdigit()
            ]
            # Only native 1080p captures count: the page's own VideoFrame PNGs.
            # (TailRemote's trial also gets 768x432 element screenshots from the
            # viewer; those are skipped rather than upscaled.)
            scores = []
            for shot in slots:
                luma = cv2.imread(str(shot), cv2.IMREAD_GRAYSCALE)
                if luma is not None and luma.shape == (1080, 1920):
                    scores.append(round(scorer.compare(luma), 5))
            if not scores:
                continue
            seen.add(stem)
            print(json.dumps({"file": stem + ".json", "slots": len(scores), "text_ssim": round(float(np.mean(scores)), 5), "text_min": min(scores), "per_slot": scores}))


if __name__ == "__main__":
    main()
