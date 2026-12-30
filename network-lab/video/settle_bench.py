"""Replay damage events and silence through live encoders, TURN and Chromium."""

import argparse
import asyncio
import base64
import tempfile
import time
from pathlib import Path

from focus import HD, DesktopEncoder, scale
from focus_bench import DesktopTrial
from focus_tail import build_encoder
from mobility import build
from qhd import trial
from refine import Refinement

# Capture events on a 30Hz clock. Preserve the final code and texture frames.
STOPS = (45, 180)
INTERVALS = (35, 50, 70, 95, 120, 150)
PROFILES = {
    "clean": [],
    "recovery": [(0.35, 11, 0.01)],
    "switchback": [(0.35, 11, 0.01)],
    "random": [(0.35, 11, 0.01)],
    "sustained": [(0.35, 30, 0.01)],
    "extended": [(0.35, 90, 0.01)],
    "handoff": [
        (0.35, 1.45, 0.01),
        (1.45, 1.57, 1.0),
        (1.57, 5.95, 0.01),
        (5.95, 6.07, 1.0),
        (6.07, 11, 0.01),
    ],
}

# Same two outages but the source keeps moving for twenty seconds.
PROFILES["moving"] = [*PROFILES["handoff"][:-1], (6.07, 20, 0.01)]
PROFILES["moving_loss"] = [(0.35, 20, 0.01)]
# Within the scroll clip, 46..59 are identical to frame 45. Put foliage
# first so that both outages land in live motion, away from loop boundaries.
MOTION_CYCLE = (*range(60, 204), *range(46))


def source(tick):
    if tick <= 45:
        return tick
    if 120 <= tick <= 180:
        return tick + 23
    return None


class PauseTrial(DesktopTrial):
    def __init__(
        self, path, target, rate, mode, library, network, tail_kbps=None, fast_cap_kbps=None
    ):
        variant = mode
        if mode in ("budget", "replay", "latest"):
            mode = "quick"
        self.mode = mode
        self.moving = network in ("moving", "moving_loss")
        self.seconds = 20 if self.moving else {"sustained": 30, "extended": 90}.get(network, 11)
        self.windows = PROFILES[network]
        protect = mode in ("settle", "old", "lean") and network != "clean"
        self.protection = "light" if protect else False
        kbps = tail_kbps if mode == "tail" and tail_kbps is not None else rate * 3 // 4
        if protect:
            kbps = round(rate * (0.55 if rate >= 1000 else 0.45))
        if mode in ("lean", "eco"):
            kbps = round(rate * (0.6 if rate < 625 else 0.55))
            if mode == "eco" and rate < 625:
                kbps = round(rate * 0.53)
            self.protection = "balanced"
        if mode in ("auto", "quick"):
            kbps = 245 if variant in ("replay", "latest") else 265
            self.protection = variant if variant in ("replay", "latest") else mode
        super().__init__(
            path, target, kbps, "direct" if library else "mosaic", not library, library
        )
        if mode in ("settle", "lean", "eco", "auto", "quick"):
            self.encoder = DesktopEncoder(
                kbps,
                mark=True,
                long_gop=True,
                settle=True,
                lean=mode in ("lean", "eco", "auto", "quick") and kbps < 375,
                eco=mode in ("eco", "auto", "quick"),
                controller=Refinement(
                    quick=mode == "quick",
                    replay=variant in ("replay", "latest"),
                    latest=variant == "latest",
                    refill_kbps=36 if variant == "budget" else 135,
                    **({"fast_cap_kbps": fast_cap_kbps} if fast_cap_kbps is not None else {}),
                    trace=self.info.setdefault("transitions", []),
                )
                if mode in ("auto", "quick")
                else None,
            )
            self.info["block"] = self.encoder.block
            if fast_cap_kbps is not None:
                self.info["fast_cap_kbps"] = fast_cap_kbps
        self.info.update(
            variant=variant, windows=self.windows, keys=[], refinements=[], requests=[]
        )
        if variant == "latest":
            self.info["motion_kbps"] = self.encoder.controller.motion_rate
            self.info["catchup_ms"] = 165
        self.delays = {}
        if self.moving:
            self.info["motion_cycle"] = MOTION_CYCLE
        if self.mode == "tail" and not self.moving:
            for stop in STOPS:
                self.arm(stop)

    def arm(self, tick, requested=False):
        # Hyprland emits immediately on a key request, then advances to step 2.
        end = 120 if tick < 120 else 30 * getattr(self, "seconds", 11)
        for index in list(self.delays):
            if tick < index // 2 < end:
                del self.delays[index]
        due = tick / 30
        for gap in INTERVALS[int(requested) :]:
            due += gap / 1000
            slot = round(30 * due)
            if slot < end:
                self.delays[2 * slot] = due

    def schedule(self):
        return range(0, self.seconds * 60, 2)

    def due(self, index):
        return self.delays.get(index, index / 60)

    async def install(self, page):
        refs = [base64.b64encode(scale(self.frames[source(t)], HD)[:1080]).decode() for t in STOPS]
        await page.evaluate(Path(__file__).with_name("settle_probe.js").read_text(), refs)
        if self.seconds > 11:
            await page.evaluate("window.retainLast=true")
        if self.protection == "latest":
            await page.evaluate("window.latestMotion=true")
        if self.protection in ("replay", "latest"):
            await page.evaluate("window.motionReplay=true")
        if self.mode == "quick":
            await page.evaluate("window.fastStart=true")
        if self.mode in ("eco", "auto", "quick"):
            await page.evaluate("window.snapshotSlots=[72,92,116,138,312,362,386,408]")

    def encode(self, index, refresh):
        tick = index // 2
        # Repeat only the dynamic portion of the input. Frame IDs never wrap.
        pos = MOTION_CYCLE[tick % len(MOTION_CYCLE)] if self.moving else source(tick)
        start = time.monotonic()
        if refresh:
            self.info["requests"].append(index)
        if pos is None:
            if refresh and self.mode == "tail":
                self.arm(tick, requested=True)
            last = 45 if tick < 120 else 203
            if self.mode == "tail" and index not in self.delays and not refresh:
                return None
            if self.mode == "old":
                # Legacy continuously paced capture supplies duplicate pixels.
                pos = last
            if self.tail:
                pos = last
        raw = None if pos is None else self.frames[pos]
        result = self.encoder.encode(raw, tick, refresh)
        if not result:
            return None
        key, payload = result
        if key:
            self.info["keys"].append(index)
        if not self.moving and source(tick) is None:
            self.info["refinements"].append(index)
        self.info["times"].append(round((time.monotonic() - start) * 1000, 3))
        self.info["mask"].append(round(self.encoder.filter.fraction, 4))
        self.info["sizes"].append(len(payload))
        if self.tail:
            self.stream.extend(payload)
        return result


