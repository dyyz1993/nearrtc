"""Attribute presentation gaps in settle_bench trial JSONs to their pipeline stage.

For every sent frame the trial JSON carries up to four timestamps on one clock:
source[i] (encode ready), received (arrival at the receiver), stats.decoded
(WebCodecs output) and pixels (presented, with the pixel delta). This script
lists every presentation gap of a changed picture and says what the pipeline was
doing meanwhile: encoder stall, transport stall, decoder stall, or frames that
were decoded but trimmed by the Latest catch-up rule.

Usage: python -B analyze_gaps.py <trials-dir> [--min-gap 150] [--seeds 109 112]
"""

import argparse
import json
from pathlib import Path


def load(path):
    d = json.loads(path.read_text())
    src = {int(k): v for k, v in d["source"].items()}
    rx = {i: t for t, i in d["received"]}
    dec = {i: t for t, i in d["stats"][0]["decoded"]}
    pres = [(t, i, delta) for (t, i), (_, _, _, delta) in zip(d["pixels"], d["stats"][0]["quality"])]
    meta = d["desktop"]
    return {
        "path": path, "d": d, "seed": d["seed"], "mode": meta["variant"],
        "src": src, "rx": rx, "dec": dec, "pres": pres,
        "changed": [(t, i) for t, i, delta in pres if i and delta >= 574],
        "sizes": dict(zip(sorted(src), meta["sizes"])),
        "mask": dict(zip(sorted(src), meta["mask"])),
        "events": d["events"],
        "stats": d["stats"][0],
    }


def stage(table, lo, hi):
    """Frames whose timestamp of this stage falls inside (lo, hi]."""
    return sorted((t, i) for i, t in table.items() if lo < t <= hi)


def events_of(tr):
    """Parse 'rx nack=ID mask=M shards=S' / 'tx replay=ID packets=N' into (t_seconds, kind, id)."""
    import re
    out = []
    for t, msg in tr["events"]:
        m = re.match(r"(rx nack|tx replay)=(\d+)", msg)
        if m:
            out.append((float(t) * 1000, "nack" if m.group(1) == "rx nack" else "replay", int(m.group(2))))
    return out


def report(tr, min_gap):
    src, rx, dec, pres = tr["src"], tr["rx"], tr["dec"], tr["pres"]
    changed = tr["changed"]
    enc_skips = [i for i in range(2, 1200, 2) if i not in src]
    never_rx = [i for i in src if i not in rx]
    never_dec = [i for i in rx if i not in dec]
    shown = {i for _, i, _ in pres}
    trimmed = [i for i in dec if i not in shown]
    ev = events_of(tr)
    print(f"\n=== {tr['path'].name}: seed {tr['seed']} mode {tr['mode']} ===")
    print(f"sent={len(src) - 1} rx={len(rx)} decoded={len(dec)} presented={len(pres)} "
          f"changed={len(changed)} | encoder skips={len(enc_skips)} never-received={len(never_rx)} "
          f"never-decoded={len(never_dec)} decoded-but-not-presented={len(trimmed)} "
          f"(stats.trimmed={tr['stats']['trimmed']}, dropped={tr['stats']['dropped']})")
    print(f"events: nacks={sum(k == 'nack' for _, k, _ in ev)} replays={sum(k == 'replay' for _, k, _ in ev)}"
          f" | encoder skips at source frames {enc_skips}")
    lat = sorted(dec[i] - src[i] for _, i in changed if i in dec and i in src)
    age = sorted(t - i * 1000 / 60 for t, i in changed)
    pct = lambda v, p: v[min(len(v) - 1, int(len(v) * p))]
    if lat:
        print(f"encode->decode ms: p50={pct(lat, .5):.0f} p95={pct(lat, .95):.0f} max={lat[-1]:.0f}"
              f" | picture age at display ms: p50={pct(age, .5):.0f} p95={pct(age, .95):.0f} max={age[-1]:.0f}")
    dts = sorted(dec.items(), key=lambda kv: kv[1])
    dgaps = [(b[1] - a[1], a, b) for a, b in zip(dts, dts[1:]) if b[1] - a[1] >= min_gap]
    explained = 0
    print(f"decoder-output gaps >= {min_gap} ms: {len(dgaps)}")
    for g, a, b in dgaps:
        burst = [i for i, t in dec.items() if b[1] <= t < b[1] + 60]
        # first received frame after the gap and the frames held behind it
        held = sorted((t, i) for i, t in rx.items() if a[1] < t <= b[1] + 5)
        nacks = [(t, i) for t, k, i in ev if k == "nack" and a[1] - 200 < t <= b[1]]
        replays = [(t, i) for t, k, i in ev if k == "replay" and a[1] - 200 < t <= b[1]]
        if nacks:
            explained += 1
            tn, nid = nacks[0]
            rp = next((t for t, i in replays if i == nid), None)
            part = (f"detect {tn - a[1]:.0f} (gap->nack) + transit/reaction {rp - tn if rp else float('nan'):.0f} (nack->replay tx)"
                    f" + repair transit/decode {b[1] - rp if rp else float('nan'):.0f} (replay tx->decode)")
            tag = f"NACK repair for frame {nid*2}: {part}"
        else:
            tag = "NO NACK in window -> not a loss repair"
        print(f"  {a[1]:8.0f}->{b[1]:8.0f} {g:4.0f} ms after frame {a[0]} | rx in gap={len(held)} burst after={len(burst)} | {tag}")
    print(f"  -> {explained}/{len(dgaps)} decode gaps have a NACK in the window")
    pgaps = [(b[0] - a[0], a, b) for a, b in zip(changed, changed[1:]) if b[0] - a[0] >= min_gap]
    policy_only = 0
    print(f"changed-presentation gaps >= {min_gap} ms: {len(pgaps)}")
    for g, a, b in pgaps:
        dec_in = stage(dec, a[0], b[0])
        ids_dec = [i for _, i in dec_in]
        trimmed_in = [i for i in ids_dec if i not in shown]
        pre_in = [i for i in ids_dec if i in shown]
        if not dec_in:
            where = "NO decoder output (upstream stall)"
        elif trimmed_in and not pre_in:
            where = f"{len(trimmed_in)} decoded, ALL trimmed by catch-up"; policy_only += 1
        elif trimmed_in:
            where = f"{len(trimmed_in)} trimmed + {len(pre_in)} presented below pixel threshold"
        else:
            where = f"{len(pre_in)} presented below pixel threshold"
        end = b[1]
        print(f"  {a[0]:8.0f}->{b[0]:8.0f} {g:4.0f} ms at {a[0] / 1000:5.2f}s frames {a[1]}->{b[1]} | {where}"
              f" | ending frame age at display={b[0] - end * 1000 / 60:.0f} ms")
    print(f"  -> {policy_only}/{len(pgaps)} presentation gaps are purely catch-up trimming")
    return {"decode_gaps": len(dgaps), "nack_explained": explained, "presentation_gaps": len(pgaps),
            "policy_only": policy_only, "trimmed": len(trimmed), "enc_skips": len(enc_skips),
            "nacks": sum(k == "nack" for _, k, _ in ev)}


