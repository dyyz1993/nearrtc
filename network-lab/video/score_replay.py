"""Compare simultaneous-motion trials, without giving delayed pictures credit for recovery."""

import argparse
import csv
import json
from collections import defaultdict
from itertools import pairwise
from pathlib import Path
from statistics import mean

from score_eco import comparable, read_text
from score_moving import score as motion_score
from settle_bench import PROFILES

LATEST = {"replay": 245, "latest": 245, "tail": 300}
TARGETS = {"quick": 265, "replay": 245, "tail": 300}


def changes(d):
    # motion_score verifies the IDs, the order and the aligned quality samples.
    for (t, i), (_, _, text, delta) in zip(d["pixels"], d["stats"][0]["quality"], strict=True):
        if i and delta >= 574:
            yield t, i, text


def recoveries(d):
    """Split capture wait + encoding from the subsequent path to presentation."""
    shown = list(changes(d))
    for _, end, prob in PROFILES[d["network"]]:
        if prob != 1:
            continue
        for t, i, text in shown:
            if i / 60 >= end:
                encoded = d["source"][str(i)]
                yield {
                    "id": i,
                    "encode_ready_ms": round(encoded - end * 1000, 3),
                    "after_encode_ms": round(t - encoded, 3),
                    "delay_ms": round(t - end * 1000, 3),
                    "text": text,
                }
                break
        else:
            # A run with no recovery must not silently drop out of the mean.
            raise ValueError("no changed post-outage picture")


def recovery_pacing(d):
    """Use the change clock for all arms. Only NearRTC exposes decoder callbacks."""
    viewed = list(changes(d))
    stats = d["stats"][0]
    decoded = {i: t for t, i in stats["decoded"]}
    result = {
        "trimmed": stats["trimmed"] if decoded else None,
        "decoder_outputs": len(decoded) if decoded else None,
    }
    gaps = [b[0] - a[0] for a, b in pairwise(viewed)]
    for threshold in (200, 300, 400):
        result[f"gaps_ge_{threshold}ms"] = sum(gap >= threshold for gap in gaps)
    for j in (1, 2):
        for key in ("fresh_ms", "draw_wait_ms", "source_age_ms"):
            result[f"cut{j}_{key}"] = None
    ends = [end for _, end, loss in PROFILES[d["network"]] if loss == 1]
    for j, end in enumerate(ends, 1):
        # A new source ID alone can still be a stale action.
        new = [(t, i) for t, i, _ in viewed if i / 60 >= end]
        if not new:
            raise ValueError("no changed post-outage picture")
        t, i = new[0]
        result[f"cut{j}_source_age_ms"] = round(t - i * 1000 / 60, 3)
        if decoded:
            result[f"cut{j}_draw_wait_ms"] = round(t - decoded[i], 3)
        for a, b, c in zip(new, new[1:], new[2:]):
            if (
                b[0] - a[0] <= 100
                and c[0] - b[0] <= 100
                and all(t - i * 1000 / 60 <= 250 for t, i in (a, b, c))
            ):
                # Time to confirmation of three consecutive fresh changes.
                result[f"cut{j}_fresh_ms"] = round(c[0] - end * 1000, 3)
                break
    return result


