"""A single-pair rendezvous service and restartable H.264 transport supervisors.

The directory is stable and independent of both peers. Run on a trusted lab
network with a unique random secret per authorized pairing. No media is relayed.
"""

import argparse
import asyncio
import hmac
import json
import math
import os
import signal
import socket
import struct
import sys
import time
from contextlib import suppress
from pathlib import Path

from cryptography.hazmat.primitives.ciphers.aead import AESGCM

from sps import restrict
from video import BINARY, transport_secret

# IPv4 lab endpoints. The entry covers role, boot ID, advertised IP and port.
ENTRY = struct.Struct("!B16s4sH")
HEADER = struct.Struct("!IB")
# App records on the supervisor's stdio: a hardware encoder's access unit with
# a keyframe bit, so a native sender/viewer needs no encoder of its own.
RECORD = struct.Struct("!IB")
KEYFRAME = 1
HOLD = 2
ECO = 4
AUTO = 8
QUICK = 16
REPLAY = 32
DELAYED = 64
LIMIT = 2 * 1024 * 1024 - 64
TTL = 5


def mac(secret, purpose, data):
    return hmac.digest(secret, b"nearrtc/resume/v1/" + purpose + data, "sha256")


def address(text):
    ip, port = text.rsplit(":", 1)
    socket.inet_pton(socket.AF_INET, ip)
    if not 0 < int(port) <= 65535:
        raise ValueError("invalid port")
    return ip, int(port)


def display(pair):
    return f"{pair[0]}:{pair[1]}"


class PipeReader:
    """A read-only view of a pipe for av.open: no seek(), so PyAV treats it as a stream."""

    def __init__(self, raw):
        self.raw = raw

    def read(self, size=-1):
        return self.raw.read(size)


def read_record(stream):
    """One app record from a byte stream: (keyframe, access unit), or None at a clean EOF."""
    head = stream.read(RECORD.size)
    if not head:
        return None
    if len(head) < RECORD.size:
        raise ValueError("truncated record header")
    size, flags = RECORD.unpack(head)
    if not 0 < size <= LIMIT:
        raise ValueError("access unit size out of range")
    data = stream.read(size)
    if len(data) < size:
        raise ValueError("truncated access unit")
    return bool(flags & KEYFRAME), data


def write_record(out, key, data):
    out.write(RECORD.pack(len(data), KEYFRAME if key else 0) + data)
    out.flush()


async def stream_records(endpoint, source, out, refresh, worker):
    """Sender fed by app records; every record is one frame.

    The transport asks for an IDR through `refresh`; the encoder hears about it
    as a `K` line on stdout. Frames that arrive before the first pairing, or
    before the keyframe the receiver is waiting for, are dropped."""
    # Every frame carries the arm's flags. A hardware encoder has no hold
    # frames, but without the flags the receiver never enters auto mode: it
    # reports no link rate, so the controller cannot bound its target and the
    # worker never paces, and the latest arm's small-frame scheme stays off.
    eco = endpoint.protect in ("auto", "quick", "replay", "latest")

    async def requests():
        while True:
            await refresh.wait()
            refresh.clear()
            out.write(b"K\n")
            out.flush()

    # Not a TaskGroup: on Python 3.14.3 its exit hangs when it has to cancel
    # a waiter, which would keep the sender from ever stopping.
    requester = asyncio.create_task(requests())
    try:
        index = 0
        while True:
            if worker.done():
                worker.result()
            # Also inline, so a request made before the first read is answered
            # without waiting for the task to be scheduled.
            if refresh.is_set():
                refresh.clear()
                out.write(b"K\n")
                out.flush()
            record = await asyncio.to_thread(read_record, source)
            if record is None:
                break
            await endpoint.send(index, *record, eco=eco)
            index += 1
    finally:
        requester.cancel()
        with suppress(asyncio.CancelledError):
            await requester


