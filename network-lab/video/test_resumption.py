import asyncio
import io
import os
import socket
import struct
import sys
import unittest
from types import SimpleNamespace
from unittest import mock

from cryptography.hazmat.primitives.ciphers.aead import AESGCM

from resumption import (
    AUTO,
    DELAYED,
    ECO,
    ENTRY,
    HEADER,
    KEYFRAME,
    LIMIT,
    QUICK,
    RECORD,
    REPLAY,
    TTL,
    Directory,
    Endpoint,
    query,
    read_record,
    stream_records,
    write_record,
)
from video import BINARY


def entry(role, host=1, boot=b"A"):
    return ENTRY.pack(role, boot * 16, socket.inet_aton(f"127.0.0.{host}"), 21000 + role)


class StartupTests(unittest.TestCase):
    def test_empty_pulses_rearm_only_until_first_media(self):
        refresh = asyncio.Event()
        reports = []
        tx = Endpoint(
            b"",
            None,
            True,
            None,
            protect="auto",
            on_refresh=refresh.set,
            on_report=lambda *args: reports.append(args),
        )
        tx.seen_media = False
        tx.defer_refresh_until = 0
        tx.sent_at[0] = 1.0
        tx.feedback(1.5, 0, 0, 15)
        self.assertFalse(refresh.is_set())
        tx.feedback(1.9, 0, 0, 75)
        self.assertTrue(refresh.is_set())
        refresh.clear()
        tx.feedback(2.1, 0, 0, 135)
        self.assertFalse(refresh.is_set())
        tx.feedback(2.5, 1, 900, 195, 500)
        self.assertEqual(reports, [(195, 900, 1.5, 500)])
        tx.feedback(4.5, 0, 0, 5)
        self.assertFalse(refresh.is_set())


class RegistrationTest(unittest.TestCase):
    def test_key_rotation_and_lease_expiry(self):
        directory = Directory(os.urandom(32))
        blank = bytes(32 + ENTRY.size)
        self.assertEqual(directory.register(entry(0), 1, 0), blank)
        a = directory.register(entry(1), 2, 0)
        b = directory.register(entry(0), 3, 1)
        self.assertEqual(a[:32], b[:32])
        self.assertEqual(b[32:], entry(1))
        # Address changes and same-address reboots each require a new key.
        c = directory.register(entry(0, 2), 4, 2)
        self.assertNotEqual(c[:32], b[:32])
        d = directory.register(entry(1, boot=b"B"), 5, 2)
        self.assertNotEqual(c[:32], d[:32])
        with self.assertRaises(ValueError):
            directory.register(entry(1), 2, 3)
        self.assertEqual(directory.register(entry(0, 2), 6, 3 + TTL), blank)
        e = directory.register(entry(1, boot=b"B"), 7, 3 + TTL)
        self.assertNotEqual(d[:32], e[:32])

    def test_invalid_address_does_not_replace_peer(self):
        directory = Directory(os.urandom(32))
        for invalid in (
            entry(2),
            ENTRY.pack(1, b"a" * 16, bytes(4), 9999),
            entry(0)[:-2] + bytes(2),
        ):
            with self.assertRaises(ValueError):
                directory.register(invalid, 1, 1)
        self.assertFalse(directory.entries)


class QueryTest(unittest.IsolatedAsyncioTestCase):
    async def test_both_addresses_change_and_directory_restarts(self):
        key = os.urandom(32)
        epochs = set()
        for _ in range(2):
            directory = Directory(key)
            server = await asyncio.start_server(directory.handle, "127.0.0.1", 0)
            async with server:
                address = server.sockets[0].getsockname()

                async def lookup(role, n, address=address):
                    return await query(key, address, role, bytes(16), (f"127.0.0.{n}", 10000 + n))

                with self.assertRaises(asyncio.IncompleteReadError):
                    await query(os.urandom(32), address, False, bytes(16), ("127.0.0.1", 1024))
                self.assertFalse(directory.entries)
                self.assertIsNone(await lookup(0, 1))
                first, _ = await lookup(1, 1)
                await lookup(1, 2)
                last, peer = await lookup(0, 3)
                other, old = await lookup(1, 2)
                self.assertEqual(last, other)
                self.assertEqual(peer, ("127.0.0.2", 10002))
                self.assertEqual(old, ("127.0.0.3", 10003))
                epochs.update([first, last])
        self.assertEqual(len(epochs), 4)


