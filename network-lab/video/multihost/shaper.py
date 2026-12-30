"""User-space path shaping for the two-host bench: one-way delay, loss and a rate cap.

The fleet's Linux boxes are containers whose kernel has neither sch_netem nor
sch_tbf, so the bench carries its own shaper. The sender's worker sends to a
local forwarder that paces, delays and drops before the real peer (host ->
viewer); the viewer's TURN last hop pushes its datagrams through the same
pacer before the TURN client (viewer -> host). The control channel and the
clock probes are not shaped, so the clock fit keeps measuring the real path.
"""

import asyncio
import socket
from collections import deque

OVERHEAD = 28  # IP + UDP, the same wire accounting as the single-host Link
TICK = 0.00085  # do not turn a scheduler pause into a burst at the socket
BATCH = 8


class Socket(asyncio.DatagramProtocol):
    def __init__(self, callback):
        self.datagram_received = callback


class Shape:
    """delay ms one way, loss percent per datagram, rate kbit/s cap, queue ms of backlog."""

    def __init__(self, delay_ms=0.0, loss=0.0, rate_kbps=None, queue_ms=230.0, seed=0):
        self.delay_ms, self.loss, self.rate_kbps, self.queue_ms, self.seed = (
            delay_ms,
            loss,
            rate_kbps,
            queue_ms,
            seed,
        )

    @classmethod
    def parse(cls, text, seed=0):
        fields = {"delay": 0.0, "loss": 0.0, "rate": None, "queue": 230.0}
        for item in filter(None, (part.strip() for part in text.split(","))):
            key, _, value = item.partition("=")
            if key not in fields or not value:
                raise ValueError(f"bad shape item: {item!r}")
            fields[key] = None if key == "rate" and value in ("none", "0") else float(value)
        shape = cls(fields["delay"], fields["loss"], fields["rate"], fields["queue"], seed)
        if shape.delay_ms < 0 or not 0 <= shape.loss <= 100 or shape.queue_ms <= 0:
            raise ValueError(f"bad shape: {text!r}")
        if shape.rate_kbps is not None and shape.rate_kbps <= 0:
            raise ValueError(f"bad shape: {text!r}")
        return shape

    @property
    def shaped(self):
        return bool(self.delay_ms or self.loss or self.rate_kbps)

    def __str__(self):
        text = f"delay={self.delay_ms:g},loss={self.loss:g},queue={self.queue_ms:g}"
        return text + (f",rate={self.rate_kbps:g}" if self.rate_kbps else "")

    def tag(self):
        """Short file-name suffix, e.g. d155-l1-r500."""
        text = f"d{self.delay_ms:g}-l{self.loss:g}"
        return text + (f"-r{self.rate_kbps:g}" if self.rate_kbps else "")


class Pacer:
    """Datagrams leave spaced by bits/rate after a fixed delay; loss is drawn per datagram."""

    def __init__(self, shape, send):
        import random

        self.shape, self.send = shape, send
        self.rng = random.Random(shape.seed)
        self.queue = deque()  # (leave_at, data)
        self.due = 0.0  # pacer time of the last admission
        self.handle = None
        self.counts = {"in": 0, "out": 0, "lost": 0, "overflow": 0, "bits": 0, "peak_backlog_ms": 0.0}

    def push(self, data):
        loop = asyncio.get_running_loop()
        now = loop.time()
        self.counts["in"] += 1
        if self.shape.loss and self.rng.random() * 100 < self.shape.loss:
            self.counts["lost"] += 1
            return
        if self.shape.rate_kbps:
            # Check the backlog before admitting, or a dropped datagram would
            # still push the pacer further behind.
            backlog = (self.due - now) * 1000
            self.counts["peak_backlog_ms"] = max(self.counts["peak_backlog_ms"], backlog)
            if backlog > self.shape.queue_ms:
                self.counts["overflow"] += 1
                return
            bits = (len(data) + OVERHEAD) * 8
            self.due = max(now, self.due) + bits / (self.shape.rate_kbps * 1000)
        else:
            self.due = now
        self.counts["bits"] += (len(data) + OVERHEAD) * 8
        self.queue.append((self.due + self.shape.delay_ms / 1000, data))
        if self.handle is None:
            self.schedule(max(self.queue[0][0], now + 0.0005))

    def schedule(self, at):
        self.handle = asyncio.get_running_loop().call_at(at, self.drain)

    def drain(self):
        self.handle = None
        loop = asyncio.get_running_loop()
        now = loop.time()
        for _ in range(BATCH):
            if not self.queue or self.queue[0][0] > now + 0.0005:
                break
            _, data = self.queue.popleft()
            self.counts["out"] += 1
            self.send(data)
        if self.queue:
            self.schedule(max(self.queue[0][0], loop.time() + TICK))

    def stats(self):
        return dict(self.counts, peak_backlog_ms=round(self.counts["peak_backlog_ms"], 1))

    def close(self):
        if self.handle:
            self.handle.cancel()
            self.handle = None
        self.queue.clear()


class Forwarder:
    """Host -> viewer: the worker sends here, the pacer sends to the real peer."""

    def __init__(self, shape, dest):
        self.dest = dest
        self.transport = None
        self.pacer = Pacer(shape, self.send)

    async def bind(self, listen="127.0.0.1"):
        loop = asyncio.get_running_loop()
        self.transport, _ = await loop.create_datagram_endpoint(
            lambda: Socket(self.receive), local_addr=(listen, 0)
        )
        self.transport.get_extra_info("socket").setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2**21)
        return self.transport.get_extra_info("sockname")

    def receive(self, data, addr):
        self.pacer.push(data)

    def send(self, data):
        if self.transport and not self.transport.is_closing():
            self.transport.sendto(data, self.dest)

    def stats(self):
        return self.pacer.stats()

    def close(self):
        self.pacer.close()
        if self.transport:
            self.transport.close()
            self.transport = None
