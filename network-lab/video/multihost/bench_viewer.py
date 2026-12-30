"""Receiver half of the two-host bench: directory, TURN, rx worker and the Chromium page.

Runs on B. The sender connects to the control port, registers its tx worker,
then sends "hello" with the trial description, waits for "ready", then sends
"start" and "stop". Every viewer stamp is kept raw: monotonic seconds for
Python rows, wall-clock ms for the page rows from mobility.html, with one
wall/monotonic pair at "start" so merge_bench.py can map them onto the
sender's clock.

  NEARRTC_PAIR_KEY=... bench_viewer.py --bind 10.0.0.9 --peer 10.0.0.8 \
      --source desk.i420 --tailremote tail --out trials [--trials 3]

The rx worker's return path keeps the single-host shape: its packets go to a
loopback forwarder that sends them through a TURN/TCP client and the local
turnserver to the host. The directory therefore answers the viewer with the
forwarder's address instead of the host's. The host's media reaches the rx
worker through the same turnserver: the viewer advertises the relay address.
"""

import argparse
import asyncio
import base64
import json
import os
import re
import shutil
import socket
import sys
import tempfile
import time
from contextlib import AsyncExitStack
from pathlib import Path
from urllib.parse import urlsplit

from aioice.turn import create_turn_endpoint
from playwright.async_api import async_playwright

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from bench_channel import LIMIT, Channel, ChannelError, mono, on_probe, trace_start  # noqa: E402
from mobility import HERE, configure_turn, shutdown  # noqa: E402
from resumption import ENTRY, Directory, Endpoint  # noqa: E402
from settle_bench import PauseTrial  # noqa: E402
from shaper import Shape  # noqa: E402

LOCAL = "127.0.0.1"
# The quick modes' snapshot slots (settle_bench.PauseTrial.install), reused
# for TailRemote's screenshot captures.
SHOT_SLOTS = (72, 92, 116, 138, 312, 362, 386, 408)


class Socket(asyncio.DatagramProtocol):
    def __init__(self, callback):
        self.datagram_received = callback


def address(text):
    ip, port = text.rsplit(":", 1)
    return ip, int(port)


def free_port(ip):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind((ip, 0))
        return sock.getsockname()[1]


async def turn_server(stack, relay_ip, peer, log=None):
    """Local TURN/TCP server whose relays may reach only the host."""
    turn = os.getenv("TURN_SERVER", "turnserver")
    with socket.socket() as listener:
        listener.bind((LOCAL, 0))
        port = listener.getsockname()[1]
    credential = os.urandom(24).hex()
    tmp = Path(tempfile.mkdtemp(prefix="bench-turn-"))
    stack.callback(shutil.rmtree, tmp, ignore_errors=True)
    config = tmp / "turnserver.conf"
    config.write_text(
        "\n".join(
            [
                "listening-ip=127.0.0.1",
                f"relay-ip={relay_ip}",
                f"listening-port={port}",
                "realm=bench.local",
                "lt-cred-mech",
                f"user=lab:{credential}",
                "no-tls",
                "no-dtls",
                "no-cli",
                "no-udp",
                "no-multicast-peers",
                "relay-threads=1",
                "denied-peer-ip=0.0.0.0-255.255.255.255",
                f"allowed-peer-ip={peer}",
                "allow-loopback-peers",
                "fingerprint",
                "log-file=stdout",
                "verbose",
                f"pidfile={tmp}/turn.pid",
            ]
        )
        + "\n"
    )
    relay = await asyncio.create_subprocess_exec(
        turn,
        "-c",
        str(config),
        cwd=tmp,
        env={**os.environ, "LD_LIBRARY_PATH": os.getenv("TURN_LIB", "")},
        stdout=log or asyncio.subprocess.DEVNULL,
        stderr=asyncio.subprocess.STDOUT if log else asyncio.subprocess.DEVNULL,
    )
    stack.push_async_callback(shutdown, relay)
    if relay.returncode is not None:
        raise RuntimeError("local TURN failed to start")
    return port, credential


class Forwarder(Directory):
    """Answer the viewer with the loopback forwarder instead of the host's address.

    Roles follow resumption.ENTRY: 1 is the sender, 0 the viewer, so the
    rewrite applies when the viewer registers and asks about the host."""

    def __init__(self, secret):
        super().__init__(secret)
        self.forwarder = None

    def register(self, entry, serial, now):
        answer = super().register(entry, serial, now)
        if entry[0] == 0 and self.forwarder and len(answer) == 32 + ENTRY.size:
            peer = bytearray(answer[32:])
            peer[17:21] = socket.inet_aton(self.forwarder[0])
            peer[21:23] = self.forwarder[1].to_bytes(2, "big")
            answer = answer[:32] + bytes(peer)
        return answer


