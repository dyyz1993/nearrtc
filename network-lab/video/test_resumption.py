import asyncio
import os
import socket
import unittest

from resumption import ENTRY, TTL, Directory, Endpoint, query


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