class RecordTests(unittest.IsolatedAsyncioTestCase):
    def test_record_roundtrip_and_truncation(self):
        out = io.BytesIO()
        write_record(out, True, b"idr")
        write_record(out, False, b"delta")
        data = out.getvalue()
        self.assertEqual(RECORD.unpack_from(data), (3, KEYFRAME))
        stream = io.BytesIO(data)
        self.assertEqual(read_record(stream), (True, b"idr"))
        self.assertEqual(read_record(stream), (False, b"delta"))
        self.assertIsNone(read_record(stream))
        with self.assertRaises(ValueError):
            read_record(io.BytesIO(data[:3]))  # truncated header
        with self.assertRaises(ValueError):
            read_record(io.BytesIO(RECORD.pack(0, 0)))  # empty unit
        short = io.BytesIO(data + RECORD.pack(9, 0) + b"ab")  # header promises 9 bytes, 2 follow
        read_record(short)
        read_record(short)
        with self.assertRaises(ValueError):
            read_record(short)

    async def test_records_become_frames_and_idr_requests_reach_stdout(self):
        class Fake:
            protect = "latest"

            def __init__(self):
                self.frames = []

            async def send(self, index, key, data, **flags):
                self.frames.append((index, key, data, flags))
                return True

        endpoint, out = Fake(), io.BytesIO()
        refresh = asyncio.Event()
        refresh.set()  # a request the receiver made before the first record
        source = io.BytesIO()
        for key, unit in ((True, b"idr"), (False, b"p"), (False, b"q")):
            write_record(source, key, unit)
        source.seek(0)
        await stream_records(
            endpoint, source, out, refresh, asyncio.get_running_loop().create_future()
        )
        # On an arm every record carries the arm's flags: the receiver reads
        # its mode from them, and only in auto mode does it report the link rate.
        self.assertEqual(
            endpoint.frames,
            [(0, True, b"idr", {"eco": True}), (1, False, b"p", {"eco": True}), (2, False, b"q", {"eco": True})],
        )
        self.assertEqual(out.getvalue(), b"K\n")
        self.assertFalse(refresh.is_set())

    async def test_records_without_an_arm_carry_no_flags(self):
        class Fake:
            protect = False

            def __init__(self):
                self.frames = []

            async def send(self, index, key, data, **flags):
                self.frames.append(flags)
                return True

        source = io.BytesIO()
        write_record(source, True, b"idr")
        source.seek(0)
        endpoint = Fake()
        await stream_records(
            endpoint, source, io.BytesIO(), asyncio.Event(), asyncio.get_running_loop().create_future()
        )
        self.assertEqual(endpoint.frames, [{"eco": False}])

    async def test_the_arm_flags_reach_the_frame_header(self):
        """The receiver reads the mode from the frame header: the auto bit
        makes it measure the link rate, and only the latest arm's small delta
        frames are delayed (sent with a diagonal check)."""
        for protect, expected in (
            ("latest", [KEYFRAME | ECO | AUTO | QUICK | REPLAY, ECO | AUTO | QUICK | REPLAY | DELAYED]),
            ("replay", [KEYFRAME | ECO | AUTO | QUICK | REPLAY, ECO | AUTO | QUICK | REPLAY]),
            ("quick", [KEYFRAME | ECO | AUTO | QUICK, ECO | AUTO | QUICK]),
            (False, [KEYFRAME, 0]),
        ):
            with self.subTest(protect=protect):
                written = []

                class Pipe:
                    def write(self, data):
                        written.append(data)

                    async def drain(self):
                        pass

                tx = Endpoint(b"", None, True, None, protect=protect)
                tx.ready.set()
                tx.num = 0
                tx.cipher = AESGCM(bytes(32))
                tx.proc = SimpleNamespace(stdin=Pipe(), returncode=None)
                eco = bool(protect)
                self.assertTrue(await tx.send(0, True, b"\x00\x00\x00\x01key", eco=eco))
                self.assertTrue(await tx.send(1, False, b"\x00\x00\x00\x01delta", eco=eco))
                flags = [
                    HEADER.unpack_from(tx.cipher.decrypt(body[:12], body[12:], struct.pack("!I", num)))[1]
                    for num, body in enumerate(data[4:] for data in written)
                ]
                self.assertEqual(flags, expected)

    async def test_conceal_lets_records_past_a_gap_through_but_not_a_late_replay(self):
        """Without the switch everything after a lost record waits for the next
        keyframe. Concealing, the records past the gap go on (the decoder
        papers over the missing picture); a late replay of the gap, and every
        record before the first keyframe, are still held."""
        cipher = AESGCM(os.urandom(32))
        eco = ECO | AUTO | QUICK | REPLAY

        class Worker:
            """The receiver's stdout: `num ‖ size ‖ nonce ‖ ciphertext ‖ tag`."""

            def __init__(self, records):
                self.source = io.BytesIO()
                for num, flags in records:
                    nonce = os.urandom(12)
                    head = struct.pack("!II", num, 0)
                    data = nonce + cipher.encrypt(nonce, HEADER.pack(num, flags), head[:4])
                    self.source.write(struct.pack("!II", num, len(data)) + data)
                self.source.seek(0)
                self.written = b""

            def write(self, data):
                self.written += data

            async def drain(self):
                pass

            async def readexactly(self, n):
                data = self.source.read(n)
                if len(data) < n:
                    raise asyncio.IncompleteReadError(data, n - len(data))
                return data

            def __aiter__(self):
                return self

            async def __anext__(self):
                raise StopAsyncIteration

        async def run(conceal, records):
            shown = []

            async def on_frame(index, key, data):
                shown.append(index)

            endpoint = Endpoint(
                b"", None, False, None, protect="replay", conceal=conceal, on_frame=on_frame
            )
            endpoint.cipher = cipher
            worker = Worker(records)
            endpoint.proc = SimpleNamespace(stdout=worker, stdin=worker, stderr=worker)
            with self.assertRaises(asyncio.IncompleteReadError):
                await endpoint.consume(endpoint.proc)
            return shown, endpoint.concealed

        key, delta = KEYFRAME | eco, eco
        cases = [
            # A lost record then more deltas: held for the next keyframe, or let through.
            ([(0, key), (2, delta), (3, delta), (4, key), (5, delta)], [0, 4, 5], [0, 2, 3, 4, 5], 1),
            # A late replay of the gap is not fed once the decoder moved on.
            ([(0, key), (2, delta), (1, delta), (3, delta)], [0, 1], [0, 2, 3], 1),
            # Nothing plays before the first keyframe.
            ([(1, delta), (2, delta)], [], [], 0),
        ]
        for records, strict, concealed, count in cases:
            with self.subTest(records=[num for num, _ in records]):
                self.assertEqual((await run(False, records))[0], strict)
                self.assertEqual(await run(True, records), (concealed, count))

    async def test_only_a_concealing_viewer_passes_the_switch_to_its_worker(self):
        class Pipe:
            def write(self, data):
                pass

            async def drain(self):
                pass

            async def readuntil(self, marker):
                return b"ready\n"

            def __aiter__(self):
                return self

            async def __anext__(self):
                raise StopAsyncIteration

        class Stdout:
            async def readexactly(self, n):
                raise asyncio.IncompleteReadError(b"", n)

            async def read(self, n):
                return b""

        for sender, conceal, expected in ((False, True, "1"), (True, True, None), (False, False, None)):
            with self.subTest(sender=sender, conceal=conceal):
                endpoint = Endpoint(
                    b"",
                    None,
                    sender,
                    ("127.0.0.1", 2),
                    protect="replay",
                    conceal=conceal,
                    event=lambda name: None,
                )
                seen = {}

                async def spawn(*args, env=None, **kwargs):
                    seen["env"] = env
                    return SimpleNamespace(
                        stdin=Pipe(), stdout=Stdout(), stderr=Pipe(), returncode=None
                    )

                with mock.patch.object(asyncio, "create_subprocess_exec", spawn):
                    await endpoint.start(bytes(32), ("127.0.0.1", 1))
                endpoint.reader.cancel()
                await asyncio.gather(endpoint.reader, return_exceptions=True)
                self.assertEqual(seen["env"] and seen["env"].get("NEARRTC_LAB_CONCEAL"), expected)

    async def test_worker_failure_stops_the_pump(self):
        class Fake:
            protect = "replay"

            async def send(self, index, key, data, **flags):
                return True

        worker = asyncio.get_running_loop().create_future()
        worker.set_exception(OSError("media_exited"))
        source = io.BytesIO()
        write_record(source, True, b"idr")
        with self.assertRaises(OSError):
            await stream_records(Fake(), source, io.BytesIO(), asyncio.Event(), worker)


