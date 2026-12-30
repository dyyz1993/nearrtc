"""Fit the viewer/sender clock offset and merge the two bench halves.

merge_bench.py <sender.json> <viewer.json> [out.json]

The sender and viewer keep raw monotonic timestamps (seconds for Python
rows, wall-clock ms for the page). This module maps every viewer stamp onto
the sender's clock with the offset fitted from the control-channel probes,
re-bases everything on the sender's start, and writes the single-host trial
schema plus a "clock" section. Offsets are viewer minus sender in ms.
"""

import argparse
import copy
import json
from pathlib import Path
from statistics import mean


class Clock:
    """Offset viewer - sender (ms) as a line over viewer time, from four-timestamp probes."""

    def __init__(self, probes, window_ms=1.0):
        rows = []
        for t1, t2, t3, t4 in probes:
            rtt = (t4 - t1) - (t3 - t2)
            if rtt >= 0:
                rows.append((t3, ((t2 - t1) + (t3 - t4)) / 2, rtt))
        if len(rows) < 3:
            raise ValueError("need at least three clock probes")
        self.rtts = sorted(rtt for _, _, rtt in rows)
        self.floor = self.rtts[0]
        # The fastest samples suffer least from queueing on either leg. The
        # window grows with the RTT so a slow path still yields enough of them.
        window = max(window_ms, self.floor / 10)
        self.best = [(t, o) for t, o, rtt in rows if rtt <= self.floor + window]
        if len(self.best) < 5:
            self.best = [(t, o) for t, o, _ in sorted(rows, key=lambda row: row[2])[:5]]
        self.at = mean(t for t, _ in self.best)
        self.offset = mean(o for _, o in self.best)
        spread_t = sum((t - self.at) ** 2 for t, _ in self.best)
        self.slope = (
            sum((t - self.at) * (o - self.offset) for t, o in self.best) / spread_t if spread_t else 0.0
        )
        self.spread = max(o for _, o in self.best) - min(o for _, o in self.best)
        self.samples = len(rows)

    def to_sender(self, viewer_ms):
        return viewer_ms - (self.offset + self.slope * (viewer_ms - self.at))

    def summary(self):
        # A one-sided path skews every sample by at most half the RTT; the
        # spread of the selected samples is the remaining jitter.
        return {
            "samples": self.samples,
            "selected": len(self.best),
            "min_rtt_ms": round(self.floor, 3),
            "p50_rtt_ms": round(self.rtts[len(self.rtts) // 2], 3),
            "offset_ms": round(self.offset, 3),
            "drift_ppm": round(self.slope * 1e6, 2),
            "spread_ms": round(self.spread, 3),
            "error_ms": round(self.floor / 2 + self.spread / 2, 3),
        }


def merge(sender, viewer):
    clock = Clock(sender["probes"])
    start = sender["start"]

    def from_sender(seconds):
        return seconds * 1000 - start

    def from_viewer(ms):
        return clock.to_sender(ms) - start

    def from_page(wall_ms):
        epoch = viewer["epoch"]
        return from_viewer(wall_ms - epoch["wall"] + epoch["mono"])

    stats = copy.deepcopy(viewer["stats"])
    for stat in stats:
        for row in stat["decoded"]:
            row[0] = round(from_page(row[0]), 2)
    events = [[round(from_sender(t) / 1000, 4), name] for t, name in sender["events"]]
    events += [[round(from_viewer(t * 1000) / 1000, 4), name] for t, name in viewer["events"]]
    events.sort(key=lambda row: row[0])
    desktop = copy.deepcopy(sender["desktop"])
    desktop["rx"] = viewer["rx_ids"]
    desktop["captures"] = viewer["captures"]
    iface = sender.get("iface")
    wire = [0, 0]
    if iface:
        seconds = (iface["stop"] - iface["start"]) / 1000
        wire = [
            max(0, round((delta - rate * seconds) * 8))
            for delta, rate in (
                (iface["tx"][1] - iface["tx"][0], iface["pre"][0]),
                (iface["rx"][1] - iface["rx"][0], iface["pre"][1]),
            )
        ]
    # Both directions are counted by the sender's forwarder; the viewer's half only echoes the shape.
    host, view = sender.get("shaper") or {}, viewer.get("shaper") or {}
    shape = host.get("shape") or view.get("shape")
    a_to_b, b_to_a = host.get("host_to_viewer"), host.get("viewer_to_host")

    def dropped(counts):
        return sum(counts.get(key, 0) for key in ("lost", "overflow", "blackout")) if counts else 0

    return {
        "two_host": True,
        "clock": clock.summary(),
        "wire_source": f"if:{iface['name']}" if iface else None,
        "live": False,
        "reserve": False,
        "rapid": False,
        "network": sender["config"]["network"],
        "capacity": sender["config"]["rate"] / 1000,
        "seed": sender["config"]["seed"],
        "injected": [],
        "overflow": ((a_to_b or {}).get("overflow", 0) + (b_to_a or {}).get("overflow", 0)) if shape else 0,
        "shaper": {"shape": shape, "host_to_viewer": a_to_b, "viewer_to_host": b_to_a} if shape else None,
        "levels": [],
        "protected": sender["config"]["protect"],
        "repaired": viewer["repaired"] if sender["kind"] == "near" else None,
        "view": "paced",
        "received": [[round(from_viewer(t * 1000), 2), index] for t, index in viewer["received"]],
        "stats": stats,
        "kind": sender["kind"],
        "case": "steady",
        "mbps": sender["config"]["rate"] / 1000,
        "fps": 30,
        "seconds": sender["config"]["seconds"],
        "sha256": sender["sha256"],
        "source": {index: round(from_sender(t), 3) for index, t in sender["source"].items()},
        "pixels": [[round(from_page(t), 3), index] for t, index in viewer["pixels"]],
        "states": [[round(from_page(t), 3), state] for t, state in viewer["states"]],
        "errors": [[round(from_page(t), 3), text] for t, text in viewer["errors"]],
        "events": events,
        "offers": [round(from_viewer(t * 1000) / 1000, 4) for t in viewer["offers"]],
        "wire": wire,
        "lost": dropped(a_to_b) + dropped(b_to_a) if shape else None,
        "moves": [viewer["relay"]] if viewer.get("relay") else [],
        "transport": None,
        "complete": viewer["complete"] if sender["kind"] == "near" else None,
        "desktop": desktop,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sender", type=Path)
    parser.add_argument("viewer", type=Path)
    parser.add_argument("output", type=Path, nargs="?")
    opts = parser.parse_args()
    result = merge(
        json.loads(opts.sender.read_text()), json.loads(opts.viewer.read_text())
    )
    merged = opts.sender.name.replace(".sender.json", ".json")
    folder = opts.sender.parent.parent if opts.sender.parent.name == "raw" else opts.sender.parent
    target = opts.output or folder / merged
    target.write_text(json.dumps(result))
    print(target.name, json.dumps(result["clock"]), f"wire={result['wire']}")