class Relay:
    """The viewer's TURN/TCP last hop: rx worker -> forwarder -> TURN client -> host."""

    def __init__(self, turn, credential, peer, rx):
        self.turn, self.credential, self.peer, self.rx = turn, credential, peer, rx
        self.client = self.out = None
        self.address = None  # where the turnserver relays from; advertised to the host
        self.counts = [0, 0]  # datagrams rx -> TURN client, TURN client -> rx

    async def allocate(self):
        self.client, _ = await create_turn_endpoint(
            lambda: Socket(self.from_turn), (LOCAL, self.turn), "lab", self.credential, transport="tcp"
        )
        self.address = self.client.get_extra_info("sockname")

    async def bind(self, stack):
        transport, _ = await asyncio.get_running_loop().create_datagram_endpoint(
            lambda: Socket(self.from_viewer), local_addr=(LOCAL, 0)
        )
        transport.get_extra_info("socket").setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2**21)
        stack.callback(transport.close)
        self.out = transport
        return transport.get_extra_info("sockname")

    def from_viewer(self, data, addr):
        if addr == self.rx and self.client:
            self.counts[0] += 1
            self.client.sendto(data, self.peer)

    def from_turn(self, data, addr):
        if addr == self.peer and self.out and not self.out.is_closing():
            self.counts[1] += 1
            self.out.sendto(data, self.rx)

    def close(self):
        if self.client:
            self.client.close()