class Directory:
    def __init__(self, secret):
        self.secret = secret
        self.entries = {}
        self.epoch = os.urandom(32)
        self.serial = 0
        self.latest = [-1, -1]

    def register(self, entry, serial, now):
        role, _, ip, port = ENTRY.unpack(entry)
        if role not in (0, 1) or not port or ip == bytes(4) or serial <= self.latest[role]:
            raise ValueError("invalid or stale registration")
        self.latest[role] = serial
        previous, seen = self.entries.get(role, (None, 0))
        if previous != entry or now - seen > TTL:
            self.epoch = os.urandom(32)
        self.entries[role] = entry, now
        peer, seen = self.entries.get(1 - role, (None, 0))
        if peer is None or now - seen > TTL:
            return bytes(32 + ENTRY.size)
        return self.epoch + peer

    async def handle(self, reader, writer):
        self.serial += 1
        serial = self.serial
        try:
            async with asyncio.timeout(3):
                challenge = os.urandom(32)
                writer.write(challenge)
                msg = await reader.readexactly(32 + ENTRY.size)
                tag = await reader.readexactly(32)
                if not hmac.compare_digest(tag, mac(self.secret, b"register", challenge + msg)):
                    return
                answer = self.register(msg[32:], serial, time.monotonic())
                writer.write(answer + mac(self.secret, b"answer", challenge + msg + answer))
                await writer.drain()
        except (TimeoutError, ValueError, ConnectionError, asyncio.IncompleteReadError):
            pass
        finally:
            writer.close()


async def query(secret, directory, sender, boot, advertised):
    async with asyncio.timeout(3):
        reader, writer = await asyncio.open_connection(*directory)
        try:
            challenge = await reader.readexactly(32)
            ip, port = advertised
            if ip == "0.0.0.0":
                ip = writer.get_extra_info("sockname")[0]
            msg = os.urandom(32) + ENTRY.pack(int(sender), boot, socket.inet_aton(ip), port)
            writer.write(msg + mac(secret, b"register", challenge + msg))
            answer = await reader.readexactly(32 + ENTRY.size)
            tag = await reader.readexactly(32)
            if not hmac.compare_digest(tag, mac(secret, b"answer", challenge + msg + answer)):
                raise ValueError("unauthenticated directory response")
            if answer == bytes(len(answer)):
                return None
            role, _, remote, port = ENTRY.unpack(answer[32:])
            if role == int(sender) or not port:
                raise ValueError("unexpected peer")
            return answer[:32], (socket.inet_ntoa(remote), port)
        finally:
            writer.close()


