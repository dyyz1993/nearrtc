"""Closed-loop packet simulation. Requires a trusted TailRemote checkout, C compiler and Cargo."""

import argparse
import ctypes as ct
import json
import math
import random
import struct
import subprocess
import tempfile
from collections import deque
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
REV = "aeb64bb4d9c464598ba08d858b5579ca5a609117"
SIZE = 1200
BITS = SIZE * 8
FEEDBACK = 50_000
TICK = 10_000
MIN, MAX = 300_000, 25_000_000
# RTT (ms), piecewise Mbit/s (six seconds each), independent loss probability.
SCENARIOS = {
    "lan": (10, [24, 24, 24], 0),
    "wan": (240, [16, 16, 16], 0),
    "step": (80, [18, 5, 18], 0),
    "step_long": (240, [18, 5, 18], 0),
    "uplink": (80, [3, 3, 3], 0),
    "loss": (120, [12, 12, 12], 0.02),
    "heavy_loss": (200, [16, 16, 16], 0.20),
    "variable": (160, [8, 21, 7, 12, 4, 15], 0),
}


def build(tail, tmp):
    if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=tail, text=True).strip() != REV:
        raise ValueError(f"expected TailRemote {REV}")
    if subprocess.check_output(["git", "status", "--porcelain", "--", "tailrtc"], cwd=tail):
        raise ValueError("benchmark requires clean TailRemote sources")
    src = tail / "tailrtc/src"
    lib = tmp / "libreference.so"
    subprocess.run(
        [
            "cc",
            "-std=gnu11",
            "-O2",
            "-shared",
            "-fPIC",
            "-I",
            src,
            "-I",
            tail / "tailrtc/include",
            src / "bwe.c",
            Path(__file__).with_name("tailrtc_adapter.c"),
            "-lm",
            "-o",
            lib,
        ],
        check=True,
    )
    ref = ct.CDLL(str(lib))
    ref.start.argtypes = [ct.c_uint32] * 3
    ref.start.restype = ct.c_uint32
    ref.sent.argtypes = [ct.c_uint16, ct.c_int64, ct.c_uint16]
    ref.sent.restype = None
    ref.feedback.argtypes = [ct.c_int64, ct.c_uint32, ct.c_char_p, ct.c_size_t]
    ref.feedback.restype = ct.c_uint32
    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--release",
            "--example",
            "rate",
            "-p",
            "nearrtc-scheduler",
            "--target-dir",
            tmp,
        ],
        cwd=ROOT / "crates",
        check=True,
    )
    return ref, tmp / "release/examples/rate"


