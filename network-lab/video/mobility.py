"""Run the upstream TailRTC sender and viewer alongside NearRTC through local UDP outages."""

import argparse
import asyncio
import base64
import ctypes as ct
import hmac
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
from contextlib import AsyncExitStack
from fractions import Fraction
from pathlib import Path
from urllib.parse import urlsplit

import av
import numpy as np
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from playwright.async_api import async_playwright

from video import BINARY, transport_secret

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "scripts"))
from compare_rates import REV

LOCAL = "127.0.0.1"
HALF = 0.12035
FPS = 30
# Times in seconds from first source frame. Each entry is a complete blackout.
CASES = {
    "smoke": (11, [(4.2, 7.4)]),
    "rail": (
        26,
        [(4.1, 4.35), (7.35, 8.15), (11.1, 11.3), (11.55, 11.8), (12.05, 12.45), (16.3, 19.5)],
    ),
    "air": (66, [(4.1, 12.35), (21.3, 55.55)]),
    "rebind": (19, [(4.1, 4.9)]),
    "wifi_host": (25, [(4.1, 4.45), (14.1, 14.45)]),
    "wifi_viewer": (25, [(4.1, 4.45), (14.1, 14.45)]),
    "long": (68, [(4.1, 55.35)]),
}
REBOUND = (4.9, 13.9)


def build(tail, tmp):
    if subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=tail, text=True
    ).strip() != REV or subprocess.check_output(
        ["git", "status", "--porcelain", "--", "web", "tailrtc"], cwd=tail
    ):
        raise ValueError(f"expected a clean TailRemote {REV} checkout")
    src = tail / "tailrtc" / "src"
    files = "slab sdp sdp_answer ice_stun srtp_wrap rtp_rtcp bwe sctp sctp_data tailrtc tailrtc_crypto tailrtc_send tailrtc_transport tailrtc_media dtls_openssl"
    output = tmp / "lab.so"
    subprocess.run(
        [
            "cc",
            "-std=gnu11",
            "-shared",
            "-O2",
            "-fPIC",
            "-DTAILRTC_CRYPTO_OPENSSL=1",
            "-I",
            src,
            "-I",
            src.parent / "include",
            HERE / "mobility_tail.c",
            *(src / (name + ".c") for name in files.split()),
            "-lcrypto",
            "-lssl",
            "-lpthread",
            "-lm",
            "-o",
            output,
        ],
        check=True,
    )
    lib = ct.CDLL(str(output))
    lib.answer_tail.argtypes = [ct.c_char_p, ct.c_char_p, ct.c_size_t]
    lib.send_tail.argtypes = [ct.c_char_p, ct.c_size_t, ct.c_uint32, ct.c_int]
    lib.stop_tail.restype = None
    return lib


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind((LOCAL, 0))
        return sock.getsockname()


class Pipe(asyncio.DatagramProtocol):
    def __init__(self, down):
        self.down = down
        self.server = self.client = None
        self.drops = self.received = 0
        self.rebound = lambda: False
        self.alternate = None
        self.changed = 0

    def connection_made(self, transport):
        self.transport = transport
        self.port = transport.get_extra_info("sockname")[1]

    def datagram_received(self, data, addr):
        if not self.server or addr[0] != self.server[0]:
            return
        if addr == self.server:
            target = self.client
        else:
            self.client = addr
            target = self.server
        self.received += 1
        if self.down():
            self.drops += 1
        elif self.rebound():
            # The native endpoint now sees a different source port. Drop
            # replies to the old NAT binding until that route returns.
            if addr == self.server:
                self.drops += 1
            else:
                self.changed += 1
                asyncio.get_running_loop().call_later(
                    HALF, self.alternate.sendto, data, self.server
                )
        elif target:
            asyncio.get_running_loop().call_later(HALF, self.forward, data, target)

    def forward(self, data, target):
        if not self.transport.is_closing():
            self.transport.sendto(data, target)


class ReturnPath(asyncio.DatagramProtocol):
    def __init__(self, pipe):
        self.pipe = pipe

    def datagram_received(self, data, addr):
        p = self.pipe
        if p.rebound() and addr == p.server and p.client:
            asyncio.get_running_loop().call_later(HALF, p.forward, data, p.client)


