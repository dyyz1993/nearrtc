import asyncio
import os
import unittest

from multihost.shaper import Forwarder, Pacer, Shape, Socket


def wait(ms):
    return asyncio.sleep(ms / 1000)


class ShapeTests(unittest.TestCase):
    def test_parse_str_and_tag(self):
        shape = Shape.parse("delay=155, loss=1, rate=500, queue=400", seed=7)
        self.assertEqual((shape.delay_ms, shape.loss, shape.rate_kbps, shape.queue_ms), (155.0, 1.0, 500.0, 400.0))
        self.assertEqual(shape.seed, 7)
        self.assertEqual(str(shape), "delay=155,loss=1,queue=400,rate=500")
        self.assertEqual(shape.tag(), "d155-l1-r500")
        self.assertTrue(shape.shaped)
        self.assertFalse(Shape().shaped)
        self.assertEqual(Shape.parse("rate=none").rate_kbps, None)

    def test_parse_rejects_bad_items(self):
        for text in ("delay", "delay=-1", "loss=101", "rate=-5", "queue=0", "speed=1"):
            with self.assertRaises(ValueError, msg=text):
                Shape.parse(text)

    def test_phases_narrow_or_black_out_from_a_given_second(self):
        shape = Shape.parse("delay=155,rate=3000+at5:rate=500+at8:rate=0", seed=2)
        self.assertEqual(shape.phases, [(5.0, {"delay": None, "loss": None, "rate": 500.0}), (8.0, {"delay": None, "loss": None, "rate": 0.0})])
        self.assertEqual(str(shape), "delay=155,loss=0,queue=230,rate=3000 + at5:rate=500 + at8:rate=0")
        self.assertEqual(shape.tag(), "d155-l0-r3000-at5r500-at8r0")
        self.assertEqual(Shape.parse(str(shape), seed=2).phases, shape.phases)
        self.assertTrue(Shape.parse("+at1:loss=3").shaped)
        # Unarmed: the base applies everywhere.
        self.assertEqual(shape.at(1000.0), (0.155, 0.0, 3000.0, False))
        shape.arm(100.0)
        self.assertEqual(shape.at(104.9), (0.155, 0.0, 3000.0, False))
        self.assertEqual(shape.at(105.0), (0.155, 0.0, 500.0, False))
        self.assertEqual(shape.at(108.0), (0.155, 0.0, None, True))
        # A later phase can lift the cap again.
        lifted = Shape.parse("rate=3000+at5:rate=0+at5.12:rate=none")
        lifted.arm(0.0)
        self.assertEqual(lifted.at(5.06), (0.0, 0.0, None, True))
        self.assertEqual(lifted.at(5.12), (0.0, 0.0, None, False))
        self.assertEqual(str(lifted), "delay=0,loss=0,queue=230,rate=3000 + at5:rate=0 + at5.12:rate=none")
        self.assertEqual(lifted.tag(), "d0-l0-r3000-at5r0-at5.12rn")
        for text in ("rate=500+at5:rate=100+at3:rate=1", "rate=500+at5:", "rate=500+5:rate=1", "+at1:loss=101"):
            with self.assertRaises(ValueError, msg=text):
                Shape.parse(text)


class PacerTests(unittest.IsolatedAsyncioTestCase):
    async def test_rate_spaces_datagrams(self):
        loop = asyncio.get_running_loop()
        arrivals = []
        pacer = Pacer(Shape(rate_kbps=1000, queue_ms=1000), lambda data: arrivals.append((loop.time(), data)))
        for i in range(30):
            pacer.push(bytes(1000))
        await wait(400)
        span = arrivals[-1][0] - arrivals[0][0]
        self.assertEqual(len(arrivals), 30)
        self.assertEqual(pacer.stats()["out"], 30)
        # (1000 + 28) bytes * 8 at 1 Mbit/s is 8.2 ms per datagram; the last one leaves ~29 spacings later.
        # Windows may round each 8 ms wait up to one 15.6 ms timer tick.
        self.assertGreater(span, 0.2)
        self.assertLess(span, 0.6 if os.name == "nt" else 0.4)

    async def test_delay_holds_every_datagram(self):
        loop = asyncio.get_running_loop()
        arrivals = []
        pacer = Pacer(Shape(delay_ms=80), lambda data: arrivals.append(loop.time()))
        start = loop.time()
        pacer.push(b"a")
        pacer.push(b"b")
        await wait(120)
        self.assertEqual(len(arrivals), 2)
        self.assertGreaterEqual(arrivals[0] - start, 0.075)
        self.assertLess(arrivals[1] - start, 0.12)

    async def test_loss_is_drawn_per_datagram(self):
        pacer = Pacer(Shape(loss=20, seed=3), lambda data: None)
        for _ in range(2000):
            pacer.push(b"x")
        stats = pacer.stats()
        self.assertEqual(pacer.stats()["in"], 2000)
        self.assertGreater(stats["lost"], 280)
        self.assertLess(stats["lost"], 520)

    async def test_backlog_over_the_queue_limit_is_dropped(self):
        pacer = Pacer(Shape(rate_kbps=200, queue_ms=50), lambda data: None)
        for _ in range(60):
            pacer.push(bytes(1000))
        await wait(50)
        stats = pacer.stats()
        self.assertGreater(stats["overflow"], 0)
        self.assertEqual(stats["out"] + stats["overflow"] + len(pacer.queue), 60)  # one is still queued
        self.assertLessEqual(stats["peak_backlog_ms"], 50 + 41.2)  # one datagram is 41 ms at 200 kbit/s
        pacer.close()

    async def test_close_cancels_pending_delivery(self):
        pacer = Pacer(Shape(delay_ms=100), lambda data: self.fail("sent after close"))
        pacer.push(b"a")
        pacer.close()
        await wait(150)

    async def test_blackout_phase_drops_and_narrowing_phase_slows(self):
        loop = asyncio.get_running_loop()
        arrivals = []
        shape = Shape.parse("rate=2000,queue=3000+at0.1:rate=200+at0.25:rate=0")
        pacer = Pacer(shape, lambda data: arrivals.append(loop.time()))
        shape.arm(loop.time())
        for _ in range(60):
            pacer.push(bytes(1000))
            await wait(5)
        stats = pacer.stats()
        # Everything pushed after 0.25 s is blacked out; before that, 4.1 ms then 41 ms spacing.
        self.assertGreater(stats["blackout"], 0)
        self.assertEqual(stats["blackout"] + stats["out"] + stats["overflow"] + len(pacer.queue), 60)
        early = [b - a for a, b in zip(arrivals, arrivals[1:]) if b - a < 0.02]
        late = [b - a for a, b in zip(arrivals, arrivals[1:]) if b - a >= 0.02]
        self.assertTrue(early and late)
        # Windows timers tick every 15.6 ms unless raised, so a 4 ms spacing
        # can read as one tick there; the point is early << late, not 4 ms.
        self.assertLess(sum(early) / len(early), 0.02 if os.name == "nt" else 0.012)
        self.assertGreater(sum(late) / len(late), 0.03)