def twcc(group, counter):
    # RTCP transport-wide feedback. Two-bit vectors, signed 250 us deltas.
    ref = group[0][2] // 64000
    previous = ref * 256
    chunks, deltas = bytearray(), bytearray()
    for base in range(0, len(group), 7):
        word = 0xC000
        for i, (_, _, arrival, lost) in enumerate(group[base : base + 7]):
            if not lost:
                word |= 2 << (12 - 2 * i)
                deltas.extend(struct.pack(">h", arrival // 250 - previous))
                previous = arrival // 250
        chunks.extend(struct.pack(">H", word))
    body = (
        struct.pack(">IIHHI", 1, 2, group[0][0] & 65535, len(group), (ref << 8) | (counter & 255))
        + chunks
        + deltas
    )
    body += bytes(-len(body) % 4)
    return struct.pack(">BBH", 0x8F, 205, len(body) // 4) + body


def run(profile, initial, ref=None, rust=None, seed=1, interval=FEEDBACK):
    rtt_ms, capacities, loss = profile
    half = rtt_ms * 500
    duration = len(capacities) * 6_000_000
    pending = deque()
    group = []
    queue = []
    rate = initial
    rng = random.Random(seed)
    credit = finish = lost_count = late = seq = 0
    for now in range(0, duration, TICK):
        if now % interval == 0:
            while pending and pending[0][2] + half <= now:
                group.append(pending.popleft())
            # Loss only becomes observable once a subsequent packet arrives.
            end = len(group)
            while end and group[end - 1][3]:
                end -= 1
            if end:
                report, group = group[:end], group[end:]
                delays = [a - s for _, s, a, lost in report if not lost]
                rtt = half + delays[-1]
                if ref:
                    packet = twcc(report, now // interval)
                    rate = ref.feedback(now, rtt, packet, len(packet))
                else:
                    n = len(delays)
                    print(
                        now,
                        interval,
                        rtt,
                        n * SIZE,
                        n,
                        len(report) - n,
                        min(delays),
                        file=rust.stdin,
                        flush=True,
                    )
                    rate = int(rust.stdout.readline())
                if not MIN <= rate <= MAX:
                    raise ValueError(f"invalid feedback result {rate}")
        # Paced packets, with fractional packet credit carried between ticks.
        period = BITS * 1e6 / rate
        offset = (1 - credit) * period
        while offset <= TICK:
            send = now + round(offset)
            if ref:
                ref.sent(seq, send, SIZE)
            # Infinite FIFO with piecewise constant service, in bits/us.
            start = max(send, finish)
            phase = min(int(start // 6_000_000), len(capacities) - 1)
            boundary = (phase + 1) * 6_000_000
            finish = start + BITS / capacities[phase]
            if finish > boundary and phase + 1 < len(capacities):
                finish = boundary + (finish - boundary) * capacities[phase] / capacities[phase + 1]
            arrival = round((finish + half) / 250) * 250
            lost = rng.random() < loss
            pending.append((seq, send, arrival, lost))
            seq += 1
            lost_count += lost
            if not lost:
                queue.append(arrival - send - half)
                late += queue[-1] > 50_000
            offset += period
        credit = 1 - (offset - TICK) / period

    queue.sort()
    return {
        "sent": seq,
        "lost": lost_count,
        "late": late,
        "timely_mbps": round((len(queue) - late) * BITS / duration, 3),
        "miss_pct": round(100 * (late + lost_count) / seq, 3),
        "excess_p95_ms": queue[math.ceil(len(queue) * 0.95) - 1] / 1000,
        "excess_p99_ms": queue[math.ceil(len(queue) * 0.99) - 1] / 1000,
    }


def experiments(extra):
    for name, profile in SCENARIOS.items():
        yield name, profile, 1, FEEDBACK
    rng = random.Random(914)
    for index in range(extra):
        rtt = rng.choice([30, 70, 150, 210, 290])
        capacities = [rng.randint(3, 25) for _ in range(3)]
        loss = rng.choice([0, 0.01, 0.03, 0.10, 0.20])
        interval = rng.choice([30_000, 60_000, 100_000])
        yield f"extra{index}", (rtt, capacities, loss), 100 + index, interval


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tailremote", type=Path)
    parser.add_argument("--extra", type=int, default=0, help="additional seeded variable links")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        ref, driver = build(args.tailremote.resolve(), Path(tmp))
        for name, profile, seed, interval in experiments(args.extra):
            initial = ref.start(MIN, MAX, profile[0] * 1000)
            baseline = run(profile, initial, ref=ref, seed=seed, interval=interval)
            with subprocess.Popen(
                [driver, str(MIN), str(initial), str(MAX)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
            ) as rust:
                candidate = run(profile, initial, rust=rust, seed=seed, interval=interval)
            if rust.returncode:
                raise RuntimeError("NearRTC driver failed")
            print(
                json.dumps(
                    {
                        "scenario": name,
                        "rtt_ms": profile[0],
                        "capacities_mbps": profile[1],
                        "loss": profile[2],
                        "seed": seed,
                        "interval_us": interval,
                        "tailrtc": baseline,
                        "nearrtc": candidate,
                    }
                )
            )


if __name__ == "__main__":
    main()
