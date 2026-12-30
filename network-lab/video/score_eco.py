"""Pair runs and account for all traffic on the simulated bottleneck."""

import argparse
import csv
import json
from collections import defaultdict
from pathlib import Path
from statistics import mean

from score_settle import score

MODES = {"lean", "tail", "eco"}


def comparable(actual, reference):
    # Compare unrounded integer bit counts, not the rounded CSV rates.
    return all(
        b > 0 and abs(a - b) * 10 <= b
        for a, b in ((actual[0], reference[0]), (sum(actual), sum(reference)))
    )


def data_fragments(size):
    # Same choice as balanced_stride in neartc-video.rs, including ties.
    minimum = (size + 1146) // 1147
    return min(range(minimum, 6), key=lambda n: (size + n - 1) // n + (n + 1) * 81, default=minimum)


def breakdown(d):
    info = d["desktop"]
    forward, reverse = d["wire"]
    scale = d["seconds"] * 1000
    ids = list(map(int, d["source"]))
    fills = set(info["refinements"])
    if not fills.issubset(ids):
        raise ValueError("unrecorded refinement")
    lengths = info["sizes"]
    static = sum(n for i, n in zip(ids, lengths, strict=True) if i in fills)
    payload = sum(lengths)
    # A difference from the TailRTC encode total can also include retransmits
    # or unsent video. Its parity cannot be isolated from the trace.
    rate = lambda bits: round(bits / scale, 2)
    result = {
        "forward": rate(forward),
        "reverse": rate(reverse),
        "total": rate(forward + reverse),
        "active_payload": rate(8 * (payload - static)),
        "idle_payload": rate(8 * static),
        "non_video": rate(forward - 8 * payload),
        "data_headers": None,
        "repair_wire": None,
    }
    if d["kind"] == "near":
        if d["protected"] != "balanced" or not all(d["wire"]):
            raise ValueError("expected one active balanced link")
        # A record carries 33 bytes of overhead. Every UDP piece adds
        # 28 IPv4/UDP bytes, a 41-byte path envelope and 12 framing bytes.
        parts = sum(data_fragments(n + 33) for n in lengths)
        headers = 8 * (33 * len(lengths) + 81 * parts)
        data_bits = payload * 8 + headers
        if "media_bits" in d:
            data, repair = d["media_bits"]
            if data_bits != data or d["datagrams"][0] != parts or data + repair != forward:
                raise ValueError("unexpected media or control traffic")
        else:
            # Historical steady, single-path, no migration/control datagrams.
            repair = forward - data_bits
        if repair < 0:
            raise ValueError("payload exceeds link traffic")
        result.update(data_headers=rate(headers), repair_wire=rate(repair))
    return result


def read_text(path, info):
    import cv2

    from score_focus import cer, recognize

    cv2.setNumThreads(1)
    result = {}
    for slot in (72, 312):
        idx = info["captures"].get(str(slot))
        value = None
        if idx is not None and idx < (90 if slot == 72 else 360):
            frame = cv2.imread(str(path.with_suffix(f".{slot}.png")))
            if frame is None:
                raise ValueError("missing snapshot")
            value = cer(recognize(cv2.cvtColor(frame, cv2.COLOR_BGR2GRAY)))
        result[f"cer_{slot}"] = value
    return result


def load(folder, ocr=False):
    groups = defaultdict(dict)
    for path in sorted(folder.glob("*.json")):
        name, mode = path.stem.rsplit("-", 1)
        d = json.loads(path.read_text())
        if mode != d["desktop"]["variant"]:
            raise ValueError(path)
        groups[name][mode] = (d, path)
    if not groups:
        raise ValueError("no trials")
    rows = []
    for name, items in groups.items():
        if set(items) != MODES:
            raise ValueError(f"missing or extra trial for {name}")
        specs = {
            (
                d["network"],
                d["seed"],
                d["capacity"],
                d["seconds"],
                d["fps"],
                d["desktop"]["input_signature"],
                json.dumps(d["desktop"]["windows"]),
            )
            for d, _ in items.values()
        }
        if len(specs) != 1:
            raise ValueError(f"different conditions for {name}")
        tail = items["tail"][0]["wire"]
        matched = comparable(items["eco"][0]["wire"], tail)
        for mode in ("eco", "lean", "tail"):
            d, path = items[mode]
            if d["seconds"] != 11 or d["fps"] != 30:
                raise ValueError("wrong source schedule")
            r, _ = score(d)
            r.update(breakdown(d))
            r.update(eco_pair_matched=matched)
            if ocr:
                r.update(read_text(path, d["desktop"]))
            rows.append(r)
    return rows


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("folder", type=Path)
    p.add_argument("--csv", type=Path, default=Path("eco-results.csv"))
    p.add_argument("--ocr", action="store_true")
    opts = p.parse_args()
    rows = load(opts.folder, opts.ocr)
    with opts.csv.open("w", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=rows[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    for net in sorted({r["network"] for r in rows}):
        for mode in ("eco", "lean", "tail"):
            rs = [r for r in rows if r["network"] == net and r["mode"] == mode]
            print(
                net,
                mode,
                len(rs),
                {
                    k: round(mean(r[k] for r in rs), 3)
                    for k in (
                        "forward",
                        "reverse",
                        "total",
                        "active_payload",
                        "idle_payload",
                        "non_video",
                        "fps",
                        "changed_fps",
                        "text",
                        "age_ms",
                        "age_p95_ms",
                        "code_end",
                        "texture_end",
                    )
                },
            )


if __name__ == "__main__":
    main()