def timeline(tr, lo, hi):
    """Per-frame pipeline timestamps for source frames in [lo, hi]."""
    print(f"\n--- timeline {tr['path'].name}: source frames {lo}..{hi} ---")
    print(f"{'src':>5} {'capture':>8} {'enc_ready':>9} {'rx':>8} {'decoded':>8} {'presented':>9} {'delta':>5} {'age@pres':>8} {'bytes':>6} {'mask':>6}")
    pres = {i: (t, delta) for t, i, delta in tr["pres"]}
    for i in range(lo, hi + 1, 2):
        c = i * 1000 / 60
        e, r, d = tr["src"].get(i), tr["rx"].get(i), tr["dec"].get(i)
        p = pres.get(i)
        f = lambda v: f"{v:8.0f}" if v is not None else f"{'-':>8}"
        age = f"{p[0] - c:8.0f}" if p else f"{'-':>8}"
        delta = f"{p[1]:5d}" if p else f"{'-':>5}"
        print(f"{i:>5} {c:8.0f} {f(e):>9} {f(r)} {f(d)} {f(p[0]) if p else f'{chr(45):>9}'} {delta} {age} "
              f"{tr['sizes'].get(i, 0):>6} {tr['mask'].get(i, 0):>6.3f}")
    ev = [e for e in events_of(tr) if lo * 1000 / 60 - 300 <= e[0] <= hi * 1000 / 60 + 600]
    for t, k, i in ev:
        print(f"      event {t:8.0f} ms  {k} frame {i*2}")


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("folder", type=Path)
    ap.add_argument("--min-gap", type=int, default=150)
    ap.add_argument("--seeds", type=int, nargs="*")
    ap.add_argument("--modes", nargs="*", default=["latest", "replay"])
    ap.add_argument("--frames", type=int, nargs=2, metavar=("LO", "HI"),
                    help="dump the per-frame timeline for this source-frame range instead of gaps")
    opts = ap.parse_args()
    if opts.frames:
        for path in sorted(opts.folder.glob("moving-500-r*-*.json")):
            tr = load(path)
            if tr["mode"] in opts.modes and (not opts.seeds or tr["seed"] in opts.seeds):
                timeline(tr, *opts.frames)
        raise SystemExit(0)
    rows = []
    for path in sorted(opts.folder.glob("moving-500-r*-*.json")):
        tr = load(path)
        if tr["mode"] not in opts.modes or (opts.seeds and tr["seed"] not in opts.seeds):
            continue
        rows.append((tr["seed"], tr["mode"], path.stem, report(tr, opts.min_gap)))
    print("\n=== summary ===")
    print(f"{'seed':>5} {'mode':>7} {'nacks':>6} {'dec gaps':>9} {'nack-explained':>14} {'pres gaps':>10} {'policy-only':>12} {'trimmed':>8} {'enc skips':>9}  trial")
    # Several trials can share a seed and mode (shaped paths); the stem keeps the order total.
    for seed, mode, stem, r in sorted(rows, key=lambda row: row[:3]):
        print(f"{seed:>5} {mode:>7} {r['nacks']:>6} {r['decode_gaps']:>9} {r['nack_explained']:>14} "
              f"{r['presentation_gaps']:>10} {r['policy_only']:>12} {r['trimmed']:>8} {r['enc_skips']:>9}  {stem}")