async def run(opts, tmp):
    opts.folder.mkdir(parents=True, exist_ok=True)
    if set(opts.modes) & {"tail", "continuous"}:
        lib = build_encoder(opts.tailremote, tmp)
        build(opts.tailremote, tmp)
    for num in range(opts.start, opts.start + opts.rounds):
        for net in opts.networks:
            for rate in opts.rates:
                for mode in opts.modes if num % 2 else reversed(opts.modes):
                    name = f"{net}-{rate}-r{num}-{mode}"
                    target = opts.folder / (name + ".json")
                    if target.exists():
                        raise FileExistsError(target)
                    desktop = PauseTrial(
                        opts.source,
                        target,
                        rate,
                        mode,
                        lib if mode in ("tail", "continuous") else None,
                        net,
                        tail_kbps=opts.tail_kbps,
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
                        network=net,
                        seed=90 + num,
                        seconds=desktop.seconds,
                        fps=30,
                        protect=desktop.protection,
                        rapid=False,
                        probe=False,
                        case="steady",
                        tailremote=opts.tailremote,
                        settling=True,
                        native=tmp / "lab.so",
                    )
                    print(time.strftime("%H:%M:%S"), name, flush=True)
                    try:
                        await trial(args, opts.folder, "tail" if desktop.tail else "near", target)
                    finally:
                        if desktop.tail:
                            desktop.encoder.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("tailremote", type=Path)
    p.add_argument("source", type=Path)
    p.add_argument("folder", type=Path)
    p.add_argument("--rounds", type=int, default=2)
    p.add_argument("--start", type=int, default=1)
    p.add_argument("--rates", type=int, nargs="+", default=[1000, 500])
    p.add_argument(
        "--modes",
        nargs="+",
        choices=[
            "replay",
            "latest",
            "budget",
            "quick",
            "auto",
            "eco",
            "lean",
            "tail",
            "settle",
            "old",
            "continuous",
        ],
        default=["settle", "tail"],
    )
    p.add_argument("--networks", nargs="+", choices=PROFILES, default=["random", "handoff"])
    p.add_argument(
        "--tail-kbps", type=int, help="use a second TailRemote video target for moving comparisons"
    )
    args = p.parse_args()
    if args.tail_kbps is not None and (
        "tail" not in args.modes
        or not (100 <= args.tail_kbps <= min(args.rates))
        or set(args.networks) - {"moving", "moving_loss"}
    ):
        p.error("--tail-kbps requires a moving tail trial and 100 kbps through the link rate")
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(run(args, Path(tmp)))