class Trial:
    def __init__(self, opts, secret, directory, pw, hello, out):
        self.opts, self.secret, self.directory, self.pw = opts, secret, directory, pw
        self.hello, self.out = hello, out
        self.kind = hello["kind"]
        self.name = hello["name"]
        self.stack = AsyncExitStack()
        self.page = self.browser = self.rx = self.job = self.relay = self.channel = None
        self.received, self.events, self.offers, self.rx_ids, self.page_errors = [], [], [], [], []
        self.stream = bytearray()
        self.start = self.epoch = None
        self.shots = None
        self.shot_slots = {}

    def log(self, name):
        self.events.append([mono() / 1000, name])

    def trace(self, message):
        print(f"{mono() / 1000:.3f} viewer[{self.name}] {message}", file=sys.stderr, flush=True)

    async def open(self, channel):
        self.channel = channel
        stack = self.stack
        # The sender names the shape; a viewer started with --shape only serves
        # senders that ask for exactly that one. Shaping lives on the sender for
        # both the near arms and TailRemote.
        wanted = self.hello.get("shape")
        if wanted:
            if self.opts.shape and str(Shape.parse(self.opts.shape)) != wanted:
                raise ValueError(f"viewer is shaped {self.opts.shape}, sender asked {wanted}")
            self.shape = Shape.parse(wanted, seed=self.hello.get("seed", 0))
        else:
            self.shape = None
        self.trace(f"hello: turn (shape {self.shape or 'none'})")
        log = open(self.out / "raw" / f"{self.name}.turn.log", "wb")
        stack.callback(log.close)
        turn, credential = await turn_server(stack, self.opts.bind, self.opts.peer, log)
        desktop = PauseTrial(
            self.opts.source,
            self.out / "raw" / (self.name + ".viewer.json"),
            self.hello["rate"],
            # The TailRemote page needs only the settle arm's flags: reference
            # frames and the retained last image.
            "settle" if self.kind == "tail" else self.hello["mode"],
            None,
            self.hello["network"],
            tail_kbps=self.hello.get("tail_kbps"),
        )
        desktop.open()
        if self.kind == "near":
            # The rx worker only talks to the loopback forwarder, so it binds
            # loopback; macOS refuses sends from a loopback socket to the
            # machine's own Tailscale address.
            rx = (LOCAL, free_port(LOCAL))
            self.relay = Relay(turn, credential, address(self.hello["sender"]), rx)
            await self.relay.allocate()
            self.directory.forwarder = await self.relay.bind(stack)
            self.rx = Endpoint(
                self.secret,
                (self.opts.bind, self.opts.directory_port),
                False,
                rx,
                advertised=lambda: self.relay.address,
                on_frame=self.show,
                event=lambda name: self.log("rx " + name),
            )
            trace_start(self.rx, "rx")
            self.job = asyncio.create_task(self.rx.run())
            stack.callback(self.job.cancel)
            self.trace(f"relay {self.relay.address} forwarder {self.directory.forwarder} rx {rx}")

        async def route(r):
            u = urlsplit(r.request.url).path
            if u == "/":
                return await r.fulfill(path=HERE / "mobility.html")
            if re.fullmatch(r"/[a-z0-9-]+\.js", u):
                return await r.fulfill(path=self.opts.tailremote / "web" / u[1:])
            if u == "/api/offer" and self.kind == "tail":
                self.offers.append(mono() / 1000)
                self.trace(f"offer #{len(self.offers)} -> sender")
                sent = mono()
                try:
                    reply = await self.channel.request("offer", timeout=40, sdp=r.request.post_data_json["sdp"])
                except (ChannelError, asyncio.TimeoutError) as exc:
                    self.trace(f"offer #{len(self.offers)} failed: {exc!r}")
                    return await r.fulfill(status=503, json={"error": str(exc)})
                self.trace(f"offer #{len(self.offers)} answered after {mono() - sent:.0f} ms")
                return await r.fulfill(json={"sdp": reply["sdp"], "sessionID": str(len(self.offers))})
            if r.request.method == "DELETE":
                return await r.fulfill(json={})
            await r.abort()

        self.trace("browser")
        # Software decode on every platform: the page's probe needs I420
        # frames, and macOS VideoToolbox hands out NV12 (every frame then
        # fails the "expected 1080p I420" check). This also keeps the viewer's
        # decode path the same as the Linux baseline.
        self.browser = await self.pw.chromium.launch(
            executable_path=shutil.which("chromium"),
            headless=True,
            args=["--disable-gpu", "--disable-accelerated-video-decode"],
        )
        stack.push_async_callback(self.browser.close)
        # The TailRemote stream is drawn by the browser into #screen at its
        # native size, so the slot screenshots below need a full-size viewport.
        new = await self.browser.new_page(
            viewport={"width": 1920, "height": 1080} if self.kind == "tail" else {"width": 800, "height": 500}
        )
        await configure_turn(new, turn, credential)
        new.on("pageerror", lambda exc: self.page_errors.append([time.time() * 1000, str(exc)]))
        await new.route("**/*", route)
        profile = (
            "&main=1"
            if desktop.mode in ("lean", "eco", "auto", "quick") and desktop.info["target"] < 375
            else ""
        )
        await new.goto(f"http://127.0.0.1/?qhd&view=paced{profile}", wait_until="domcontentloaded")
        await new.evaluate("window.multisize=true;window.grabDesktop=true")
        await desktop.install(new)
        self.page = new
        if self.kind == "tail":
            # The offer round trip crosses the control channel to the sender's
            # host process; allow longer than the single-host harness.
            await asyncio.wait_for(new.evaluate("window.begin()"), 45)
            await new.wait_for_function("log.states.some(s=>s[1]==='connected')", timeout=30000)
        else:
            await new.evaluate("document.querySelector('#screen').hidden=true")
            await asyncio.wait_for(self.rx.ready.wait(), 30)
        self.log("browser_ready")
        self.trace("ready")

    async def show(self, index, key, payload):
        self.received.append([mono() / 1000, index])
        self.rx_ids.append(index)
        self.stream.extend(payload)
        await self.page.evaluate(
            "x=>window.pushNear(x)", [index, key, base64.b64encode(payload).decode()]
        )

    async def begin(self):
        self.start = mono()
        self.epoch = {"wall": time.time() * 1000, "mono": self.start}
        if self.kind == "tail":
            self.shots = asyncio.create_task(self.shot_slots_task())

    async def shot_slots_task(self):
        """Element screenshots at the near arms' snapshot slots.

        The browser decodes the TailRemote stream itself, so there is no
        VideoFrame to clone; a screenshot of #screen 200 ms after each slot
        gives the text-SSIM scorer the same files the near arms produce."""
        for slot in SHOT_SLOTS:
            due = self.start + slot * 1000 / 60 + 200
            await asyncio.sleep(max(0, (due - mono()) / 1000))
            try:
                await self.page.locator("#screen").screenshot(
                    path=str(self.out / f"{self.name}.{slot}.png")
                )
            except Exception as exc:  # the trial goes on without the shot
                self.trace(f"shot {slot} failed: {exc!r}")
                continue
            self.shot_slots[str(slot)] = -1
            self.trace(f"shot {slot}")

    async def collect(self):
        self.trace("stop: collecting")
        if self.shots and not self.shots.done():
            self.shots.cancel()
        captures = dict(self.shot_slots)
        pngs = await asyncio.wait_for(self.page.evaluate("window.desktopPNGs()"), 45)
        for slot, index, png in pngs:
            captures[str(slot)] = index
            (self.out / f"{self.name}.{slot}.png").write_bytes(base64.b64decode(png))
        (self.out / f"{self.name}.h264").write_bytes(self.stream)
        data = await asyncio.wait_for(self.page.evaluate("window.log"), 45)
        stats = data["stats"]
        self.trace(
            f"stop: {len(data[self.kind])} pictures, {len(self.received)} received, "
            f"decoded {len(stats['decoded'])}, callbacks {stats['callbacks']}, writes {stats['writes']}, "
            f"invalid {stats['invalid']}, errors {data['errors'][:2]}{self.page_errors[:2]}, "
            f"relay {self.relay.counts if self.relay else None}, states {data['states'][-3:]}"
        )
        invalid = data["errors"][:2] + self.page_errors[:2] if data["errors"] or self.page_errors else []
        return {
            "invalid": invalid if invalid or not data[self.kind] else [],
            "role": "viewer",
            "name": self.name,
            "kind": self.kind,
            "start": self.start,
            "epoch": self.epoch,
            "received": self.received,
            "events": self.events,
            "offers": self.offers,
            "stats": [data["stats"]],
            "pixels": data[self.kind],
            "states": data["states"],
            "errors": data["errors"] + self.page_errors,
            "repaired": self.rx.repaired if self.rx else None,
            "complete": self.rx.complete if self.rx else None,
            "rx_ids": self.rx_ids,
            "captures": captures,
            "relay": "%s:%d" % self.relay.address if self.relay else None,
            "relay_counts": self.relay.counts if self.relay else None,
            # Shaping lives on the sender; the viewer only records what was asked.
            "shaper": {"shape": str(self.shape) if self.shape else None, "viewer_to_host": None},
        }

    async def close(self):
        if self.job:
            self.job.cancel()
        if self.shots:
            self.shots.cancel()
        if self.relay:
            # Stop forwarding before the allocation goes away, or every pulse
            # of the still-running worker lands on a closed transport.
            client, self.relay.client = self.relay.client, None
            if client:
                client.close()
        if self.directory:
            self.directory.forwarder = None
        await self.stack.aclose()


