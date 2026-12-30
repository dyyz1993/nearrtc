"""Three-arm table across seeds: mean (min..max) per (condition, arm).

    python3 -B multihost/table.py <metrics-a.jsonl> <metrics-b.jsonl> ...  > table.md

Every trial counts: cells aggregate the
trials that share a shape string and an arm, and show mean with the range.
Trials with a fast cap get their own row (the cap is part of the condition).
"""

import json
import re
import sys
from collections import defaultdict

LABELS = [
    ("", "对照"),
    ("delay=155", "310 ms"),
    ("delay=155,loss=1", "310 ms + 1% 丢包"),
    ("delay=155,loss=3", "310 ms + 3% 丢包"),
    ("delay=155,loss=5", "310 ms + 5% 丢包"),
    ("delay=155,loss=1,rate=500", "+ 500 kbps 上限"),
    ("delay=155,loss=1,rate=1000", "+ 1 Mbps 上限"),
    ("delay=155,loss=1,rate=3000", "+ 3 Mbps 上限"),
    ("delay=155,loss=1 + at5:rate=0 + at5.12:rate=none", "断流 120 ms"),
    ("delay=155,loss=1 + at5:rate=0 + at5.5:rate=none", "断流 0.5 s"),
    ("delay=155,loss=1 + at5:rate=0 + at7:rate=none", "断流 2 s"),
    ("delay=155,loss=1 + at5:rate=0 + at15:rate=none", "断流 10 s"),
    ("delay=155,loss=1,rate=500 + at5:rate=0 + at7:rate=500", "500 kbps 内断流 2 s"),
    ("delay=155,loss=1,rate=500 + at5:rate=0 + at15:rate=500", "500 kbps 内断流 10 s"),
]


def cap_of(name):
    m = re.search(r"-fc(\d+)", name)
    return int(m[1]) if m else None


def seconds_of(name):
    m = re.search(r"-s(\d+)", name)
    return int(m[1]) if m else 20


def mean(values):
    return sum(values) / len(values) if values else float("nan")


def rng(values):
    return f"{min(values):.0f}–{max(values):.0f}" if values else "—"


def cell(rs):
    n = len(rs)
    pres = [r["pres"] for r in rs]
    sent = [r["sent"] for r in rs]
    gaps = [r["gaps150"] for r in rs]
    long_ = [r["longest"] for r in rs]
    e2p = [r["e2p"][0] for r in rs if r["e2p"]]
    e2p95 = [r["e2p"][1] for r in rs if r["e2p"]]
    payload = [r["payload_kbps"] for r in rs if r["payload_kbps"]]
    fast = sum(1 for r in rs if any(p == "recovered" for _, p, *_ in (r["transitions"] or [])))
    return (
        f"{mean(pres):.0f} ({rng(pres)}) / {mean(sent):.0f} | {mean(gaps):.1f} | {mean(long_):.0f} | "
        f"{mean(e2p):.0f} / {mean(e2p95):.0f} | {mean(payload):.0f}{' 快档' + str(fast) + '/' + str(n) if fast else ''}"
    )


def main(paths):
    rows = defaultdict(list)
    for path in paths:
        for line in open(path):
            if not line.startswith("{"):
                continue
            r = json.loads(line)
            if "error" in r:
                continue
            name = r["file"]
            arm = "tail" if "-tail" in name else ("replay" if "-replay" in name else "latest")
            shape = (r["shape"] or "").replace(",queue=230", "").replace("queue=230 ", "")
            key = (shape, cap_of(name), seconds_of(name), arm)
            r["pres"] = r["pres"]
            rows[key].append(r)
    print("| 路径 | 臂 | n | 上屏均值 (范围) / 发送 | 空档 ≥150 ms 均值 | 最长空档均值 | 编码→上屏 p50 / p95 | 载荷 kbps |")
    print("|---|---|---:|---|---:|---:|---|---:|")
    for shape, label in LABELS:
        for cap in (None, 1000):
            for secs in (20, 300):
                for arm in ("latest", "replay", "tail"):
                    rs = rows.get((shape, cap, secs, arm))
                    if not rs:
                        continue
                    cond = label + (f"（快档上限 {cap}）" if cap else "") + (f"（{secs} s 长会话）" if secs != 20 else "")
                    print(f"| {cond} | {arm} | {len(rs)} | {cell(rs)} |")


if __name__ == "__main__":
    main(sys.argv[1:])
