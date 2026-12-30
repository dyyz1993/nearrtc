import asyncio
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
        self.assertGreater(span, 0.2)
        self.assertLess(span, 0.4)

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


class ForwarderTests(unittest.IsolatedAsyncioTestCase):
    async def test_forwards_to_the_peer_through_the_pacer(self):
        got = []
        loop = asyncio.get_running_loop()

        def receive(data, addr):
            got.append((loop.time(), data))

        peer, _ = await loop.create_datagram_endpoint(lambda: Socket(receive), local_addr=("127.0.0.1", 0))
        dest = peer.get_extra_info("sockname")
        forwarder = Forwarder(Shape(delay_ms=30), dest)
        local = await forwarder.bind()
        worker, _ = await loop.create_datagram_endpoint(asyncio.DatagramProtocol, local_addr=("127.0.0.1", 0))
        sent = loop.time()
        worker.sendto(b"media", local)
        await wait(100)
        self.assertEqual([data for _, data in got], [b"media"])
        self.assertGreaterEqual(got[0][0] - sent, 0.025)
        self.assertEqual(forwarder.stats()["out"], 1)
        forwarder.close()
        peer.close()
        worker.close()


if __name__ == "__main__":
    unittest.main()