class Heartbeat(asyncio.DatagramProtocol):
    """A lab-only reverse path. No outage schedule or browser events reach the sender."""

    def __init__(self):
        self.key = os.urandom(32)
        self.last = None
        self.refresh = False
        self.count = 0

    def packet(self, seq):
        body = struct.pack("!Q", seq)
        return body + hmac.digest(self.key, body, "sha256")

    def datagram_received(self, data, addr):
        if len(data) != 40:
            return
        (seq,) = struct.unpack("!Q", data[:8])
        if not hmac.compare_digest(data, self.packet(seq)):
            return
        if self.last is not None:
            if seq <= self.last:
                return
            if seq - self.last >= 4:
                self.refresh = True
        self.last = seq

    def take(self):
        refresh, self.refresh = self.refresh, False
        return refresh

    async def emit(self, sock):
        while True:
            sock.sendto(self.packet(self.count))
            self.count += 1
            await asyncio.sleep(0.05)


def encoder():
    codec = av.CodecContext.create("libx264", "w")
    codec.width, codec.height = 640, 360
    codec.pix_fmt = "yuv420p"
    codec.thread_count = 1
    codec.time_base = Fraction(1, FPS)
    codec.framerate = Fraction(FPS, 1)
    codec.bit_rate = 1_000_000
    codec.options = {
        "tune": "zerolatency",
        "preset": "ultrafast",
        "profile": "baseline",
        "x264-params": "repeat-headers=1:scenecut=0:keyint=30:bframes=0",
    }
    codec.open()
    return codec


def picture(i):
    img = np.full((540, 640), 128, dtype=np.uint8)
    img[32:360] = 48
    x = (i * 9) % 560
    img[60:330, x : x + 80] = 192
    for cell in range(16):
        bit = (i >> (15 - cell)) & 1
        img[:32, cell * 40 : cell * 40 + 20] = 235 if bit else 16
        img[:32, cell * 40 + 20 : cell * 40 + 40] = 16 if bit else 235
    frame = av.VideoFrame.from_ndarray(img, format="yuv420p")
    frame.pts = i
    return frame


async def near_decode(stream, page, cipher):
    expected = None
    while True:
        try:
            header = await stream.readexactly(8)
        except asyncio.IncompleteReadError as exc:
            if exc.partial:
                raise
            return
        i, n = struct.unpack("!II", header)
        body = await stream.readexactly(n)
        payload = cipher.decrypt(body[:12], body[12:], header[:4])
        if i != expected and not payload[0]:
            continue
        expected = i + 1
        await page.evaluate(
            "args=>window.pushNear(args)",
            [i, bool(payload[0]), base64.b64encode(payload[1:]).decode()],
        )


async def shutdown(proc):
    if proc.returncode is None:
        proc.kill()
    await proc.wait()