class Endpoint:
    """Fresh traffic keys and sequence spaces on every new pair or worker boot."""

    def __init__(
        self,
        secret,
        directory,
        sender,
        local,
        *,
        advertised=None,
        on_frame=None,
        on_refresh=None,
        on_report=None,
        on_sent=None,
        pace=False,
        protect=False,
        conceal=False,
        event=None,
        binary=BINARY,
    ):
        self.secret, self.directory, self.sender = secret, directory, sender
        self.local, self.advertised = local, advertised or (lambda: local)
        self.on_frame, self.on_refresh = on_frame, on_refresh
        self.event = event or (lambda name: print(name, file=sys.stderr, flush=True))
        self.binary = binary
        self.protect = protect
        # NEARRTC_LAB_CONCEAL: the viewer's gate lets records past a gap
        # through (the decoder papers over the missing picture) and its
        # receiver gives up on a missing record after 120 ms instead of the
        # replay budget.
        self.conceal = conceal and not sender
        self.concealed = 0
        self.on_report = on_report
        self.on_sent = on_sent
        # NEARRTC_PACE: the worker spreads each frame over the measured link.
        self.pace = pace
        self.sent_at = {}
        self.repaired = 0
        self.proc = self.reader = self.epoch = None
        self.ready = asyncio.Event()
        self.boot = os.urandom(16)
        self.complete = 0
        self.wait_key = True

    async def stop(self):
        self.ready.clear()
        proc, self.proc = self.proc, None
        self.epoch = None
        if proc:
            if proc.returncode is None:
                with suppress(ProcessLookupError):
                    proc.kill()
            if self.reader:
                self.reader.cancel()
                await asyncio.gather(self.reader, return_exceptions=True)
                self.reader = None
            if proc.stdout:
                await proc.stdout.read()
            await proc.wait()

    async def start(self, epoch, peer):
        await self.stop()
        key = mac(self.secret, b"media", epoch)
        self.defer_refresh_until = 0.0
        self.num = 0
        self.sent_at.clear()
        self.seen_media = False
        self.motion_run = 0
        self.cipher = AESGCM(key)
        self.wait_key = True
        mode = {
            False: "stripe",
            True: "protect",
            "light": "protect-light",
            "balanced": "protect-balanced",
            "auto": "protect-auto",
            "quick": "protect-quick",
            "replay": "protect-replay",
            "latest": "protect-replay",
        }[self.protect]
        env = None
        if self.on_report or self.pace or self.conceal:
            env = dict(os.environ)
            if self.on_report:
                env["NEARRTC_REPORT"] = "1"
            if self.pace:
                env["NEARRTC_PACE"] = "1"
            if self.conceal:
                env["NEARRTC_LAB_CONCEAL"] = "1"
        proc = await asyncio.create_subprocess_exec(
            self.binary,
            mode if self.sender else "recv-managed",
            "1000000",
            display(self.local),
            display(peer),
            env=env,
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
        )
        self.proc = proc
        proc.stdin.write(transport_secret(key))
        await proc.stdin.drain()
        if not self.sender:
            await asyncio.wait_for(proc.stderr.readuntil(b"ready\n"), 2)
        self.epoch = epoch
        self.reader = asyncio.create_task(self.consume(proc))
        self.event("media_started")
        self.ready.set()
        if self.sender and self.on_refresh:
            self.on_refresh()

    def feedback(self, now, number, total, ms, *extra):
        # If the first IDR was sent before the viewer socket bound, the
        # receiver has never seen media and its gap timer cannot run. Empty
        # authenticated reports can rearm a static source in this case.
        if number:
            self.seen_media = True
            sent = self.sent_at.get(number - 1)
            if sent is not None:
                self.on_report(ms, total, now - sent, *extra)
        elif (
            self.protect in ("auto", "quick", "replay", "latest")
            and not self.seen_media
            and self.on_refresh
            and 0 in self.sent_at
            and now - self.sent_at[0] >= 0.8
            and now >= self.defer_refresh_until
        ):
            self.defer_refresh_until = now + 1.0
            self.on_refresh()

    async def consume(self, proc):
        async def logs():
            acks = 0
            async for line in proc.stderr:
                if line.startswith(b"ack ") and self.on_report:
                    acks += 1
                    fields = line.split()[1:]
                    if self.pace and len(fields) == 4 and fields[3] != b"0":
                        # Every link-rate sample, to read the estimator's noise.
                        self.event("ack-sample ack " + line.decode().split("ack ", 1)[1].strip())
                    self.feedback(time.monotonic(), *map(int, fields))
                elif line.startswith(b"repaired="):
                    self.repaired += int(line.partition(b"=")[2])
                else:
                    self.event(line.decode().strip())

        task = asyncio.create_task(logs())
        try:
            if self.sender:
                while await proc.stdout.read(1) == b"K":
                    if self.on_refresh and time.monotonic() >= self.defer_refresh_until:
                        self.on_refresh()
                return
            expected = None
            indication = None
            while True:
                head = await proc.stdout.readexactly(8)
                num, size = struct.unpack("!II", head)
                data = await proc.stdout.readexactly(size)
                frame = self.cipher.decrypt(data[:12], data[12:], head[:4])
                self.complete += 1
                index, flags = HEADER.unpack_from(frame)
                key = bool(flags & KEYFRAME)
                if num != expected and not key:
                    # A record newer than the expected one is a gap the
                    # receiver gave up on; older, a late replay. Concealing
                    # lets the first kind go on: the decoder papers over the
                    # missing picture until the keyframe asked for arrives.
                    ahead = expected is not None and num > expected
                    if not (self.conceal and ahead):
                        continue
                    self.concealed += 1
                expected = num + 1
                await self.on_frame(index, key, frame[HEADER.size :])
                if flags & ECO:
                    held = expected if flags & HOLD else 0
                    if flags & AUTO:
                        held |= 1 << 31
                        if flags & QUICK:
                            held |= 1 << 30
                            if flags & REPLAY:
                                held |= 1 << 29
                                if flags & DELAYED:
                                    held |= 1 << 28
                    if indication != held:
                        proc.stdin.write(struct.pack("!I", held))
                        await proc.stdin.drain()
                        indication = held
        finally:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)

    async def run(self):
        try:
            while True:
                if self.proc and (self.proc.returncode is not None or self.reader.done()):
                    if self.reader.done():
                        with suppress(asyncio.IncompleteReadError):
                            self.reader.result()
                    await self.stop()
                    self.boot = os.urandom(16)
                    self.event("media_exited")
                try:
                    pair = await query(
                        self.secret, self.directory, self.sender, self.boot, self.advertised()
                    )
                except (OSError, TimeoutError, asyncio.IncompleteReadError, ValueError):
                    # A directory outage must never interrupt healthy media.
                    await asyncio.sleep(0.25)
                    continue
                if pair and pair[0] != self.epoch:
                    try:
                        await self.start(*pair)
                    except (OSError, TimeoutError, asyncio.IncompleteReadError):
                        await self.stop()
                        self.boot = os.urandom(16)
                        self.event("media_retry")
                await asyncio.sleep(0.20)
        finally:
            await self.stop()

    async def send(self, index, key, payload, *, eco=False, hold=False, wide=False):
        if not self.ready.is_set() or (self.wait_key and not key):
            return False
        if key:
            # The parameter sets ride with the keyframe, and this is the last
            # place that sees them in the clear: the worker only gets ciphertext.
            payload = restrict(payload)
        if len(payload) > LIMIT:
            raise ValueError("oversize access unit")
        flags = (KEYFRAME if key else 0) | (ECO if eco else 0) | (HOLD if eco and hold else 0)
        if eco and self.protect in ("auto", "quick", "replay", "latest"):
            flags |= AUTO
            if self.protect in ("quick", "replay", "latest"):
                flags |= QUICK
                if self.protect in ("replay", "latest"):
                    flags |= REPLAY
                if (
                    self.protect == "latest"
                    and not wide
                    and not hold
                    and not key
                    and len(payload) < 3000
                ):
                    flags |= DELAYED
        nonce = os.urandom(12)
        body = nonce + self.cipher.encrypt(
            nonce, HEADER.pack(index, flags) + payload, struct.pack("!I", self.num)
        )
        proc = self.proc
        try:
            if self.on_report:
                self.sent_at[self.num] = time.monotonic()
                self.sent_at.pop(self.num - 512, None)
            length = len(body)
            if self.protect in ("quick", "replay", "latest"):
                # Local framing bits only. Never alter the encrypted record.
                if flags & DELAYED:
                    length |= 1 << 29
                if key or hold:
                    length |= 1 << 30
                if hold and not key and self.motion_run >= 3:
                    length |= 1 << 31
                self.motion_run = 0 if key or hold else self.motion_run + 1
            proc.stdin.write(struct.pack("!I", length) + body)
            await proc.stdin.drain()
            if self.on_sent:
                self.on_sent(len(body))
        except (BrokenPipeError, ConnectionResetError):
            return False
        if self.proc is not proc:
            return False
        if key and eco and self.num:
            # Coalesce requests already in flight while the IDR traverses a
            # narrow link. The receiver retries while the gap persists.
            self.defer_refresh_until = time.monotonic() + 0.50
        self.num += 1
        self.wait_key = False
        return True