class SentHookTests(unittest.IsolatedAsyncioTestCase):
    async def test_each_access_unit_handed_to_the_worker_reaches_the_controller(self):
        sent = []
        tx = Endpoint(b"", None, True, None, protect="replay", on_sent=sent.append)
        tx.ready.set()
        tx.num = 0
        tx.cipher = AESGCM(bytes(32))

        class Pipe:
            def __init__(self, fail=False):
                self.fail = fail
                self.written = []

            def write(self, data):
                if self.fail:
                    raise BrokenPipeError
                self.written.append(len(data))

            async def drain(self):
                pass

        tx.proc = SimpleNamespace(stdin=Pipe(), returncode=None)
        self.assertTrue(await tx.send(0, True, b"\x00\x00\x00\x01key"))
        self.assertTrue(await tx.send(1, False, b"\x00\x00\x00\x01delta"))
        # The encrypted unit's size (nonce, tag, header, payload), no framing bits.
        self.assertEqual(sent, [12 + 16 + HEADER.size + 7, 12 + 16 + HEADER.size + 9])
        # 4-byte length, nonce, tag, header, payload.
        self.assertEqual(tx.proc.stdin.written, [4 + 12 + 16 + HEADER.size + 7, 4 + 12 + 16 + HEADER.size + 9])
        tx.proc = SimpleNamespace(stdin=Pipe(fail=True), returncode=None)
        self.assertFalse(await tx.send(2, False, b"\x00\x00\x00\x01delta"))
        self.assertEqual(len(sent), 2)


    async def test_worker_gets_report_and_pace_from_the_endpoint(self):
        seen = []

        class In:
            def write(self, data):
                pass

            async def drain(self):
                pass

        class Out:
            async def read(self, count=None):
                return b""

        class Proc:
            stdin, stdout = In(), Out()
            stderr = None
            returncode = None

            def kill(self):
                self.returncode = -9

            async def wait(self):
                return self.returncode

        async def spawn(*args, **kwargs):
            seen.append(kwargs.get("env"))
            return Proc()

        original = asyncio.create_subprocess_exec
        asyncio.create_subprocess_exec = spawn
        try:
            plain = Endpoint(b"", None, True, ("127.0.0.1", 45780), protect="replay")
            await plain.start(b"\x00" * 32, ("127.0.0.1", 1))
            await plain.stop()
            paced = Endpoint(b"", None, True, ("127.0.0.1", 45780), protect="replay", on_report=lambda *args: None, pace=True)
            await paced.start(b"\x00" * 32, ("127.0.0.1", 1))
            await paced.stop()
        finally:
            asyncio.create_subprocess_exec = original
        self.assertIsNone(seen[0])
        self.assertEqual(seen[1]["NEARRTC_REPORT"], "1")
        self.assertEqual(seen[1]["NEARRTC_PACE"], "1")