class ForwarderTests(unittest.IsolatedAsyncioTestCase):
    async def test_worker_and_peer_only_see_the_forwarder(self):
        worker_got, peer_got = [], []
        loop = asyncio.get_running_loop()
        worker, _ = await loop.create_datagram_endpoint(
            lambda: Socket(lambda data, addr: worker_got.append((loop.time(), data, addr))),
            local_addr=("127.0.0.1", 0),
        )
        peer, _ = await loop.create_datagram_endpoint(
            lambda: Socket(lambda data, addr: peer_got.append((loop.time(), data, addr))),
            local_addr=("127.0.0.1", 0),
        )
        forwarder = Forwarder(Shape(delay_ms=30), worker.get_extra_info("sockname"))
        local = await forwarder.bind()
        forwarder.dest = peer.get_extra_info("sockname")
        sent = loop.time()
        worker.sendto(b"media", local)
        peer.sendto(b"pulse", local)
        await wait(120)
        self.assertEqual([data for _, data, _ in peer_got], [b"media"])
        self.assertGreaterEqual(peer_got[0][0] - sent, 0.025)
        self.assertEqual([data for _, data, _ in worker_got], [b"pulse"])
        # Both sides see the forwarder as their only peer.
        self.assertEqual((peer_got[0][2], worker_got[0][2]), (local, local))
        stats = forwarder.stats()
        self.assertEqual(stats["host_to_viewer"]["out"], 1)
        self.assertEqual(stats["viewer_to_host"]["out"], 1)
        forwarder.close()
        worker.close()
        peer.close()

    async def test_worker_traffic_is_held_until_the_peer_is_known(self):
        peer_got = []
        loop = asyncio.get_running_loop()
        peer, _ = await loop.create_datagram_endpoint(
            lambda: Socket(lambda data, addr: peer_got.append(data)), local_addr=("127.0.0.1", 0)
        )
        worker, _ = await loop.create_datagram_endpoint(asyncio.DatagramProtocol, local_addr=("127.0.0.1", 0))
        forwarder = Forwarder(Shape(), worker.get_extra_info("sockname"))
        local = await forwarder.bind()
        worker.sendto(b"early", local)
        await wait(30)
        self.assertEqual(peer_got, [])
        self.assertEqual(forwarder.stats()["host_to_viewer"], {"in": 1, "out": 0, "unsent": 1, "lost": 0, "blackout": 0, "overflow": 0, "bits": 264, "peak_backlog_ms": 0.0})
        forwarder.close()
        worker.close()
        peer.close()

    async def test_tailremote_learns_both_ends_as_they_appear(self):
        # The host port is known after the first answer, the page's relay after
        # the page writes: until then nothing is dropped, only held.
        host_got, page_got = [], []
        loop = asyncio.get_running_loop()
        page, _ = await loop.create_datagram_endpoint(
            lambda: Socket(lambda data, addr: page_got.append((data, addr))), local_addr=("127.0.0.1", 0)
        )
        host, _ = await loop.create_datagram_endpoint(
            lambda: Socket(lambda data, addr: host_got.append((data, addr))), local_addr=("127.0.0.1", 0)
        )
        forwarder = Forwarder(Shape(delay_ms=20), None, listen="127.0.0.1")
        local = await forwarder.bind()
        # The host's first probe goes out before the page is known: held as unsent.
        host.sendto(b"stun-host", local)
        await wait(60)
        self.assertEqual(page_got, [])
        self.assertEqual(forwarder.stats()["host_to_viewer"]["unsent"], 1)
        forwarder.host = host.get_extra_info("sockname")
        page.sendto(b"stun-page", local)
        host.sendto(b"dtls", local)
        await wait(120)
        self.assertEqual([data for data, _ in host_got], [b"stun-page"])
        self.assertEqual(host_got[0][1], local)
        self.assertEqual([data for data, _ in page_got], [b"dtls"])
        self.assertEqual(page_got[0][1], local)
        self.assertEqual(forwarder.dest, page.get_extra_info("sockname"))
        self.assertEqual(forwarder.stats()["viewer_to_host"]["out"], 1)
        self.assertEqual(forwarder.stats()["host_to_viewer"]["out"], 1)
        forwarder.close()
        host.close()
        page.close()


if __name__ == "__main__":
    unittest.main()
