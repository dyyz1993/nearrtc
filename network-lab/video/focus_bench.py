"""Exercise the desktop prefilter in the existing UDP, TURN and Chromium harness."""

import argparse
import asyncio
import base64
import hashlib
import tempfile
import time
from pathlib import Path

import numpy as np

from focus import DesktopEncoder
from qhd import trial


class DesktopTrial:
    def __init__(self, source, output, kbps, mode, long_gop, library=None):
        self.source = source
        self.output = output
        self.tail = library is not None
        if self.tail:
            from focus_tail import TailEncoder

            self.encoder = TailEncoder(library, kbps, mode == "mosaic")
        else:
            self.encoder = DesktopEncoder(
                kbps, mosaic=mode == "mosaic", mark=True, long_gop=long_gop
            )
        self.info = {
            "encoder": "TailRemote sw_x264" if self.tail else "PyAV x264",
            "long_gop": long_gop,
            "target": kbps,
            "mode": mode,
            "block": self.encoder.block,
            "times": [],
            "mask": [],
            "sizes": [],
            "captures": {},
            "rx": [],
        }
        self.stream = bytearray()

    def open(self):
        self.frames = np.memmap(self.source, mode="r", dtype=np.uint8, shape=(240, 3240, 3840))
        self.info["input_signature"] = hashlib.sha256(self.frames[::30].tobytes()).hexdigest()

    def encode(self, index, refresh):
        start = time.monotonic()
        key, payload = self.encoder.encode(self.frames[index // 2], index // 2, refresh)
        self.info["times"].append(round((time.monotonic() - start) * 1000, 3))
        self.info["mask"].append(round(self.encoder.filter.fraction, 4))
        self.info["sizes"].append(len(payload))
        if self.tail:
            self.stream.extend(payload)
        return key, payload

    def received(self, index, payload):
        self.info["rx"].append(index)
        self.stream.extend(payload)

    async def save(self, page):
        captures = await page.evaluate("window.desktopPNGs()")
        for slot, index, png in captures:
            self.info["captures"][slot] = index
            self.output.with_suffix(f".{slot}.png").write_bytes(base64.b64decode(png))
        self.output.with_suffix(".tx.h264" if self.tail else ".h264").write_bytes(self.stream)

    def details(self):
        return self.info


async def measure(opts, library):
    opts.folder.mkdir(exist_ok=True, parents=True)
    for n in range(opts.start, opts.start + opts.rounds):
        for rate in opts.rates:
            for mode in ["direct", "mosaic"] if n % 2 else ["mosaic", "direct"]:
                target = opts.folder / f"r{n}-{rate}-{mode}.json"
                if target.exists():
                    raise FileExistsError(target)
                desktop = DesktopTrial(
                    opts.source, target, rate * 3 // 4, mode, opts.long_gop, library
                )
                args = argparse.Namespace(
                    desktop=desktop,
                    adaptive=False,
                    follow=None,
                    reserve=False,
                    live=None,
                    capacity=rate / 1000,
                    mbps=rate / 1000,
                    view="paced",
                    network="clean",
                    seed=n,
                    seconds=8,
                    fps=30,
                    protect=False,
                    rapid=False,
                    probe=False,
                    case="steady",
                    tailremote=opts.tailremote,
                )
                print(time.strftime("%H:%M:%S"), target.name, flush=True)
                try:
                    await trial(args, opts.folder, "tail" if library else "near", target)
                finally:
                    if library:
                        desktop.encoder.close()
                print(
                    "screens",
                    desktop.info["captures"],
                    "p95",
                    np.percentile(desktop.info["times"], 95),
                    flush=True,
                )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("tailremote", type=Path)
    p.add_argument("source", type=Path)
    p.add_argument("folder", type=Path)
    p.add_argument("--rounds", type=int, default=3)
    p.add_argument("--start", type=int, default=1)
    p.add_argument("--long-gop", action="store_true")
    p.add_argument("--rates", nargs="+", type=int, default=[2000, 1000, 500, 4000])
    p.add_argument(
        "--tail-encoder",
        action="store_true",
        help="use original Linux encoder and TailRTC for both arms",
    )
    opts = p.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        library = None
        if opts.tail_encoder:
            if opts.long_gop:
                p.error("the upstream encoder manages its own GOP")
            from focus_tail import build_encoder

            library = build_encoder(opts.tailremote, Path(tmp))
        asyncio.run(measure(opts, library))