async def serve(opts):
    secret = bytes.fromhex(os.environ.pop("NEARRTC_PAIR_KEY", ""))
    if len(secret) != 32:
        raise SystemExit("NEARRTC_PAIR_KEY must contain a random 32-byte hex pairing secret")
    opts.out.mkdir(parents=True, exist_ok=True)
    async with AsyncExitStack() as stack:
        pw = await stack.enter_async_context(async_playwright())
        viewer = Forwarder(secret)
        server = await asyncio.start_server(viewer.handle, opts.bind, opts.directory_port)
        stack.callback(server.close)
        served = 0
        live = set()  # control connections still open

        async def control(reader, writer):
            nonlocal served
            channel = await Channel(reader, writer).start()
            live.add(channel)
            trial = None

            async def hello(msg):
                nonlocal trial
                trial = Trial(opts, secret, viewer, pw, msg, opts.out)
                try:
                    await trial.open(channel)
                except BaseException:
                    await trial.close()
                    trial = None
                    raise
                return {"ready": True}

            async def start(msg):
                await trial.begin()
                return {}

            async def stop(msg):
                nonlocal served
                result = await trial.collect()
                # Keep the viewer's half on disk even if the reply is lost on
                # the way back; merge_bench.py can run later from both files.
                (opts.out / "raw" / f"{trial.name}.viewer.json").write_text(json.dumps(result))
                served += 1
                # Teardown runs on its own: Playwright's browser.close() may
                # swallow cancellation on macOS, and the reply must not wait.
                asyncio.create_task(trial.close())
                return result

            channel.on("hello", hello)
            channel.on("probe", on_probe)
            channel.on("start", start)
            channel.on("stop", stop)
            await channel.closed.wait()
            live.discard(channel)
            if trial:
                await trial.close()

        server = await asyncio.start_server(control, opts.bind, opts.control_port, limit=LIMIT)
        stack.callback(server.close)
        print("viewer ready", opts.bind, opts.control_port, flush=True)
        # Keep serving until the last reply has gone out: the sender closes
        # the connection once it has the result, so wait for open connections
        # as well as the trial count, or the final reply is lost at shutdown.
        while not opts.trials or served < opts.trials or live:
            await asyncio.sleep(0.5)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bind", required=True, help="viewer IPv4 for directory, control and media")
    p.add_argument("--peer", required=True, help="host IPv4 the TURN relays may reach")
    p.add_argument("--source", type=Path, required=True)
    p.add_argument("--tailremote", type=Path, required=True, help="pinned TailRemote checkout (web assets)")
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--directory-port", type=int, default=45780)
    p.add_argument("--control-port", type=int, default=45790)
    p.add_argument("--trials", type=int, default=0, help="exit after this many trials (0: serve until killed)")
    p.add_argument(
        "--shape",
        help="only serve senders asking for this shape (default: adopt whatever the sender asks)",
    )
    opts = p.parse_args()
    asyncio.run(serve(opts))


if __name__ == "__main__":
    main()
