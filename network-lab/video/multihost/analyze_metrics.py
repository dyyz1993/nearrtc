"""Per-trial metrics for merged two-host bench files (single-host trial schema + clock + shaper).

    python3 -B multihost/analyze_metrics.py '<trials-dir>/*.json' [--min-gap 150]

Prints one JSON line per trial: frame counts, cross-machine and receiver-local
latencies, presentation gaps, the controller's phase transitions, the shaper's
counters per direction and the encoder payload rate.
"""

import glob
import json
import sys


def pct(values, p):
    return values[min(len(values) - 1, int(len(values) * p))] if values else float("nan")


def latency(a, b):
    values = sorted(b[i] - a[i] for i in b if i in a and i)
    return [round(pct(values, 0.5)), round(pct(values, 0.95)), round(values[-1])] if values else None


def metrics(path, sender=None):
    d = json.load(open(path))
    sender = sender or {}
    enc = {int(k): t for k, t in d["source"].items()}
    rx = {i: t for t, i in d["received"]}
    stats = d["stats"][0] if isinstance(d["stats"], list) else d["stats"]
    dec = {i: t for t, i in stats["decoded"]}
    pres = dict((i, t) for t, i in d["pixels"])
    quality = stats.get("quality") or []
    changed = [(t, i) for (t, i), (_, _, _, level) in zip(d["pixels"], quality) if i and level >= 574]
    gaps = [b[0] - a[0] for a, b in zip(changed, changed[1:])]
    ages = sorted(t - i * 1000 / 60 for t, i in changed)
    events = [(t, m) for t, m in d["events"] if t >= 0]
    desktop = d.get("desktop") or {}
    iface = d.get("iface")
    window = (iface["stop"] - iface["start"]) / 1000 if iface else d.get("seconds", 20) + 1.5
    shape = d.get("shaper") or {}
    directions = {}
    for name, key in (("h>v", "host_to_viewer"), ("v>h", "viewer_to_host")):
        counts = shape.get(key)
        if counts:
            directions[name] = {
                "in": counts["in"],
                "out": counts["out"],
                "lost": counts["lost"],
                "overflow": counts["overflow"],
                "kbps": round(counts["bits"] / window / 1000, 1),
                "peak_backlog_ms": counts.get("peak_backlog_ms"),
            }
    return {
        "file": path.rsplit("/", 1)[-1],
        "kind": d.get("kind"),
        "shape": shape.get("shape"),
        "sent": len(enc) - 1,
        "rx": len(rx),
        "dec": len(dec),
        "pres": len(pres),
        "changed": len(changed),
        "trimmed": sum(1 for k in dec if k not in pres),
        "dropped": stats.get("dropped"),
        "e2rx": latency(enc, rx),
        "rx2d": latency(rx, dec),
        "d2p": latency(dec, pres),
        "e2p": latency(enc, pres),
        "age": [round(pct(ages, 0.5)), round(ages[-1])] if ages else None,
        "gaps150": sum(g >= 150 for g in gaps),
        "gaps200": sum(g >= 200 for g in gaps),
        "gaps300": sum(g >= 300 for g in gaps),
        "longest": round(max(gaps)) if gaps else None,
        "clock_err": round(d["clock"]["error_ms"], 2) if d.get("clock") else None,
        "nacks": sum("nack" in m for _, m in events),
        "replays": sum("replay=" in m for _, m in events),
        "transitions": desktop.get("transitions"),
        "payload_kbps": round(sender["sent_bytes"] * 8 / 1000 / max(1, d.get("seconds", 20)), 1)
        if sender.get("sent_bytes")
        else None,
        "shaper": directions,
        "lost": d.get("lost"),
        "overflow": d.get("overflow"),
        "sent_bytes": sender.get("sent_bytes"),
    }


def main(argv):
    files = []
    for arg in argv:
        if arg.startswith("--"):
            continue
        files += sorted(glob.glob(arg)) if any(c in arg for c in "*?") else [arg]
        if arg.endswith("/"):
            files = sorted(glob.glob(arg + "*.json"))
    for path in files:
        if path.endswith(".sender.json") or path.endswith(".viewer.json") or "/raw/" in path:
            continue
        try:
            d = json.load(open(path))
        except Exception as exc:  # noqa: BLE001
            print(json.dumps({"file": path, "error": str(exc)}))
            continue
        # the raw sender half carries sent_bytes/transitions; merged files keep neither
        import os

        folder, base = os.path.split(path)
        for raw in (os.path.join(folder, "raw", base.replace(".json", ".sender.json")), base.replace(".json", ".sender.json")):
            if os.path.exists(raw):
                s = json.load(open(raw))
                d = {"sent_bytes": s.get("sent_bytes")}
                if not d.get("desktop"):
                    d["desktop"] = s.get("desktop") or {}
                break
        print(json.dumps(metrics(path, d), ensure_ascii=False))


if __name__ == "__main__":
    main(sys.argv[1:])
