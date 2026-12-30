"""Timestamp every decoded picture of a viewer's H.264 output (stdin) and summarise the gaps.

    python -B resumption.py viewer DIR --local 0.0.0.0:45781 |
      python -B frame_clock.py --out frames.txt > summary.json

Used where the two-host bench does not apply: the resumption CLI under a
network change (P3). Each decoded picture is stamped with the viewer's
monotonic clock in ms; the summary lists the longest presentation gap and the
count of gaps at or above 150 / 200 / 300 ms, plus every gap of 150 ms or
more with its start and length so a switch can be lined up with it.
"""

import argparse
import asyncio
import json
import sys
import time

import av


def summary(stamps, min_gap=150, origin=0.0):
    gaps = [(b - a, a, b) for a, b in zip(stamps, stamps[1:]) if b - a >= min_gap]
    return {
        # CLOCK_MONOTONIC is system-wide on Linux, so a driver on the same
        # machine can line its own event stamps up against these.
        "origin_ms": round(origin * 1000),
        "frames": len(stamps),
        "first_ms": round(stamps[0]) if stamps else None,
        "last_ms": round(stamps[-1]) if stamps else None,
        "longest_ms": round(max((b - a for a, b in zip(stamps, stamps[1:])), default=0)),
        "gaps150": sum(1 for g, _, _ in gaps if g >= 150),
        "gaps200": sum(1 for g, _, _ in gaps if g >= 200),
        "gaps300": sum(1 for g, _, _ in gaps if g >= 300),
        "gaps": [[round(a), round(g)] for g, a, _ in gaps],
    }


async def run(out, min_gap):
    decoder = av.CodecContext.create("h264", "r")
    stamps = []
    loop = asyncio.get_running_loop()
    origin = time.monotonic()
    # Written as frames arrive so a driver can see the stream flow; the
    # summary is rewritten every two seconds, so a group kill of the pipeline
    # still leaves one behind.
    last = 0.0
    with open(out, "w") as handle, open(out + ".summary", "w") as summary_file:
        while data := await loop.run_in_executor(None, sys.stdin.buffer.read, 4096):
            for packet in decoder.parse(data):
                for _ in decoder.decode(packet):
                    stamps.append((time.monotonic() - origin) * 1000)
                    handle.write(f"{stamps[-1]:.1f}\n")
                    handle.flush()
                    if stamps[-1] / 1000 - last >= 2:
                        last = stamps[-1] / 1000
                        summary_file.seek(0)
                        summary_file.truncate()
                        summary_file.write(json.dumps(summary(stamps, min_gap, origin)))
                        summary_file.flush()
    result = json.dumps(summary(stamps, min_gap, origin))
    print(result, flush=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--out", required=True, help="one monotonic ms per decoded picture")
    p.add_argument("--min-gap", type=int, default=150)
    args = p.parse_args()
    asyncio.run(run(args.out, args.min_gap))


if __name__ == "__main__":
    main()
