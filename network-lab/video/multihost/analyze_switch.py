"""P3 path-change results: line each event up with the presentation gap it caused.

    python3 -B multihost/analyze_switch.py <WORK_DIR>   > p3.jsonl

Reads WORK_DIR/p3-events.tsv (rows written by the P3 driver) and, for the CLI
sessions, WORK_DIR/p3/<event>-<arm>/frames.txt. Clocks: every stamp is Linux
CLOCK_MONOTONIC in ms, so the event time and the frame clock share an origin.

  kind=cli   ev arm t_ev t_up summary-json   (resumption.py, frame_clock.py)
  kind=bench-linkN  arm t_ev t_up rc         (bench trial moving-500-r1-<arm>-s60)
"""

import json
import sys
from pathlib import Path


def around(stamps, ev_rel, horizon=4000):
    """Frames before/after an event and the gap that spans it (ms), if any."""
    before = [t for t in stamps if t < ev_rel]
    after = [t for t in stamps if t >= ev_rel]
    gaps = [(b - a, a) for a, b in zip(stamps, stamps[1:]) if b - a >= 150]
    spanning = [(g, a) for g, a in gaps if a < ev_rel + horizon and a + g > ev_rel]
    longest = max((g for g, _ in gaps), default=0)
    return {
        "frames_before": len(before),
        "frames_after": len(after),
        "recovery_ms": round(spanning[0][0] + spanning[0][1] - ev_rel) if spanning else 0,
        "gap_ms": spanning[0][0] if spanning else 0,
        "longest_gap_ms": longest,
        "gaps150": len(gaps),
        "recovered": bool(after) and (not spanning or spanning[0][0] + spanning[0][1] - ev_rel < 15000),
    }


def cli(work, ev, arm, t_ev, t_up, summary):
    d = work / "p3" / f"{ev}-{arm}"
    stamps = [float(x) for x in (d / "frames.txt").read_text().split()] if (d / "frames.txt").exists() else []
    sf = d / "frames.txt.summary"
    if not summary and sf.exists() and sf.stat().st_size:
        summary = json.loads(sf.read_text())
    origin = summary.get("origin_ms") if summary else None
    out = {"kind": "cli", "event": ev, "arm": arm, "frames": len(stamps), "event_ms": t_up - t_ev}
    if origin is None or not stamps:
        return dict(out, error="no frames")
    out.update(around(stamps, t_ev - origin))
    out["first_after_ms"] = round(min(t for t in stamps if t >= t_ev - origin) - (t_ev - origin)) if out["frames_after"] else None
    return out


def bench(work, outage, arm, t_ev, t_up, rc):
    # The 2 s pass ran as round 1, the 10 s pass (rerun after a name clash) as round 5.
    path = work / "bench" / "trials-p3" / f"moving-500-r{1 if outage == 2 else 5}-{arm}-s60.json"
    if rc:
        return {"kind": "bench-link", "outage": outage, "arm": arm, "rc": rc, "error": "trial failed"}
    if not path.exists():
        return {"kind": "bench-link", "outage": outage, "arm": arm, "rc": rc, "error": "no trial file"}
    d = json.loads(path.read_text())
    # The merged file carries no start; the sender's raw half does.
    start = json.loads((path.parent / "raw" / f"{path.stem}.sender.json").read_text())["start"]
    pres = [t for t, _ in d["pixels"] if _]
    ev_rel = t_ev - start
    out = {"kind": "bench-link", "outage": outage, "arm": arm, "rc": rc, "sent": len(d["source"]) - 1, "pres": len(set(i for _, i in d["pixels"]) - {0}), "event_ms": t_up - t_ev}
    out.update(around(pres, ev_rel))
    return out


def main(work):
    work = Path(work)
    for line in (work / "p3-events.tsv").read_text().splitlines():
        f = line.split("\t")
        if f[0] == "cli":
            ev, arm, t_ev, t_up = f[1], f[2], int(f[3]), int(f[4])
            try:
                summary = json.loads(f[5]) if len(f) > 5 and f[5] else None
            except json.JSONDecodeError:
                summary = None
            print(json.dumps(cli(work, ev, arm, t_ev, t_up, summary)))
        elif f[0].startswith("bench-link"):
            print(json.dumps(bench(work, int(f[0][10:]), f[1], int(f[2]), int(f[3]), int(f[4]))))


if __name__ == "__main__":
    main(sys.argv[1])