async def start_turn(stack, *, roaming=False):
    turn = os.getenv("TURN_SERVER", "turnserver")
    with socket.socket() as listener:
        listener.bind((LOCAL, 0))
        turn_port = listener.getsockname()[1]
    credential = os.urandom(24).hex()
    tmp = Path(stack.enter_context(tempfile.TemporaryDirectory()))
    config = tmp / "turnserver.conf"
    config.write_text(
        "\n".join(
            [
                "listening-ip=127.0.0.1",
                "relay-ip=127.0.0.1",
                f"listening-port={turn_port}",
                "realm=mobility.local",
                "lt-cred-mech",
                f"user=lab:{credential}",
                "no-tls",
                "no-dtls",
                "no-cli",
                "no-udp",
                "no-multicast-peers",
                "relay-threads=1",
                "denied-peer-ip=0.0.0.0-255.255.255.255",
                "allowed-peer-ip=127.0.0.1-127.0.0.3" if roaming else "allowed-peer-ip=127.0.0.1",
                "allow-loopback-peers",
                "fingerprint",
                "log-file=stdout",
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
        stdout=asyncio.subprocess.DEVNULL,
        stderr=asyncio.subprocess.DEVNULL,
    )
    stack.push_async_callback(shutdown, relay)
    if relay.returncode is not None:
        raise RuntimeError("local TURN failed to start")
    return turn_port, credential


async def configure_turn(page, turn_port, credential):
    await page.add_init_script(
        """{
       const iceServers = ["""
        + json.dumps(
            {
                "urls": f"turn:127.0.0.1:{turn_port}?transport=tcp",
                "username": "lab",
                "credential": credential,
            }
        )
        + """];
       window.RTCPeerConnection = class extends RTCPeerConnection {
         constructor(conf) { super({...conf, iceServers, iceTransportPolicy:'relay'}); }
       };
    }"""
    )


async def run(args, lib):
    duration, blackouts = CASES[args.case]
    count = duration * FPS
    start = None

    def elapsed():
        return time.monotonic() - start if start else -10

    def down():
        t = elapsed()
        return any(a <= t < b for a, b in blackouts)

    async with AsyncExitStack() as stack:
        pw = await stack.enter_async_context(async_playwright())
        turn_port, credential = await start_turn(stack)
        browser = await pw.chromium.launch(executable_path=shutil.which("chromium"), headless=True)
        stack.push_async_callback(browser.close)
        page = await browser.new_page()
        await configure_turn(page, turn_port, credential)
        errors = []
        page.on("pageerror", lambda exc: errors.append(str(exc)))
        loop = asyncio.get_running_loop()
        pipes = []
        for _ in range(2):
            sock, pipe = await loop.create_datagram_endpoint(
                lambda: Pipe(down), local_addr=(LOCAL, 0)
            )
            stack.callback(sock.close)
            pipes.append(pipe)
        tail, near = pipes
        handoff = args.case.startswith("wifi_")
        if args.case == "rebind" or handoff:
            switched_ip = "127.0.0.2" if handoff else LOCAL
            start_switch, end_switch = (4.45, 14.45) if handoff else REBOUND
            for pipe in pipes:
                alt, _ = await loop.create_datagram_endpoint(
                    lambda pipe=pipe: ReturnPath(pipe), local_addr=(switched_ip, 0)
                )
                stack.callback(alt.close)
                pipe.alternate = alt
                pipe.rebound = lambda: start_switch <= elapsed() < end_switch
        pulse = Heartbeat()
        if args.heartbeat:
            receiver, _ = await loop.create_datagram_endpoint(lambda: pulse, local_addr=(LOCAL, 0))
            stack.callback(receiver.close)
            proxy, reverse = await loop.create_datagram_endpoint(
                lambda: Pipe(down), local_addr=(LOCAL, 0)
            )
            stack.callback(proxy.close)
            sender, _ = await loop.create_datagram_endpoint(
                asyncio.DatagramProtocol, remote_addr=(LOCAL, reverse.port)
            )
            stack.callback(sender.close)
            reverse.server = sender.get_extra_info("sockname")
            reverse.client = receiver.get_extra_info("sockname")
            pulse_task = asyncio.create_task(pulse.emit(sender))
            stack.callback(pulse_task.cancel)
        offers = []

        async def route(r):
            path = urlsplit(r.request.url).path
            if path == "/":
                return await r.fulfill(path=HERE / "mobility.html")
            if re.fullmatch(r"/[a-z0-9-]+\.js", path):
                return await r.fulfill(path=args.tailremote / "web" / path[1:])
            if path == "/api/offer":
                entry = [round(elapsed(), 4), not down()]
                offers.append(entry)
                await asyncio.sleep(HALF)
                if not entry[1] or down():
                    entry[1] = False
                    return await r.fulfill(status=503, json={"error": "offline"})
                offer = re.sub(r"(?m)^a=candidate:.*\r?\n", "", r.request.post_data_json["sdp"])
                answer = ct.create_string_buffer(65536)
                port = lib.answer_tail(offer.encode(), answer, len(answer))
                if port <= 0:
                    errors.append("TailRTC rejected offer")
                    return await r.fulfill(status=400, json={})
                tail.server = (LOCAL, port)
                sdp = re.sub(
                    r"(?m)^(a=candidate:\S+ 1 udp \d+ 127\.0\.0\.1 )\d+",
                    lambda m: m[1] + str(tail.port),
                    answer.value.decode(),
                )
                if f"127.0.0.1 {tail.port} typ host" not in sdp:
                    errors.append("no proxy candidate")
                    return await r.fulfill(status=400, json={})
                await asyncio.sleep(HALF)
                return await r.fulfill(json={"sdp": sdp, "sessionID": str(len(offers))})
            if r.request.method == "DELETE":
                return await r.fulfill(json={})
            await r.abort()

        await page.route("**/*", route)
        await page.goto("http://127.0.0.1/", wait_until="domcontentloaded", timeout=7000)
        if not await page.evaluate("!!window.begin"):
            raise RuntimeError(errors)
        await asyncio.wait_for(page.evaluate("window.begin()"), 8)
        rx_addr, tx_addr = free_port(), free_port()
        while tx_addr == rx_addr:
            tx_addr = free_port()

        key = AESGCM.generate_key(bit_length=256)

        async def endpoint(role, addr):
            proc = await asyncio.create_subprocess_exec(
                args.binary,
                role,
                str(count),
                f"{LOCAL}:{addr[1]}",
                f"{LOCAL}:{near.port}",
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
            )
            stack.push_async_callback(shutdown, proc)
            proc.stdin.write(transport_secret(key))
            await proc.stdin.drain()
            return proc

        # In the rebind test the receiver is the pinned native endpoint.
        if args.case in ("rebind", "wifi_host"):
            near.server, near.client = rx_addr, tx_addr
        else:
            near.server, near.client = tx_addr, rx_addr
        rx = await endpoint("recv", rx_addr)
        await asyncio.wait_for(rx.stderr.readuntil(b"ready\n"), 3)
        tx = await endpoint("stripe", tx_addr)
        cipher = AESGCM(key)
        refresh = asyncio.Event()

        async def feedback():
            while await tx.stdout.read(1) == b"K":
                refresh.set()

        listener_task = asyncio.create_task(feedback())
        stack.callback(listener_task.cancel)
        decode = asyncio.create_task(near_decode(rx.stdout, page, cipher))
        stack.callback(decode.cancel)
        near_codec, tail_codec = encoder(), encoder()
        start = time.monotonic()
        epoch = time.time() * 1000
        events = []
        requests = []
        for i in range(count):
            await asyncio.sleep(max(0, i / FPS - elapsed()))
            t = elapsed()
            frame = picture(i)
            if pulse.take() or refresh.is_set():
                refresh.clear()
                frame.pict_type = av.video.frame.PictureType.I
                requests.append(i)
            (packet,) = near_codec.encode(frame)
            frame.pict_type = av.video.frame.PictureType.NONE
            nonce = os.urandom(12)
            body = nonce + cipher.encrypt(
                nonce, bytes([packet.is_keyframe]) + bytes(packet), struct.pack("!I", i)
            )
            tx.stdin.write(struct.pack("!I", len(body)) + body)
            await tx.stdin.drain()
            if lib.take_refresh():
                frame.pict_type = av.video.frame.PictureType.I
            (packet,) = tail_codec.encode(frame)
            status = lib.send_tail(bytes(packet), packet.size, i * 3000, packet.is_keyframe)
            events.append([round(t * 1000, 2), packet.is_keyframe, status])
            if i % 90 == 89:
                print(
                    i,
                    await page.evaluate(
                        "[log.tail.length,log.near.length,log.states.at(-1)?.[1],log.errors]"
                    ),
                    errors,
                    flush=True,
                )
        await asyncio.sleep(0.8)
        await asyncio.wait_for(tx.wait(), 3)
        await asyncio.wait_for(decode, 4)
        await rx.wait()
        data = await page.evaluate("window.log")
        for name in ("states", "near", "tail", "errors"):
            for row in data[name]:
                row[0] = round(row[0] - epoch, 2)
        data.update(
            case=args.case,
            blackouts=blackouts,
            source=events,
            offers=offers,
            exceptions=errors,
            heartbeats=pulse.count,
            transport_feedback=True,
            rebound_packets=[p.changed for p in pipes],
            refresh=requests,
            packets=[[p.received, p.drops] for p in pipes],
            rx=(await rx.stderr.read()).decode(),
            tx=(await tx.stderr.read()).decode(),
        )
        args.output.write_text(json.dumps(data))
        print({k: v for k, v in data.items() if k not in ("near", "tail", "source")})
        if (
            errors
            or data["errors"]
            or not all(data[k] for k in ("near", "tail"))
            or rx.returncode
            or tx.returncode
        ):
            raise RuntimeError("incomplete session")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("tailremote", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("--case", choices=CASES, default="rail")
    p.add_argument("--binary", type=Path, default=BINARY)
    p.add_argument("--heartbeat", action="store_true")
    args = p.parse_args()
    if args.output.exists():
        p.error("output already exists")
    with tempfile.TemporaryDirectory() as tmp:
        lib = build(args.tailremote, Path(tmp))
        try:
            asyncio.run(run(args, lib))
        finally:
            lib.stop_tail()


if __name__ == "__main__":
    main()
