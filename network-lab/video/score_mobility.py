"""Score fresh post-outage video from the Chromium pixel logs."""

import argparse
import csv
import itertools
import json
import sys
from pathlib import Path


def groups(blackouts):
    # A 250 ms up window between cuts cannot establish sustained recovery.
    result = []
    for start, end in blackouts:
        if result and start - result[-1][1] < 0.5:
            result[-1][1] = end
            result[-1][2] += 1
        else:
            result.append([start, end, 1])
    return result


def recovery(pixels, source, up_ms, until_ms):
    # Ignore queued frames captured before the link returned. Demand three
    # fresh advances within 200 ms so an isolated IDR does not count.
    candidates = [
        (stamp, index)
        for stamp, index in pixels
        if up_ms <= stamp < until_ms and source[index][0] >= up_ms
    ]
    for a, b, c in zip(candidates, candidates[1:], candidates[2:]):
        if a[1] < b[1] < c[1] and c[0] - a[0] <= 200:
            return round(a[0] - up_ms, 2)
    return None


def measure(d):
    source = d["source"]
    if d["exceptions"] or d["errors"] or any(not drop for _, drop in d["packets"]):
        raise ValueError("invalid session or missing impairment")
    if d["case"] in ("rebind", "wifi_host", "wifi_viewer") and not all(d["rebound_packets"]):
        raise ValueError("missing port change")
    if d.get("transport_feedback") and d["case"] in ("rebind", "wifi_host", "wifi_viewer"):
        log = d["tx" if d["case"] == "wifi_viewer" else "rx"]
        if log.count("peer_validated") < 2:
            raise ValueError("peer validation missing during migration or return")
    for name in ("near", "tail"):
        pixels = d[name]
        if not pixels or any(i < 0 or i >= len(source) or t < source[i][0] for t, i in pixels):
            raise ValueError("invalid frame ID or timestamp")
        if any(t >= s or i >= j for (t, i), (s, j) in itertools.pairwise(pixels)):
            raise ValueError("out-of-order display")
    cuts = groups(d["blackouts"])
    for i, (start, end, n) in enumerate(cuts):
        until = 1000 * cuts[i + 1][0] if i + 1 < len(cuts) else float("inf")
        # V2 must recover on the replacement port. Waiting for the old
        # route to reopen is a failed migration. Preserve legacy reports.
        if d.get("transport_feedback") and d["case"] == "rebind":
            until = 13900
        row = {
            "case": d["case"],
            "pulse": bool(d.get("heartbeats") or d.get("transport_feedback")),
            "start_s": start,
            "end_s": end,
            "cuts": n,
        }
        for name in ("tail", "near"):
            row[name + "_ms"] = recovery(d[name], source, end * 1000, until)
        row["tail_reoffers"] = sum(start <= t < until / 1000 for t, _ in d["offers"])
        yield row


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("files", type=Path, nargs="+")
    writer = None
    for file in p.parse_args().files:
        for row in measure(json.loads(file.read_text())):
            if writer is None:
                writer = csv.DictWriter(sys.stdout, fieldnames=["run", *row], lineterminator="\n")
                writer.writeheader()
            writer.writerow({"run": file.stem, **row})


if __name__ == "__main__":
    main()
