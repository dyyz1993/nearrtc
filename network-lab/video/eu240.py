"""Paired, simulated 240.7 ms WAN replay. See EU240.md for scope and assumptions."""

import argparse
import csv
import json
import math
import random
import subprocess
import sys
import tempfile
from collections import deque
from dataclasses import dataclass
from pathlib import Path

import av
import zfec

from replay import FEEDBACK, FPS, MAX, MIN, SECOND, build, render, twcc
from score import REV

HALF = 120_350
DURATION = 32
COUNT = FPS * DURATION


@dataclass(frozen=True)
class Profile:
    loss: float
    jitter_us: int
    parity: int
    mbps: int = 25
    pooled: bool = False


PROFILES = {
    "clean": Profile(0, 0, 0),
    "protected": Profile(0, 0, 3),
    "jitter": Profile(0, 5000, 3),
    "loss1": Profile(0.01, 5000, 3),
    "loss3": Profile(0.03, 5000, 3),
    "narrow3": Profile(0.03, 5000, 3, mbps=16),
    "jitter10_loss3": Profile(0.03, 10000, 3),
    "unprotected1": Profile(0.01, 5000, 0),
    "pooled3": Profile(0.03, 5000, 3, pooled=True),
}


def recover(data, parity, transmit, pooled=False):
    # Shard one access unit into equal symbols. Each group carries its own parity.
    count = math.ceil(len(data) / 1160)
    width = math.ceil(len(data) / count)
    padded = data.ljust(width * count, b"\0")
    complete = True
    ready = 0
    # Pool up to four groups of the same frame. Keep the number and
    # size of datagrams identical, including the final short group.
    group = 48 if pooled else 12
    for start in range(0, count, group):
        k = min(group, count - start)
        repairs = parity * math.ceil(k / 12)
        pieces = [padded[i * width : (i + 1) * width] for i in range(start, start + k)]
        coded = zfec.Encoder(k, k + repairs).encode(pieces) if repairs else pieces
        kept = []
        for idx, shard in enumerate(coded):
            at = transmit(len(shard) + 40)
            if at is not None and len(kept) < k:
                kept.append((idx, shard))
                ready = max(at, ready)
        if len(kept) < k:
            complete = False
        elif kept[-1][0] >= k:
            indices, received = zip(*kept, strict=True)
            if zfec.Decoder(k, k + repairs).decode(received, indices) != pieces:
                raise ValueError("repaired data differs from original")
    return ready if complete else None


