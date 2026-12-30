"""Replay one encoded 60 Hz H.264 trace through two feedback-controlled pacers.

The clock, bottleneck, decoder readiness and display ticks are simulated.
The H.264 bytes, decode and output pixels are real. No packet erasures here:
measure the effect of pacing alone, without codec or retransmission differences.
"""

import argparse
import json
import math
import subprocess
import sys
import tempfile
from collections import deque
from contextlib import ExitStack
from fractions import Fraction
from pathlib import Path

import av

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from compare_rates import FEEDBACK, MAX, MIN, SIZE, build, twcc

FPS = 60
SECOND = 1_000_000
HALF = 120_000
PLAYOUT = HALF + 48_000
LINKS = {"steady": [16, 16, 16], "dip": [18, 8, 18], "roomy": [25, 25, 25]}


def arrival(start, bits, capacities):
    # Two transitions at t=7s and 14s. Capacities in bits per microsecond.
    for end, rate in zip((7 * SECOND, 14 * SECOND, math.inf), capacities, strict=True):
        if start >= end:
            continue
        if start + bits / rate <= end:
            return start + bits / rate
        bits -= (end - start) * rate
        start = end


def schedule(sizes, capacities, initial, ref=None, rust=None, fallback=None):
    pending = deque()
    signals = deque()
    low_until = 0
    low = []
    total = 0
    rate = initial
    send = finish = seq = 0
    feedback = FEEDBACK
    ready = []
    for i, size in enumerate(sizes):
        pts = i * SECOND / FPS
        send = max(send, pts)
        if fallback and i % FPS == 0:
            # At each IDR use only feedback available at capture time.
            # The pacer may already be processing a backlog in the future.
            while signals and signals[0] <= pts:
                low_until = signals.popleft() + 3 * SECOND
            if pts < low_until:
                low.append(i // FPS)
        if low and low[-1] == i // FPS:
            size = fallback[i]
        total += size
        while size:
            while feedback <= send:
                report = []
                received = 0
                while pending and pending[0][2] + HALF <= feedback:
                    number, stamp, recv, length = pending.popleft()
                    report.append((number, stamp, recv, False))
                    received += length
                if report:
                    delays = [p[2] - p[1] for p in report]
                    if fallback and min(delays) > HALF + 25_000:
                        signals.append(feedback)
                    rtt = HALF + delays[-1]
                    if ref:
                        packet = twcc(report, feedback // FEEDBACK)
                        rate = ref.feedback(feedback, rtt, packet, len(packet))
                    else:
                        print(
                            feedback,
                            FEEDBACK,
                            rtt,
                            received,
                            len(report),
                            0,
                            min(delays),
                            file=rust.stdin,
                            flush=True,
                        )
                        rate = int(rust.stdout.readline())
                    if not MIN <= rate <= MAX:
                        raise ValueError(f"invalid target {rate}")
                feedback += FEEDBACK
            length = min(size, SIZE)
            if ref:
                ref.sent(seq, round(send), length)
            finish = arrival(max(send, finish), length * 8, capacities)
            recv = round((finish + HALF) / 250) * 250
            pending.append((seq, round(send), recv, length))
            seq += 1
            size -= length
            # Equal pacer headroom for video bursts. No future feedback.
            send += length * 8 * SECOND / min(MAX, 1.5 * rate)
        ready.append(recv)
    return ready, low, total


def display(ready):
    # Never present a future frame early just because its packets are ready.
    # Sample the newest due, complete frame on a fixed 60 Hz display clock.
    # Preserve holds including startup stalls and report unseen tail frames.
    selected = []
    ages = []
    index = -1
    for tick in range(len(ready)):
        now = tick * SECOND / FPS + PLAYOUT
        while index < tick and ready[index + 1] <= now:
            index += 1
        selected.append(index)
        if index >= 0:
            ages.append(now - index * SECOND / FPS)
    unique = len(set(selected) - {-1})
    return selected, {
        "unique": unique,
        "missing": len(ready) - unique,
        "blank": selected.count(-1),
        "unseen_tail": len(ready) - 1 - index,
        "age_p95_ms": round(sorted(ages)[math.ceil(len(ages) * 0.95) - 1] / 1000, 2),
        "finish_lag_ms": round((ready[-1] - (len(ready) - 1) * SECOND / FPS) / 1000, 2),
    }


def pictures(stack, source, fallback, low):
    inputs = [source, fallback] if fallback else [source]
    streams = []
    for filename in inputs:
        src = stack.enter_context(av.open(str(filename)))
        video = src.streams.video[0]
        video.codec_context.thread_count = 2
        video.codec_context.thread_type = "SLICE"
        streams.append(p for p in src.demux(video) if p.size)
    for i, packets in enumerate(zip(*streams, strict=True)):
        packet = packets[int(i // FPS in low)]
        (frame,) = packet.decode()
        yield frame


def render(source, selected, path, fallback=None, low=(), record_mbps=None):
    # Write real decoded pixels, never rewrite frame IDs or the barcode.
    with ExitStack() as stack, av.open(str(path), "w") as dest:
        frames = pictures(stack, source, fallback, low)
        first = next(frames)
        track = dest.add_stream("libx264", rate=FPS)
        codec = track.codec_context
        codec.width, codec.height = first.width, first.height
        codec.pix_fmt = "yuv420p"
        codec.thread_count = 2
        codec.options = {"preset": "ultrafast", "crf": "12", "tune": "zerolatency"}
        if record_mbps:
            codec.bit_rate = record_mbps * 1_000_000
            codec.options = {"preset": "ultrafast", "tune": "zerolatency"}
        frame = av.VideoFrame(codec.width, codec.height, "yuv420p")
        for j, plane in enumerate(frame.planes):
            plane.update(bytes([128 if j else 16]) * plane.buffer_size)
        current = -1
        for tick, index in enumerate(selected):
            while current < index:
                frame = first if current < 0 else next(frames)
                current += 1
            frame.time_base = Fraction(1, FPS)
            frame.pts = tick
            for packet in track.encode(frame):
                dest.mux(packet)
        for packet in track.encode():
            dest.mux(packet)


def inspect_clip(path, ladder):
    with av.open(str(path)) as container:
        video = container.streams.video[0]
        if video.average_rate != FPS or video.name != "h264" or video.codec_context.has_b_frames:
            raise ValueError("requires H.264 at 60 fps without B-frames")
        sizes = []
        for packet in container.demux(video):
            if packet.size:
                if ladder and len(sizes) % FPS == 0 and not packet.is_keyframe:
                    raise ValueError("switching requires aligned one-second IDRs")
                sizes.append(packet.size)
        if len(sizes) != 1320:
            raise ValueError("expected one 22s cycle, one access unit per source frame")
        return sizes, (video.codec_context.width, video.codec_context.height)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tailremote", type=Path)
    parser.add_argument("video", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--render", choices=LINKS, nargs="+", default=[])
    parser.add_argument("--fallback", type=Path, help="lower bitrate encode of the same frames")
    args = parser.parse_args()
    sizes, dimensions = inspect_clip(args.video, args.fallback)
    fallback = None
    if args.fallback:
        fallback, other = inspect_clip(args.fallback, True)
        if dimensions != other or sum(fallback) >= sum(sizes):
            parser.error("fallback must match dimensions and use fewer bytes")
    args.output.mkdir(exist_ok=False)
    with tempfile.TemporaryDirectory() as tmp:
        ref, driver = build(args.tailremote.resolve(), Path(tmp))
        for name, capacities in LINKS.items():
            initial = ref.start(MIN, MAX, HALF * 2)
            with subprocess.Popen(
                [driver, str(MIN), str(initial), str(MAX)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
            ) as rust:
                traces = {
                    "tailrtc": schedule(sizes, capacities, initial, ref=ref, fallback=fallback),
                    "nearrtc": schedule(sizes, capacities, initial, rust=rust, fallback=fallback),
                }
            if rust.returncode:
                raise RuntimeError("rate driver failed")
            for tool, (trace, low, total) in traces.items():
                selected, stats = display(trace)
                stats.update(fallback_seconds=low, payload_bytes=total)
                label = f"{name}-{tool}"
                print(label, stats, flush=True)
                (args.output / f"{label}.json").write_text(
                    json.dumps({"stats": stats, "ready_us": trace, "displayed": selected})
                )
                if name in args.render:
                    render(args.video, selected, args.output / f"{label}.mkv", args.fallback, low)


if __name__ == "__main__":
    main()
