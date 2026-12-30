"""A motion-first ladder for the managed H.264 stream, driven by signed delivery reports."""

import argparse
import asyncio
import subprocess
import sys
from collections import deque
from dataclasses import dataclass
from fractions import Fraction
from pathlib import Path

import av
import numpy as np

from quality import RAW


@dataclass(frozen=True)
class Level:
    name: str
    width: int
    height: int
    fps: int
    kbps: int


LEVELS = (
    Level("survival", 320, 180, 5, 85),
    Level("tiny", 480, 270, 15, 190),
    Level("small", 854, 480, 15, 500),
    Level("hd", 1280, 720, 15, 1200),
    Level("q3-30", 2560, 1440, 30, 2400),
    Level("q6-30", 2560, 1440, 30, 4800),
    Level("q12-60", 2560, 1440, 60, 9600),
    Level("q18-60", 2560, 1440, 60, 14400),
)


class Motion:
    """Track queue growth above a rolling floor. Probe upward after a stable interval."""

    def __init__(self, initial=7, *, live=False, reserve=False):
        self.live = live
        self.ramping = False
        self.ceiling = 6 if reserve else 7
        self.current = min(initial, self.ceiling)
        self.window = deque()
        self.floor = deque()
        self.pending = None
        self.last_bad = -10000
        self.last_switch = 0
        self.rate = 0
        self.queue_ms = 0
        self.reports = 0
        self.busy = 0
        self.peak = 0
        self.cooldown = 0

    def report(self, ms, total, age):
        self.reports += 1
        if self.window and (ms < self.window[-1][0] or total < self.window[-1][1]):
            self.window.clear()
            self.floor.clear()
            self.last_bad = self.last_switch = ms
            self.peak = self.busy = 0
            self.ramping = False
            self.pending = None
        if self.window:
            prev_ms, prev_bytes = self.window[-1]
            if total == prev_bytes or ms == prev_ms:
                return
            if ms - self.last_switch > 300:
                self.peak = max(self.peak, (total - prev_bytes) * 8 / (ms - prev_ms))
        self.window.append((ms, total))
        delay = age * 1000
        self.floor.append((ms, delay))
        while self.floor and self.floor[0][0] < ms - 12000:
            self.floor.popleft()
        while len(self.window) > 2 and self.window[1][0] < ms - 180:
            self.window.popleft()
        first, base = self.window[0]
        if ms - first < 120:
            return
        self.queue_ms = max(0, delay - min(x[1] for x in self.floor))
        self.rate = (total - base) * 8 / (ms - first)
        self.busy = self.busy + 1 if self.queue_ms > 90 else 0
        if (self.busy >= 3 or self.queue_ms > 185) and ms - self.last_switch > 400:
            self.last_bad = ms
            safe = self.rate * 0.78
            target = max((i for i, l in enumerate(LEVELS) if l.kbps <= safe), default=0)
            if target < self.current:
                self.pending = target if self.pending is None else min(target, self.pending)

    def choose(self):
        if not self.window:
            return self.current
        now = self.window[-1][0]
        new = self.current
        if self.pending is not None:
            new = self.pending
            self.cooldown = now + 3000
        # An IDR's brief delivery burst can reveal spare capacity.
        elif (
            now - self.last_switch >= 875
            and self.queue_ms < 65
            and new < self.ceiling
            and (
                self.peak >= LEVELS[new + 1].kbps * 1.3
                or (self.live and self.ramping and self.queue_ms < 45 and now - self.last_bad > 900)
                or (now >= self.cooldown and now - self.last_switch > 3600)
            )
        ):
            new += 1
        if new != self.current:
            self.ramping = new > self.current
            self.last_switch = now
            self.current = new
            self.busy = 0
            self.peak = 0
        self.pending = None
        return new


class LiveEncoder:
    """A paced 60 Hz I420 input. A new codec always begins on a clean IDR."""

    def __init__(self):
        self.level = None
        self.codec = None

    def encode(self, raw, index, choice, refresh):
        level = LEVELS[choice]
        if index % (60 // level.fps):
            return None
        if level != self.level:
            self.level = level
            codec = av.CodecContext.create("libx264", "w")
            codec.width, codec.height = level.width, level.height
            codec.pix_fmt = "yuv420p"
            codec.time_base = Fraction(1, 60)
            codec.framerate = Fraction(level.fps, 1)
            codec.thread_count = 3
            codec.bit_rate = level.kbps * 1000
            codec.options = {
                "preset": "ultrafast",
                "tune": "zerolatency",
                "profile": "baseline",
                "x264-params": f"keyint={level.fps}:scenecut=0:bframes=0:repeat-headers=1:vbv-maxrate={level.kbps}:vbv-bufsize={max(1, level.kbps // 6)}",
            }
            codec.open()
            self.codec = codec
        pixels = np.frombuffer(raw, dtype=np.uint8).reshape(2160, 2560)
        pic = av.VideoFrame.from_ndarray(pixels, format="yuv420p")
        if level.width != 2560:
            pic = pic.reformat(width=level.width, height=level.height)
        pic.pts = index
        if refresh:
            pic.pict_type = av.video.frame.PictureType.I
        (packet,) = self.codec.encode(pic)
        return packet.is_keyframe, bytes(packet)


async def stream_raw(endpoint, motion, refresh, worker):
    encoder = LiveEncoder()
    index = 0
    last_idr = -60
    while raw := await asyncio.to_thread(sys.stdin.buffer.read, 2560 * 2160):
        if len(raw) != 2560 * 2160:
            raise ValueError("incomplete I420 frame")
        if worker.done():
            worker.result()
        choice = motion.choose()
        if encoder.level != LEVELS[choice]:
            print("encoder", LEVELS[choice].name, file=sys.stderr)
        request = refresh.is_set() and index - last_idr >= 15
        result = await asyncio.to_thread(encoder.encode, raw, index, choice, request)
        if result:
            key, payload = result
            if key:
                last_idr = index
                refresh.clear()
            await endpoint.send(index, key, payload)
        index += 1


def prepare(source, folder):
    for level in LEVELS[:4]:
        target = folder / (level.name + ".h264")
        if target.exists():
            raise FileExistsError(target)
        step = 60 // level.fps
        vf = f"select=not(mod(n\\,{step})),setpts=N/({level.fps}*TB),scale={level.width}:{level.height}:flags=bicubic"
        subprocess.run(
            [
                "ffmpeg",
                "-nostdin",
                "-loglevel",
                "error",
                "-n",
                "-filter_threads",
                "2",
                *RAW,
                "-i",
                source,
                "-vf",
                vf,
                "-r",
                str(level.fps),
                "-c:v",
                "libx264",
                "-threads",
                "2",
                "-tune",
                "zerolatency",
                "-preset",
                "ultrafast",
                "-profile:v",
                "baseline",
                "-g",
                str(level.fps),
                "-x264-params",
                "repeat-headers=1:scenecut=0:bframes=0",
                "-b:v",
                f"{level.kbps}k",
                "-maxrate",
                f"{level.kbps}k",
                "-bufsize",
                f"{level.kbps // 5}k",
                target,
            ],
            check=True,
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("source", type=Path)
    p.add_argument("folder", type=Path)
    args = p.parse_args()
    prepare(args.source, args.folder)