class Link:
    def __init__(self, profile, seed, rate, ref=None, rust=None):
        self.profile, self.ref, self.rust = profile, ref, rust
        self.loss = random.Random(seed)
        self.jitter = random.Random(seed + 1000000)
        self.rate = rate
        self.send = self.finish = self.seq = self.last = 0
        self.dropped = self.wire = self.offset = 0
        self.feedback = FEEDBACK
        self.pending = deque()
        self.gaps = []

    def update(self):
        report = []
        received = 0
        # A missing packet is observable only after a later arrival.
        while self.pending and self.pending[0][2] + HALF <= self.feedback:
            seq, stamp, recv, lost, length = self.pending.popleft()
            self.gaps.append((seq, stamp, recv, lost))
            if not lost:
                report.extend(self.gaps)
                self.gaps.clear()
                received += length
        if not report:
            return
        delays = [a - s for _, s, a, lost in report if not lost]
        rtt = HALF + delays[-1]
        if self.ref:
            packet = twcc(report, self.feedback // FEEDBACK)
            self.rate = self.ref.feedback(self.feedback, rtt, packet, len(packet))
        else:
            print(
                self.feedback,
                FEEDBACK,
                rtt,
                received,
                len(delays),
                len(report) - len(delays),
                min(delays),
                file=self.rust.stdin,
                flush=True,
            )
            self.rate = int(self.rust.stdout.readline())
        if not MIN <= self.rate <= MAX:
            raise ValueError(f"invalid rate {self.rate}")

    def transmit(self, size):
        while self.feedback <= self.send:
            self.update()
            self.feedback += FEEDBACK
        if self.ref:
            self.ref.sent(self.seq, round(self.send), size)
        self.finish = max(self.finish, self.send) + size * 8 / self.profile.mbps
        lost = self.loss.random() < self.profile.loss
        arrival = round((self.finish + HALF + self.offset) / 250) * 250
        # FIFO preserves order for TWCC, even when the jitter offset changes.
        arrival = max(self.last, arrival)
        self.last = arrival
        self.pending.append((self.seq, round(self.send), arrival, lost, size))
        self.wire += size
        self.dropped += int(lost)
        self.seq += 1
        self.send += size * 8 * SECOND / min(MAX, self.rate * 1.5)
        return None if lost else arrival

    def stream(self, frames):
        usable = False
        failed = 0
        ready = []
        for i, (key, data) in enumerate(frames):
            self.send = max(self.send, i * SECOND / FPS)
            self.offset = self.jitter.uniform(-1, 1) * self.profile.jitter_us
            end = recover(data, self.profile.parity, self.transmit, self.profile.pooled)
            failed += int(end is None)
            usable = end is not None and (key or usable)
            ready.append(end if usable else None)
        return ready, failed


def playout(ready):
    selected, ages = [], []
    current = -1
    next_frame = 0
    for i in range(len(ready)):
        now = i * SECOND / FPS + HALF + 48_000
        while next_frame <= i:
            end = ready[next_frame]
            if end is not None:
                if end > now:
                    break
                current = next_frame
            next_frame += 1
        selected.append(current)
        if current >= 0:
            ages.append((now - current * SECOND / FPS) / 1000)
    if not ages:
        raise ValueError("no decodable frames in entire session")
    return selected, round(sorted(ages)[math.ceil(0.95 * len(ages)) - 1], 2)


def load_clip(video, barcode):
    frames, readings = [], []
    hint = None
    with av.open(str(video)) as src:
        v = src.streams.video[0]
        c = v.codec_context
        if (v.name, c.width, c.height, v.average_rate, c.has_b_frames) != (
            "hevc",
            2560,
            1440,
            FPS,
            False,
        ):
            raise ValueError("expected low-delay HEVC 2560x1440 at 60 Hz")
        c.thread_count = 3
        c.thread_type = "SLICE"
        for p in src.demux(v):
            if not p.size:
                continue
            frames.append((p.is_keyframe, bytes(p)))
            (frame,) = p.decode()
            rgb = frame.reformat(width=960, height=540, format="rgb24").to_ndarray()
            hit = barcode.decode_frame(rgb.tobytes(), 960, 540, hint)
            if hit is None or hit.frame_id != len(readings):
                raise ValueError(f"missing/non-contiguous source barcode at {len(readings)}")
            hint = hit.row_y, hit.x0, hit.x1
            readings.append(hit)
    if len(frames) != COUNT or any(key != (i % FPS == 0) for i, (key, _) in enumerate(frames)):
        raise ValueError("expected 32 seconds with closed one-second GOPs")
    return frames, readings


def measure(analyzer, readings, selected):
    samples = [
        analyzer.DecodedSample(t / FPS, 1 / FPS, readings[index])
        for t, index in enumerate(selected)
        if index >= 0
    ]
    return analyzer._summarize_segments([samples], FPS)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("tailremote", type=Path)
    ap.add_argument("benchmark", type=Path)
    ap.add_argument("video", type=Path)
    ap.add_argument("output", type=Path)
    ap.add_argument("--seeds", type=int, default=10)
    ap.add_argument("--first-seed", type=int, default=11)
    ap.add_argument("--cases", nargs="+", choices=PROFILES, default=list(PROFILES))
    ap.add_argument("--render", nargs="+", choices=PROFILES, default=[])
    args = ap.parse_args()
    rev = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=args.benchmark, text=True)
    if rev.strip() != REV or args.seeds < 1 or args.first_seed < 1:
        ap.error(f"expected rd-bench {REV} and at least one seed")
    sys.path.insert(0, str(args.benchmark.resolve()))
    from rd_bench import analyzer, barcode

    frames, readings = load_clip(args.video, barcode)
    args.output.mkdir(exist_ok=False)
    with tempfile.TemporaryDirectory() as tmp, (args.output / "metrics.csv").open("x") as out:
        ref, driver = build(args.tailremote.resolve(), Path(tmp))
        writer = None
        for name in args.cases:
            profile = PROFILES[name]
            count = args.seeds if profile.jitter_us else 1
            for seed in range(args.first_seed, args.first_seed + count):
                rate = ref.start(MIN, MAX, HALF * 2)
                cmd = [driver, str(MIN), str(rate), str(MAX)]
                pipes = {"stdin": subprocess.PIPE, "stdout": subprocess.PIPE, "text": True}
                with (
                    subprocess.Popen(cmd, **pipes) as original,
                    subprocess.Popen([*cmd, "--burst-video"], **pipes) as rust,
                ):
                    links = {
                        "tailrtc": Link(profile, seed, rate, ref=ref),
                        "default": Link(profile, seed, rate, rust=original),
                        "nearrtc": Link(profile, seed, rate, rust=rust),
                    }
                    for tool, link in links.items():
                        ready, failed = link.stream(frames)
                        selected, age = playout(ready)
                        label = f"{name}-{seed}-{tool}"
                        row = dict(
                            case=name,
                            seed=seed,
                            controller=tool,
                            **measure(analyzer, readings, selected),
                            full_fps=round(len(set(selected) - {-1}) / DURATION, 2),
                            age_p95_ms=age,
                            blank=selected.count(-1),
                            broken_frames=failed,
                            packets=link.seq,
                            losses=link.dropped,
                            wire_bytes=link.wire,
                            last_arrival_ms=link.last / 1000,
                        )
                        if writer is None:
                            writer = csv.DictWriter(out, fieldnames=list(row), lineterminator="\n")
                            writer.writeheader()
                        writer.writerow(row)
                        out.flush()
                        print(label, row["full_fps"], age, failed, flush=True)
                        (args.output / f"{label}.json").write_text(
                            json.dumps({"row": row, "selected": selected, "ready": ready})
                        )
                    if len({(l.seq, l.dropped, l.wire) for l in links.values()}) != 1:
                        raise ValueError("mismatched loss traces")
                if rust.returncode or original.returncode:
                    raise RuntimeError("rate driver failed")
    for name in args.render:
        for tool in ("tailrtc", "nearrtc"):
            label = f"{name}-{args.first_seed}-{tool}"
            trace = json.loads((args.output / f"{label}.json").read_text())
            movie = args.output / f"{label}.mp4"
            render(args.video, trace["selected"], movie, record_mbps=40)
            result = (args.output / f"{label}.rd.json").resolve()
            subprocess.run(
                [
                    sys.executable,
                    "-B",
                    "-m",
                    "rd_bench",
                    "analyze",
                    movie.resolve(),
                    "--tool",
                    label,
                    "--network",
                    "simulated-eu240",
                    "--source-fps",
                    "60",
                    "--out",
                    result,
                ],
                cwd=args.benchmark,
                check=True,
                stdout=subprocess.DEVNULL,
            )
            measured = json.loads(result.read_text())
            if measured["total_video_frames"] != COUNT or any(
                trace["row"][k] != measured["overall"][k]
                for k in ("unique_frames", "decoded_frames", "freeze_count")
            ):
                raise ValueError(f"pixel check failed for {label}")
            print(label, measured["overall"], flush=True)


if __name__ == "__main__":
    main()