@unittest.skipUnless(BINARY.exists(), "release worker not built")
class RecordLoopbackTests(unittest.IsolatedAsyncioTestCase):
    async def test_records_cross_the_real_transport(self):
        """Opaque access units in app records: every frame after the first IDR
        that follows the pairing arrives, in order, with its keyframe bit."""
        await self.loopback()

    async def test_shaped_sender_goes_through_the_forwarder(self):
        """With --shape the worker talks to a local forwarder (no loss here, so
        the frames still arrive whole) and the sender reports the forwarder and
        its counters."""
        await self.loopback("--shape", "delay=10,loss=0,rate=50000", shaped=True)

    async def loopback(self, *sender_extra, shaped=False):
        key = os.urandom(32).hex()
        directory = Directory(bytes.fromhex(key))
        server = await asyncio.start_server(directory.handle, "127.0.0.1", 0)
        async with server:
            at = server.sockets[0].getsockname()
            env = {**os.environ, "NEARRTC_PAIR_KEY": key}

            def port():
                with socket.socket() as probe:
                    probe.bind(("127.0.0.1", 0))
                    return probe.getsockname()[1]

            local = [port(), port()]
            while local[0] == local[1]:
                local[1] = port()
            viewer = await asyncio.create_subprocess_exec(
                sys.executable,
                "-B",
                "resumption.py",
                "viewer",
                f"127.0.0.1:{at[1]}",
                "--local",
                f"127.0.0.1:{local[0]}",
                "--records",
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.DEVNULL,
                env=env,
            )
            sender = await asyncio.create_subprocess_exec(
                sys.executable,
                "-B",
                "resumption.py",
                "sender",
                f"127.0.0.1:{at[1]}",
                "--local",
                f"127.0.0.1:{local[1]}",
                "--avcc",
                *sender_extra,
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.DEVNULL,
                stderr=asyncio.subprocess.PIPE if shaped else asyncio.subprocess.DEVNULL,
                env=env,
            )
            frames = [
                (index % 7 == 0, struct.pack("!I", index) + os.urandom(1 + index % 5 * 700))
                for index in range(400)
            ]
            def index_of(record):
                return struct.unpack("!I", record[1][:4])[0]

            async def next_record(stream):
                # `read_record` for an asyncio pipe: the same `!IB` header.
                length, flags = RECORD.unpack(await stream.readexactly(RECORD.size))
                return bool(flags & KEYFRAME), await stream.readexactly(length)

            async def feed():
                # At a live pace: frames before the pairing are dropped, and a
                # burst would be gone before the viewer shows up.
                for is_key, unit in frames:
                    sender.stdin.write(RECORD.pack(len(unit), KEYFRAME if is_key else 0) + unit)
                    await sender.stdin.drain()
                    await asyncio.sleep(0.01)

            received = []
            feeder = asyncio.create_task(feed())
            try:
                async with asyncio.timeout(60):
                    while True:
                        record = await next_record(viewer.stdout)
                        received.append(record)
                        if index_of(record) == len(frames) - 1:
                            break
            finally:
                feeder.cancel()
                # SIGTERM lets a shaped sender print its counters on the way out.
                sender.terminate()
                viewer.kill()
                waits = [asyncio.create_task(proc.wait()) for proc in (sender, viewer)]
                await asyncio.wait(waits, timeout=5)
                sender.kill()  # only if the orderly exit above did not end it
                await asyncio.gather(sender.wait(), viewer.wait(), feeder, return_exceptions=True)
                reported = (await sender.stderr.read()).decode() if shaped else ""
            if shaped:
                self.assertIn("shaper delay=10,loss=0", reported)
                stats = next((line for line in reported.splitlines() if line.startswith("shaper-stats ")), "")
                # The datagrams really went through it (the worker's peer never migrated).
                self.assertRegex(stats, r'"host_to_viewer": \{"in": [1-9]\d*')
            first = index_of(received[0])
            self.assertTrue(received[0][0])
            self.assertGreaterEqual(len(received), 200)
            for offset, (is_key, unit) in enumerate(received):
                self.assertEqual(unit, frames[first + offset][1])
                self.assertEqual(is_key, frames[first + offset][0])
