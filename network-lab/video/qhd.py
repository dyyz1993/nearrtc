"""Serial 1440p runs with the same source bytes, link, TURN/TCP and pixel scoring."""

import argparse
import asyncio
import base64
import hashlib
import json
import os
import random
import re
import shutil
import socket
import struct
import sys
import tempfile
import time
from collections import deque
from contextlib import AsyncExitStack
from pathlib import Path
from urllib.parse import urlsplit

import av
from aioice.turn import create_turn_endpoint
from playwright.async_api import async_playwright

from mobility import (
    HALF,
    HERE,
    LOCAL,
    build,
    configure_turn,
    free_port,
    shutdown,
    start_turn,
)
from motion import LEVELS, LiveEncoder, Motion
from resumption import Directory, Endpoint

CUT = 4.1
UP = 4.9


class Socket(asyncio.DatagramProtocol):
    def __init__(self, callback):
        self.datagram_received = callback


# Half-open intervals on the source clock. Endpoints receive no schedule.
LOSS_WINDOWS = [(4.0, 8.0, 0.01), (11.15, 11.21, 1.0), (15.62, 15.87, 1.0)]
BUDGETS = {
    "stairs": [(0, 18), (4, 2), (9, 0.4), (14, 8), (18, 18)],
    "crush": [(0, 18), (4, 0.15), (11, 3), (17, 18)],
}


class Link:
    """Two public addresses, one per peer. On handoff both old routes vanish."""

    def __init__(self, stack, down, mbps, elapsed, network, seed, legacy=False):
        self.legacy = legacy
        self.elapsed = elapsed
        self.network = network
        self.rng = random.Random(seed)
        self.windows = LOSS_WINDOWS if network == "loss" else []
        self.loss = [0] * len(LOSS_WINDOWS)
        self.overflow = 0
        self.stack = stack
        self.down = down
        self.rate = mbps * 1e6
        self.host = self.viewer = self.rx = self.relay = None
        self.out = self.back = None
        self.due = [0.0, 0.0]
        self.wire = [0, 0]
        self.media_bits = [0, 0]
        self.datagrams = [0, 0]
        self.repeats = None
        self.repeat_bits = 0
        self.lost = 0
        self.queues = [deque(), deque()]
        self.moves = []
        self.offered = set()
        self.returned = set()

    async def bind(self, changed=False):
        if self.out:
            self.out.close()
            self.back.close()

        async def bind(ip, fn):
            tr, _ = await asyncio.get_running_loop().create_datagram_endpoint(
                lambda: Socket(fn), local_addr=(ip, 0)
            )
            tr.get_extra_info("socket").setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2**21)
            self.stack.callback(tr.close)
            return tr, tr.get_extra_info("sockname")

        self.out, self.public_host = await bind("127.0.0.2" if changed else LOCAL, self.from_viewer)
        self.back, self.public_viewer = await bind(
            "127.0.0.3" if changed else LOCAL, self.from_host
        )
        self.moves.append([self.public_host, self.public_viewer])
        self.viewer = None

    def forward(self, side, tr, data, dest):
        if not dest or self.down():
            self.lost += 1
            return
        loop = asyncio.get_running_loop()
        bits = (len(data) + 28) * 8
        now = self.elapsed()
        if self.network == "switchback" and now >= 0.35:
            self.rate = 3e6 if now < 2.6 or now >= 5.7 else 0.5e6
        if self.network == "recovery" and now >= 6.1:
            self.rate = 3e6
        if self.network in BUDGETS and now >= 0:
            self.rate = (
                next(rate for start, rate in reversed(BUDGETS[self.network]) if now >= start) * 1e6
            )
            if self.due[side] - loop.time() > 0.23:
                self.overflow += 1
                return
        self.wire[side] += bits
        if not side and self.rx and data[0] == 1 and len(data) >= 21:
            # The fragment index is in the transport header, before the payload.
            if self.repeats is not None:
                fragment = data[13:21]
                if fragment in self.repeats:
                    self.repeat_bits += bits
                self.repeats.add(fragment)
            repair = data[17] >> 7
            self.datagrams[repair] += 1
            self.media_bits[repair] += bits
        self.due[side] = max(loop.time(), self.due[side]) + bits / self.rate

        if side == 0 and self.windows:
            for i, (a, b, p) in enumerate(self.windows):
                if a <= now < b and self.rng.random() < p:
                    self.loss[i] += 1
                    return
        if self.legacy:

            def deliver():
                if not tr.is_closing():
                    tr.sendto(data, dest)

            loop.call_at(self.due[side] + HALF, deliver)
            return
        queue = self.queues[side]
        queue.append(
            (self.due[side] + (0.30 if self.network == "satellite" else HALF), tr, data, dest)
        )
        if len(queue) == 1:
            loop.call_at(queue[0][0], self.drain, side)

    def drain(self, side):
        # Do not turn a scheduler pause into a burst at the TURN socket.
        loop = asyncio.get_running_loop()
        queue = self.queues[side]
        now = loop.time()
        for _ in range(5):
            if not queue or queue[0][0] > now + 0.0005:
                break
            _, tr, data, dest = queue.popleft()
            if not tr.is_closing():
                tr.sendto(data, dest)
        if queue:
            loop.call_at(max(queue[0][0], now + 0.00085), self.drain, side)

    def from_host(self, data, addr):
        if addr == self.host:
            if self.rx and data[0] == 1:
                self.offered.add(data[1:9])
            self.forward(0, self.out, data, self.viewer)

    def from_viewer(self, data, addr):
        if addr == self.rx:
            if not self.relay:
                return
            # Same TURN/TCP last hop as the browser. Only the local
            # adaptation between Rust UDP and the TURN client is extra.
            self.relay.sendto(data, self.public_host)
        elif addr[0] == LOCAL:
            self.viewer = addr
            self.forward(1, self.back, data, self.host)

    def from_turn(self, data, addr):
        if addr == self.public_host and not self.out.is_closing():
            if data[0] == 1:
                self.returned.add(data[1:9])
            self.out.sendto(data, self.rx)


