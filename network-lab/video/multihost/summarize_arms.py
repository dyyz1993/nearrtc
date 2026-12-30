"""Summarise Latest repair A/B arms produced by ab.sh.

Usage: python -B summarize_arms.py <trials-root> [--baseline <dir>]
Each <trials-root>/<arm>/ holds moving-500-r<num>-latest.json. Prints per-arm means
over seeds, the per-run rows, and the `lab ...` switch line each trial recorded.
"""

import argparse
import json
import re
from itertools import pairwise
from pathlib import Path
from statistics import mean


def load(path):
    d = json.loads(path.read_text())
    src = {int(k): v for k, v in d["source"].items()}
    rx = {i: t for t, i in d["received"]}
    dec = {i: t for t, i in d["stats"][0]["decoded"]}
    pres = [(t, i, dl) for (t, i), (_, _, _, dl) in zip(d["pixels"], d["stats"][0]["quality"])]
    changed = [(t, i) for t, i, dl in pres if i and dl >= 574]
    shown = {i for _, i, _ in pres}
    ev = [(float(t) * 1000, m) for t, m in d["events"] if t >= 0]
    pg = [b[0] - a[0] for a, b in zip(changed, changed[1:])]
    dts = sorted(dec.items(), key=lambda kv: kv[1])
    dgaps = [(b[1] - a[1], a[1], b[1]) for a, b in zip(dts, dts[1:]) if b[1] - a[1] >= 150]
    detect, transit, repair = [], [], []
    for g, t0, t1 in dgaps:
        nacks = [(t, m) for t, m in ev if "nack=" in m and t0 - 200 < t <= t1]
        if not nacks:
            continue
        tn, msg = nacks[0]
        nid = re.match(r".*nack=(\d+)", msg).group(1)
        rp = next((t for t, m in ev if f"replay={nid} " in m and t >= tn), None)
        detect.append(tn - t0)
        if rp is not None:
            transit.append(rp - tn)
            repair.append(t1 - rp)
    lab = [m for _, m in ev if "lab " in m]
    return {
        "seed": d["seed"], "changed": len(changed), "sent": len(src) - 1,
        "forward": round(d["wire"][0] / 20000, 1), "total": round(sum(d["wire"]) / 20000, 1),
        "p200": sum(g >= 200 for g in pg), "p300": sum(g >= 300 for g in pg), "p400": sum(g >= 400 for g in pg),
        "longest": round(max(pg)) if pg else 0, "d150": len(dgaps),
        "nacks": sum("nack=" in m for _, m in ev), "trimmed": sum(1 for i in dec if i not in shown),
        "age_max": round(max(t - i * 1000 / 60 for t, i in changed)) if changed else 0,
        "detect": detect, "transit": transit, "repair": repair, "lab": lab,
        "first_cut": next((round(t - 1450) for t, i in changed if i / 60 >= 1.45), None),
        "second_cut": next((round(t - 5950) for t, i in changed if i / 60 >= 5.95), None),
    }


def agg(rows, key):
    vals = [r[key] for r in rows if r[key] is not None]
    return mean(vals) if vals else float("nan")


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("root", type=Path)
    opts = ap.parse_args()
    arms = {}
    for folder in sorted(p for p in opts.root.iterdir() if p.is_dir()):
        rows = [load(p) for p in sorted(folder.glob("moving-500-r*-latest.json"))]
        if rows:
            arms[folder.name] = sorted(rows, key=lambda r: r["seed"])
    if not arms:
        raise SystemExit("no moving-500-r*-latest.json under <root>/<arm>/")
    order = [a for a in ("base", "predict", "one_id", "check6", "parallel", "combo") if a in arms]
    order += [a for a in arms if a not in order]
    print(f"{'arm':>9} {'runs':>4} {'chg':>6} {'p>=200':>6} {'p>=300':>6} {'p>=400':>6} {'long':>5} {'dec>=150':>8} "
          f"{'nack':>5} {'trim':>5} {'ageMax':>6} {'fwd kb':>6} {'tot kb':>6} {'detect':>7} {'transit':>7} {'repair':>7}")
    for a in order:
        rows = arms[a]
        det = [x for r in rows for x in r["detect"]]
        tr = [x for r in rows for x in r["transit"]]
        rp = [x for r in rows for x in r["repair"]]
        f = lambda v: f"{mean(v):7.0f}" if v else f"{'-':>7}"
        print(f"{a:>9} {len(rows):>4} {agg(rows,'changed'):>6.1f} {agg(rows,'p200'):>6.2f} {agg(rows,'p300'):>6.2f} "
              f"{agg(rows,'p400'):>6.2f} {max(r['longest'] for r in rows):>5} {agg(rows,'d150'):>8.2f} "
              f"{agg(rows,'nacks'):>5.1f} {agg(rows,'trimmed'):>5.1f} {max(r['age_max'] for r in rows):>6} "
              f"{agg(rows,'forward'):>6.1f} {agg(rows,'total'):>6.1f} {f(det)} {f(tr)} {f(rp)}")
    print("\nper run (seed: changed, gaps>=200/300/400, longest, nacks, trimmed, total kbps, cut1/cut2 ms)")
    for a in order:
        print(f"[{a}]")
        for r in arms[a]:
            print(f"  {r['seed']}: {r['changed']:>3}  {r['p200']}/{r['p300']}/{r['p400']}  {r['longest']:>4}  "
                  f"{r['nacks']:>2}  {r['trimmed']:>2}  {r['total']:>6.1f}  {r['first_cut']}/{r['second_cut']}")
    print("\nswitch lines recorded by the workers (should differ only by arm):")
    for a in order:
        lines = sorted({m.strip() for r in arms[a] for m in r["lab"]})
        print(f"  {a:>9}: {lines[:2]}")