def fine_timer():
    """Windows ticks every 15.6 ms by default; asyncio sleeps round up to a tick,
    which turned the 30 fps pacing into a ~160 ms stall every few frames on
    nearo-win-3. Ask for 1 ms for this process (Windows 10 2004+ scopes it)."""
    if os.name == "nt":
        import ctypes

        ctypes.windll.winmm.timeBeginPeriod(1)


class ShapedEndpoint(Endpoint):
    """Sender whose datagrams pass through a local forwarder before the peer
    (the two-host bench's shaper, `multihost/shaper.py`). The forwarder exists
    before "hello"; the viewer's relay address is only known once the directory
    pairs the two, which is when start() fills it in."""

    def __init__(self, *args, shape=None, **kwargs):
        super().__init__(*args, **kwargs)
        self.shape = shape
        self.forwarder = None

    async def start(self, epoch, peer):
        await self.stop()
        if self.forwarder:
            self.forwarder.dest = peer
            peer = self.forwarder.address
        await super().start(epoch, peer)

    def close(self):
        if self.forwarder:
            self.forwarder.close()
            self.forwarder = None


async def main():
    fine_timer()
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("role", choices=("directory", "sender", "viewer"))
    p.add_argument("directory", type=address)
    p.add_argument("--local", type=address)
    p.add_argument(
        "--conceal",
        action="store_true",
        help="viewer: records past a gap go on to the decoder and a missing one is "
        "given up after 120 ms, instead of waiting for the next keyframe",
    )
    p.add_argument(
        "--reserve", action="store_true", help="cap live video at 9.6 Mbps for transport headroom"
    )
    p.add_argument(
        "--protect",
        action="store_true",
        help="two parity fragments per group, one on small frames with --desktop-settle",
    )
    p.add_argument(
        "--adaptive-i420", action="store_true", help="paced 2560x1440 60Hz raw I420 stdin"
    )
    p.add_argument(
        "--desktop-i420",
        action="store_true",
        help="paced UHD 30 Hz I420 with motion-only pixelation",
    )
    p.add_argument(
        "--desktop-kbps", type=int, help="lock to a desktop video budget instead of feedback"
    )
    p.add_argument(
        "--desktop-long-gop", action="store_true", help="use 4 s desktop GOP and 333 ms VBV"
    )
    p.add_argument(
        "--desktop-settle",
        action="store_true",
        help="long GOP with active idle refinement on a paced desktop stream",
    )
    p.add_argument(
        "--desktop-lean",
        action="store_true",
        help="enable balanced protection and Main profile below 375 video kbps (requires updated viewer)",
    )
    p.add_argument(
        "--desktop-eco",
        action="store_true",
        help="bound active idle refinement, implies --desktop-lean and requires updated viewer",
    )
    p.add_argument(
        "--desktop-auto",
        action="store_true",
        help="adapt a single 1080p stream to feedback and spend spare capacity on idle detail (requires updated viewer)",
    )
    p.add_argument(
        "--desktop-quick",
        action="store_true",
        help="enable automatic desktop mode with temporal repair and early pause protection (both endpoints must be updated)",
    )
    p.add_argument(
        "--desktop-refill-kbps",
        type=int,
        help="limit slow refinement credit in quick mode (1..135 kbps, default 135)",
    )
    p.add_argument(
        "--desktop-fast-cap",
        type=int,
        help="ceiling on the recovered rate in quick mode (245..4500 kbps, default 4500)",
    )
    p.add_argument(
        "--desktop-replay",
        action="store_true",
        help="recover short bursts with a bounded motion history, implies --desktop-quick (update both endpoints)",
    )
    p.add_argument(
        "--desktop-latest",
        action="store_true",
        help="use staggered motion repair on weak links (requires updated endpoints)",
    )
    p.add_argument(
        "--avcc",
        action="store_true",
        help="sender: stdin records '!IB' + access unit from a hardware encoder (bit 0 = keyframe); "
        "IDR requests come back as 'K' lines on stdout; uses the replay arm unless --arm says otherwise",
    )
    p.add_argument(
        "--arm",
        choices=("quick", "replay", "latest"),
        help="sender with --avcc: protection arm (default replay), the same arms as the lab bench",
    )
    p.add_argument(
        "--shape",
        help="sender: user-space path shaper on this host, e.g. 'delay=0,loss=1,rate=1000,queue=230' "
        "(same syntax as the two-host bench); the worker and the viewer's relay only talk to it",
    )
    p.add_argument(
        "--rate-control",
        type=int,
        metavar="KBPS",
        help="sender with --avcc: pick the encoder's bitrate from the receiver reports, up to this ceiling; "
        "the target comes back as 'B <kbps>' lines on stdout (it starts at --start-kbps)",
    )
    p.add_argument(
        "--start-kbps",
        type=int,
        help="sender with --rate-control: target until the reports move it (default 2500)",
    )
    p.add_argument(
        "--records",
        action="store_true",
        help="viewer: stdout records '!IB' + access unit instead of the bare stream",
    )
    args = p.parse_args()
    if args.desktop_latest:
        args.desktop_replay = True
    if args.desktop_replay:
        args.desktop_quick = True
    if args.desktop_refill_kbps is not None and (
        not args.desktop_quick or not 1 <= args.desktop_refill_kbps <= 135
    ):
        p.error("--desktop-refill-kbps requires --desktop-quick and a value in 1..135")
    if args.desktop_fast_cap is not None and (
        not args.desktop_quick or not 245 <= args.desktop_fast_cap <= 4500
    ):
        p.error("--desktop-fast-cap requires --desktop-quick and a value in 245..4500")
    if args.desktop_quick:
        args.desktop_auto = True
    controller = None
    if args.desktop_auto:
        if args.desktop_kbps is not None:
            p.error("choose either --desktop-auto or --desktop-kbps")
        from refine import Refinement

        controller = Refinement(
            quick=args.desktop_quick,
            replay=args.desktop_replay,
            latest=args.desktop_latest,
            refill_kbps=args.desktop_refill_kbps or 135,
            **({"fast_cap_kbps": args.desktop_fast_cap} if args.desktop_fast_cap else {}),
        )
        args.desktop_kbps = controller.base_rate
        args.desktop_eco = True
    if args.desktop_eco:
        args.desktop_lean = True
    if args.desktop_lean:
        args.desktop_settle = True
        args.protect = True
    if args.desktop_settle:
        args.desktop_long_gop = True
    if args.desktop_i420 and args.adaptive_i420:
        p.error("select a single raw video input")
    if (args.desktop_kbps is not None or args.desktop_long_gop) and not args.desktop_i420:
        p.error("desktop options require --desktop-i420")
    if args.desktop_kbps is not None and not 100 <= args.desktop_kbps <= 50000:
        p.error("desktop video budget out of range")
    if args.reserve and not args.adaptive_i420:
        p.error("--reserve requires --adaptive-i420")
    if args.avcc and (
        args.role != "sender"
        or args.adaptive_i420
        or args.desktop_i420
        or args.protect
        or args.desktop_quick
        or args.desktop_replay
        or args.desktop_latest
    ):
        p.error("--avcc is a sender input: no other input or protection option, --arm picks the arm")
    if (args.arm or args.shape) and not args.avcc:
        p.error("--arm and --shape go with the sender's --avcc")
    if (args.rate_control is not None or args.start_kbps is not None) and not args.avcc:
        p.error("--rate-control and --start-kbps go with the sender's --avcc")
    budget = None
    if args.rate_control is not None:
        from refine import Budget

        try:
            budget = Budget(args.rate_control, start_kbps=args.start_kbps or 2500)
        except ValueError as error:
            p.error(f"--rate-control: {error}")
        if args.start_kbps is not None and not 300 <= args.start_kbps <= args.rate_control:
            p.error("--start-kbps must be 300..the --rate-control ceiling")
    if args.records and args.role != "viewer":
        p.error("--records is a viewer output")
    if args.role != "sender" and (args.protect or args.adaptive_i420 or args.desktop_i420):
        p.error("encoding options require the sender")
    secret = bytes.fromhex(os.environ.pop("NEARRTC_PAIR_KEY", ""))
    if len(secret) != 32:
        p.error("NEARRTC_PAIR_KEY must contain a random 32-byte hex pairing secret")
    if args.role == "directory":
        server = await asyncio.start_server(Directory(secret).handle, *args.directory)
        async with server:
            await server.serve_forever()
    elif not args.local:
        p.error("--local is required for a media endpoint")
    else:

        async def receive(index, key, data):
            if args.records:
                write_record(sys.stdout.buffer, key, data)
            else:
                sys.stdout.buffer.write(data)
                sys.stdout.buffer.flush()

        refresh = asyncio.Event()
        if args.adaptive_i420 or args.desktop_i420:
            from motion import Motion, stream_raw

            motion = Motion(live=True, reserve=args.reserve)
        protection = args.protect
        if args.avcc:
            protection = args.arm or "replay"
        elif controller:
            protection = (
                "latest"
                if args.desktop_latest
                else "replay"
                if args.desktop_replay
                else "quick"
                if args.desktop_quick
                else "auto"
            )
        elif args.desktop_lean:
            protection = "balanced"
        elif args.protect and args.desktop_settle:
            protection = "light"
        shape = None
        if args.shape:
            sys.path.insert(0, str(Path(__file__).resolve().parent / "multihost"))
            from shaper import Forwarder, Shape

            try:
                shape = Shape.parse(args.shape)
            except ValueError as error:
                p.error(f"--shape: {error}")
        endpoint = ShapedEndpoint(
            secret,
            args.directory,
            args.role == "sender",
            args.local,
            pace=budget is not None,
            shape=shape,
            on_frame=receive,
            protect=protection,
            conceal=args.conceal,
            on_report=budget.report
            if budget
            else controller.report
            if controller
            else motion.report
            if args.adaptive_i420 or (args.desktop_i420 and not args.desktop_kbps)
            else None,
            on_sent=budget.sent if budget else None,
            on_refresh=refresh.set
            if args.adaptive_i420 or args.desktop_i420 or args.avcc
            else None,
        )
        if args.role == "viewer":
            await endpoint.run()
        elif args.avcc:
            if shape:
                endpoint.forwarder = Forwarder(shape, endpoint.local)
                forwarder_at = await endpoint.forwarder.bind()
                # The viewer is told to return to the forwarder: a report that
                # reaches the worker from any other address moves the worker's
                # peer there (path validation) and the media would skip the shaper.
                endpoint.advertised = lambda: endpoint.forwarder.address
                endpoint.event(f"shaper {shape} forwarder {display(forwarder_at)}")

            def shaper_stats():
                if endpoint.forwarder:
                    endpoint.event("shaper-stats " + json.dumps(dict(endpoint.forwarder.stats(), shape=str(shape))))

            async def budget_lines():
                ticks = 0
                while True:
                    await asyncio.sleep(0.25)
                    kbps = budget.poll()
                    if kbps:
                        endpoint.event(f"budget {kbps} kbps: {budget.reason}")
                        out = sys.stdout.buffer
                        out.write(f"B {kbps}\n".encode())
                        out.flush()
                    # Twice a second, what the controller sees: the inputs to
                    # the next decision, for reading a limit cycle afterwards.
                    ticks += 1
                    if ticks % 2 == 0:
                        endpoint.event(
                            f"budget-state age_ms={budget.last_age * 1000:.0f} floor_ms={budget.floor * 1000 if budget.floor < math.inf else -1:.0f} "
                            f"sample={budget.last_sample} samples={budget.samples} capacity={budget.capacity} hot={budget.hot} target={budget.target}"
                        )

            main_task = asyncio.current_task()

            def stop(*_):
                # Cancel the main task so the finally below prints the counters.
                main_task.cancel()

            loop = asyncio.get_running_loop()
            with suppress(NotImplementedError, AttributeError):
                loop.add_signal_handler(signal.SIGTERM, stop)
                loop.add_signal_handler(signal.SIGINT, stop)
            poller = asyncio.create_task(budget_lines()) if budget else None
            worker = asyncio.create_task(endpoint.run())
            tasks = [worker] + ([poller] if poller else [])
            try:
                await stream_records(endpoint, sys.stdin.buffer, sys.stdout.buffer, refresh, worker)
            finally:
                for task in tasks:
                    task.cancel()
                await asyncio.gather(*tasks, return_exceptions=True)
                shaper_stats()
                endpoint.close()
        else:
            import av

            worker = asyncio.create_task(endpoint.run())
            try:
                if args.desktop_i420:
                    from focus import stream_desktop

                    await stream_desktop(
                        endpoint,
                        motion,
                        refresh,
                        worker,
                        args.desktop_kbps,
                        args.desktop_long_gop,
                        args.desktop_settle,
                        args.desktop_lean,
                        args.desktop_eco,
                        controller,
                    )
                    return
                if args.adaptive_i420:
                    await stream_raw(endpoint, motion, refresh, worker)
                    return
                # Demux a paced Annex B stream without stalling directory
                # refresh or restart detection when the source goes idle.
                # PyAV calls seek() on whatever it is given and a pipe cannot:
                # on Windows that aborts av.open (EINVAL), so hand it an
                # object that only reads.
                stream = await asyncio.to_thread(
                    av.open,
                    PipeReader(sys.stdin.buffer),
                    format="h264",
                    options={"probesize": "32768", "analyzeduration": "1"},
                )
                with stream:
                    packets = enumerate(stream.demux(video=0))
                    while (item := await asyncio.to_thread(next, packets, None)) is not None:
                        i, packet = item
                        if worker.done():
                            worker.result()
                        if packet.size:
                            await endpoint.send(i, packet.is_keyframe, bytes(packet))
            finally:
                worker.cancel()
                await asyncio.gather(worker, return_exceptions=True)


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except asyncio.CancelledError:
        # A SIGTERM / SIGINT the sender turned into an orderly shutdown: the
        # counters are already out, and the stdin reader thread is still
        # blocked in read(), so leave without waiting for it.
        sys.stderr.flush()
        os._exit(0)