class Host:
    def __init__(self, path, rate):
        self.path = path
        self.rate = rate
        self.proc = None

    async def start(self):
        self.proc = await asyncio.create_subprocess_exec(
            sys.executable,
            "-B",
            HERE / "tail_worker.py",
            self.path,
            str(self.rate),
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
        )

    async def stop(self):
        if self.proc:
            await shutdown(self.proc)
            self.proc = None

    async def write(self, index, key, payload):
        if self.proc:
            self.proc.stdin.write(struct.pack("!IBI", index, key, len(payload)) + payload)
            await self.proc.stdin.drain()

    async def refresh_requested(self):
        await self.write(0, 3, b"")
        return (await self.proc.stdout.readexactly(1)) == b"1"

    async def answer(self, offer):
        await self.write(0, 2, offer)
        stream = self.proc.stdout
        port, n = struct.unpack("!iI", await stream.readexactly(8))
        if port <= 0:
            raise RuntimeError("offer rejected")
        return port, (await stream.readexactly(n)).decode()


async def trial(args, folder, kind, output):
    desktop = getattr(args, "desktop", None)
    settling = getattr(args, "settling", False)
    adaptive = args.adaptive or args.follow is not None
    motion = Motion(live=bool(args.live), reserve=args.reserve)
    follow = None
    if args.follow:
        baseline = json.loads(args.follow.read_text())
        if baseline["network"] != args.network:
            raise ValueError("network mismatch")
        follow = baseline["levels"]
    levels = []
    source_hash = hashlib.sha256()
    ladder = {}

    def load(name, fps):
        with av.open(str(folder / f"{name}.h264")) as source:
            frames = [
                (i * (60 // fps), p.is_keyframe, bytes(p))
                for i, p in enumerate(source.demux(video=0))
                if p.size
            ]
        if len(frames) != fps * 22 or not all(k for _, k, _ in frames[::fps]):
            raise ValueError("incomplete source or misaligned keyframes")
        return frames

    refresh = asyncio.Event()
    last_idr = -60
    if desktop:
        desktop.open()
    elif args.live:
        import numpy as np

        raw = np.memmap(args.live, dtype="uint8", mode="r", shape=(1320, 2160, 2560))
        encoder = LiveEncoder()
    elif adaptive:
        for level in LEVELS:
            ladder[level.name] = load(level.name, level.fps)
    else:
        packets = load(f"q{args.mbps}-{args.fps}" + ("-rapid" if args.rapid else ""), args.fps)

    def units():
        if settling:
            for i in desktop.schedule():
                yield i, False, b""
            return
        if desktop:
            for i in range(0, args.seconds * 60, 2):
                yield i, False, b""
            return
        if args.live:
            for i in range(args.seconds * 60):
                yield i, False, b""
            return
        if not adaptive:
            yield from packets
            return
        for sec in range(args.seconds):
            choice = follow[sec][0] if follow else motion.choose()
            level = LEVELS[choice]
            levels.append([choice, round(motion.rate), round(motion.queue_ms), motion.reports])
            yield from ladder[level.name][sec * level.fps : (sec + 1) * level.fps]

    start = None

    def elapsed():
        return time.monotonic() - start if start else -1

    def down():
        return args.case != "steady" and CUT <= elapsed() < UP

    events = []

    def log(name):
        events.append([round(elapsed(), 4), name])

    errors = []
    states = []
    pixels = []
    received = []
    stats = []
    offers = []
    stamps = {}
    page = browser = None
    async with AsyncExitStack() as stack:
        pw = await stack.enter_async_context(async_playwright())
        turn, credential = await start_turn(stack, roaming=True)
        link = Link(
            stack,
            down,
            args.capacity or args.mbps,
            elapsed,
            args.network,
            args.seed,
            args.view == "legacy",
        )
        if settling:
            if desktop.mode in ("auto", "quick"):
                link.repeats = set()
            link.windows = desktop.windows
            link.loss = [0] * len(link.windows)
        await link.bind()
        if kind == "tail":
            tmp = Path(stack.enter_context(tempfile.TemporaryDirectory()))
            native = getattr(args, "native", None)
            if not native:
                build(args.tailremote, tmp)
            host = Host(native or tmp / "lab.so", round(args.mbps * 1000000))
            await host.start()
            stack.push_async_callback(host.stop)

        async def route(r):
            u = urlsplit(r.request.url).path
            if u == "/":
                return await r.fulfill(path=HERE / "mobility.html")
            if re.fullmatch(r"/[a-z0-9-]+\.js", u):
                return await r.fulfill(path=args.tailremote / "web" / u[1:])
            if u == "/api/offer" and kind == "tail":
                offers.append(round(elapsed(), 4))
                offline = down()
                await asyncio.sleep(HALF)
                if offline or down() or not host.proc:
                    return await r.fulfill(status=503, json={"error": "offline"})
                offer = re.sub(r"(?m)^a=candidate:.*\r?\n", "", r.request.post_data_json["sdp"])
                port, sdp = await host.answer(offer.encode())
                link.host = LOCAL, port
                ip, p = link.public_host
                sdp = re.sub(
                    r"(?m)^(a=candidate:\S+ 1 udp \d+ )127\.0\.0\.1 \d+",
                    lambda m: f"{m[1]}{ip} {p}",
                    sdp,
                )
                if f"{ip} {p} typ host" not in sdp:
                    raise RuntimeError("missing public candidate")
                await asyncio.sleep(HALF)
                return await r.fulfill(json={"sdp": sdp, "sessionID": str(len(offers))})
            if r.request.method == "DELETE":
                return await r.fulfill(json={})
            await r.abort()

        async def show(index, key, payload):
            if desktop:
                desktop.received(index, payload)
            if page:
                received.append([round(elapsed() * 1000, 2), index])
                await page.evaluate(
                    "x=>window.pushNear(x)", [index, key, base64.b64encode(payload).decode()]
                )

        async def viewer():
            nonlocal page, browser
            browser = await pw.chromium.launch(
                executable_path=shutil.which("chromium"), headless=True
            )
            stack.push_async_callback(browser.close)
            new = await browser.new_page(viewport={"width": 800, "height": 500})
            await configure_turn(new, turn, credential)
            new.on("pageerror", lambda exc: errors.append(str(exc)))
            await new.route("**/*", route)
            profile = (
                "&main=1"
                if settling
                and desktop.mode in ("lean", "eco", "auto", "quick")
                and desktop.info["target"] < 375
                else ""
            )
            await new.goto(
                f"http://127.0.0.1/?qhd&view={args.view}{profile}", wait_until="domcontentloaded"
            )
            if desktop:
                await new.evaluate("window.multisize=true;window.grabDesktop=true")
                if settling:
                    await desktop.install(new)
            elif adaptive:
                await new.evaluate("window.multisize=true")
            if args.probe:
                await new.evaluate("window.probePixels = true")
            if kind == "tail":
                await asyncio.wait_for(new.evaluate("window.begin()"), 8)
            else:
                await new.evaluate("document.querySelector('#screen').hidden=true")
            page = new
            log("browser_ready")

        async def collect():
            if desktop:
                await desktop.save(page)
            data = await page.evaluate("window.log")
            stats.append(data["stats"])
            pixels.extend(data[kind])
            states.extend(data["states"])
            errors.extend(data["errors"])

        await viewer()
        if kind == "near":
            secret = os.urandom(32)
            directory = Directory(secret)

            async def handle(reader, writer):
                if down():
                    writer.close()
                    return
                # One RTT for the directory request, identical to the offer API.
                await asyncio.sleep(2 * HALF)
                if down():
                    writer.close()
                    return
                await directory.handle(reader, writer)

            server = await asyncio.start_server(handle, LOCAL, 0)
            stack.callback(server.close)
            addr = server.sockets[0].getsockname()
            link.host = free_port()
            link.rx = free_port()
            while link.rx == link.host:
                link.rx = free_port()

            async def allocate():
                link.relay, _ = await create_turn_endpoint(
                    lambda: Socket(link.from_turn),
                    (LOCAL, turn),
                    "lab",
                    credential,
                    transport="tcp",
                )

            await allocate()
            stack.callback(lambda: link.relay.close() if link.relay else None)
            tx = Endpoint(
                secret,
                addr,
                True,
                link.host,
                advertised=lambda: link.public_host,
                protect=args.protect,
                on_refresh=refresh.set if args.live or desktop else None,
                on_report=desktop.encoder.controller.report
                if settling and desktop.mode in ("auto", "quick")
                else motion.report
                if args.adaptive
                else None,
                event=lambda m: log("tx " + m),
            )
            rx = Endpoint(
                secret,
                addr,
                False,
                link.rx,
                advertised=lambda: link.public_viewer,
                on_frame=show,
                event=lambda m: log("rx " + m),
            )
            jobs = []
            for endpoint in (tx, rx):
                job = asyncio.create_task(endpoint.run())
                jobs.append(job)
                stack.callback(job.cancel)
            await asyncio.wait_for(asyncio.gather(tx.ready.wait(), rx.ready.wait()), 5)
            await asyncio.sleep(0.5)
        else:
            await page.wait_for_function("log.states.some(s=>s[1]==='connected')", timeout=8000)

        async def fault():
            nonlocal page
            if args.case == "steady":
                return
            await asyncio.sleep(max(0, CUT - elapsed()))
            log("offline")
            restart_host = args.case in ("host", "both")
            restart_viewer = args.case in ("viewer", "both")
            if restart_host:
                if kind == "tail":
                    await host.stop()
                else:
                    tx.proc.kill()
                log("host_stopped")
            if restart_viewer:
                if kind == "near":
                    rx.proc.kill()
                    link.relay.close()
                    link.relay = None
                await collect()
                page = None
                await browser.close()
                log("viewer_stopped")
            if args.case == "dual":
                await link.bind(True)
            await asyncio.sleep(max(0, UP - elapsed()))
            log("online")
            if restart_host and kind == "tail":
                await host.start()
            if restart_viewer:
                if kind == "near":
                    await allocate()
                await viewer()
            elif args.case == "dual":
                await page.evaluate("window.dispatchEvent(new Event('online'))")

        start = time.monotonic()
        epoch = time.time() * 1000
        failure = asyncio.create_task(fault())
        stack.callback(failure.cancel)
        for index, key, payload in units():
            if follow and str(index) not in baseline["source"]:
                continue
            if index >= 60 * args.seconds:
                break
            due = desktop.due(index) if settling else index / 60
            await asyncio.sleep(max(0, due - elapsed()))
            if desktop:
                if settling and kind == "tail" and await host.refresh_requested():
                    refresh.set()
                if index and elapsed() - due > 1 / 30:
                    continue
                result = await asyncio.to_thread(
                    desktop.encode, index, refresh.is_set() and index - last_idr >= 16
                )
                if result is None:
                    continue
                key, payload = result
                if key:
                    last_idr = index
                    refresh.clear()
            elif args.live:
                if elapsed() - index / 60 > 1 / 30:
                    continue
                choice = motion.choose()
                result = await asyncio.to_thread(
                    encoder.encode,
                    raw[index],
                    index,
                    choice,
                    refresh.is_set() and index - last_idr >= 15,
                )
                if result is None:
                    continue
                key, payload = result
                if key:
                    last_idr = index
                    refresh.clear()
                if not levels or levels[-1][0] != choice:
                    levels.append([choice, round(motion.rate), round(motion.queue_ms), index])
            elif args.adaptive and motion.pending is not None and not key:
                # Drop the obsolete GOP while the congested queue drains.
                continue
            source_hash.update(payload)
            stamps[index] = round(elapsed() * 1000, 3)
            if kind == "tail":
                await host.write(index, int(key), payload)
            else:
                if settling and desktop.mode in ("eco", "auto", "quick"):
                    await tx.send(
                        index,
                        key,
                        payload,
                        eco=True,
                        hold=desktop.encoder.hold_after,
                        wide=bool(desktop.encoder.controller and desktop.encoder.controller.fast),
                    )
                else:
                    await tx.send(index, key, payload)
                for job in jobs:
                    if job.done():
                        job.result()
        await failure
        if settling:
            await asyncio.sleep(max(0, args.seconds - elapsed()))
        await asyncio.sleep(1.5)
        await collect()
        if kind == "near":
            for job in jobs:
                if job.done():
                    job.result()
                job.cancel()
            await asyncio.gather(*jobs, return_exceptions=True)
        for row in pixels + states:
            row[0] = round(row[0] - epoch, 3)
        for stat in stats:
            for row in stat["decoded"]:
                row[0] = round(row[0] - epoch, 2)
        if follow and baseline["sha256"] != source_hash.hexdigest():
            raise ValueError("different stream for adaptive replay")
        result = {
            "live": bool(args.live),
            "reserve": args.reserve,
            "rapid": args.rapid,
            "network": args.network,
            "capacity": args.capacity or args.mbps,
            "seed": args.seed,
            "injected": link.loss,
            "overflow": link.overflow,
            "levels": levels,
            "protected": args.protect,
            "repaired": rx.repaired if kind == "near" else None,
            "view": args.view,
            "received": received,
            "stats": stats,
            "kind": kind,
            "case": args.case,
            "mbps": args.mbps,
            "fps": args.fps,
            "seconds": args.seconds,
            "sha256": source_hash.hexdigest(),
            "source": stamps,
            "pixels": pixels,
            "states": states,
            "errors": errors,
            "events": events,
            "offers": offers,
            "wire": link.wire,
            "lost": link.lost,
            "moves": link.moves,
            "transport": [len(link.offered), len(link.returned), len(link.offered - link.returned)],
            "complete": rx.complete if kind == "near" else None,
        }
        if settling and kind == "near":
            result["repeat_bits"] = link.repeat_bits
            result["media_bits"] = link.media_bits
            result["datagrams"] = link.datagrams
        if desktop:
            result["desktop"] = desktop.details()
        output.write_text(json.dumps(result))
        print(
            output.name,
            len(pixels),
            pixels[:1],
            pixels[-1:],
            events[:15],
            offers,
            errors[:2],
            flush=True,
        )
        if errors or not pixels:
            raise RuntimeError("invalid display")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("tailremote", type=Path)
    p.add_argument("folder", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("--live", type=Path, help="pace and encode 1440p60 I420 input online")
    p.add_argument("--capacity", type=float)
    p.add_argument("--network", choices=["clean", "loss", "satellite", *BUDGETS], default="clean")
    p.add_argument("--seed", type=int, default=10)
    p.add_argument(
        "--reserve", action="store_true", help="cap live video at 9.6 Mbps for transport headroom"
    )
    p.add_argument("--protect", action="store_true")
    p.add_argument("--rapid", action="store_true")
    p.add_argument("--adaptive", action="store_true")
    p.add_argument("--follow", type=Path)
    p.add_argument("--probe", action="store_true")
    p.add_argument("--view", choices=["legacy", "crop", "paced"], default="paced")
    p.add_argument("--kind", choices=["near", "tail"], required=True)
    p.add_argument("--seconds", type=int, default=22, choices=range(7, 23))
    p.add_argument("--case", choices=["steady", "host", "viewer", "dual", "both"], default="steady")
    p.add_argument("--mbps", type=int, choices=[3, 6, 12, 18], default=18)
    p.add_argument("--fps", type=int, choices=[60, 30, 15], default=60)
    args = p.parse_args()
    if args.reserve and not args.live:
        p.error("--reserve requires live encoding")
    if args.live and not args.adaptive:
        p.error("--live requires --adaptive")
    if (args.protect or args.adaptive) and args.kind != "near":
        p.error("use --follow for reference playback")
    if args.rapid and (args.adaptive or args.follow or args.fps != 60):
        p.error("--rapid needs a fixed 60 Hz source")
    if args.adaptive and args.follow:
        p.error("choose feedback or replay")
    if args.capacity is not None and not 0.05 <= args.capacity <= 100:
        p.error("capacity out of range")
    if args.output.exists():
        p.error("output exists")
    asyncio.run(trial(args, args.folder, args.kind, args.output))


if __name__ == "__main__":
    main()