def score(d, *, latest=False):
    row = motion_score(d)
    mode = row["mode"]
    if (
        row["video_kbps"] != (LATEST if latest else TARGETS).get(mode)
        or (
            mode == "latest"
            and (d["desktop"].get("motion_kbps") != 235 or d["desktop"].get("catchup_ms") != 165)
        )
        or d["protected"] != (False if mode == "tail" else mode)
        or d["mbps"] != 0.5
        or not d["desktop"]["input_signature"]
    ):
        raise ValueError("unexpected encoder or transport configuration")
    cuts = list(recoveries(d))
    changed = list(changes(d))
    # The nineteen full wall-clock seconds after startup. Do not count
    # the post-capture drain as a substitute for motion during a stall.
    cadence = [0] * 19
    for t, _, _ in changed:
        second = int(t // 1000)
        if 1 <= second < 20:
            cadence[second - 1] += 1
    row.update(
        min_wall_fps=min(cadence),
        seconds_under_30=sum(n < 30 for n in cadence),
        skipped=599 - row["sent"],
        unseen=row["sent"] - row["shown"],
        below_threshold=row["shown"] - row["changed"],
        over_350ms=sum(t - i * 1000 / 60 > 350 for t, i, _ in changed),
        full_30=row["changed"] == 599,
        retransmit_kbps=round(d["repeat_bits"] / 20000, 3) if "repeat_bits" in d else None,
        replay_batches=sum(msg.startswith("tx replay=") for _, msg in d["events"]),
    )
    for j in range(2):
        for key in ("id", "encode_ready_ms", "after_encode_ms", "delay_ms", "text"):
            row[f"cut{j + 1}_{key}"] = cuts[j][key] if cuts else None
    if latest:
        row.update(recovery_pacing(d))
    return row


def load(folder, *, ocr=False, latest=False):
    targets = LATEST if latest else TARGETS
    current, previous = ("latest", "replay") if latest else ("replay", "quick")
    groups = defaultdict(dict)
    signatures = set()
    for path in sorted(folder.glob("*.json")):
        d = json.loads(path.read_text())
        row = score(d, latest=latest)
        mode = row["mode"]
        name = f"{row['network']}-500-r{row['seed'] - 90}"
        if path.stem != f"{name}-{mode}":
            raise ValueError(path)
        signatures.add(d["desktop"]["input_signature"])
        if ocr:
            row.update(read_text(path, d["desktop"]))
        groups[name][mode] = (d["wire"], row)
    if len(signatures) != 1:
        raise ValueError("expected one shared desktop capture")
    rows = []
    for name, group in groups.items():
        if group.keys() != targets.keys():
            raise ValueError(f"incomplete triple {name}")
        reference = group["tail"][0]
        matched = comparable(group[current][0], reference)
        prior_match = comparable(group[previous][0], reference)
        for _, row in group.values():
            rows.append({**row, "matched": matched, f"{previous}_matched": prior_match})
    return rows


def summary(rows, *, latest=False):
    for net in ("moving", "moving_loss"):
        for subset, pick in (
            ("all", lambda r: True),
            ("matched", lambda r: r["matched"]),
            ("fresh", lambda r: r["seed"] > (110 if latest else 104)),
        ):
            for mode in LATEST if latest else TARGETS:
                group = [r for r in rows if r["network"] == net and r["mode"] == mode and pick(r)]
                if not group:
                    continue
                print(net, subset, mode, len(group), end=" ")
                for key in ("forward", "total", "changed_fps", "timely_fps", "text", "max_gap_ms"):
                    value = mean(r[key] for r in group)
                    if key == "changed_fps":
                        value = mean(r["changed"] for r in group) * 30 / 599
                    elif key == "timely_fps":
                        value = mean(r["changed"] - r["over_350ms"] for r in group) * 30 / 599
                    print(f"{key}={value:.4f}", end=" ")
                if net == "moving":
                    for key in ("encode_ready_ms", "after_encode_ms", "delay_ms", "text"):
                        avg = mean(r[f"cut{i}_{key}"] for r in group for i in (1, 2))
                        print(f"cut_{key}={avg:.4f}", end=" ")
                print()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--csv", type=Path, default=Path("replay-results.csv"))
    parser.add_argument("--ocr", action="store_true", help="read English samples with Tesseract")
    parser.add_argument(
        "--latest", action="store_true", help="compare Latest, Replay and TailRemote"
    )
    opts = parser.parse_args()
    results = load(opts.folder, ocr=opts.ocr, latest=opts.latest)
    with opts.csv.open("w", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=results[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(results)
    summary(results, latest=opts.latest)
