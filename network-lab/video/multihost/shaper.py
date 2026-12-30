"""User-space path shaping for the two-host bench: one-way delay, loss and a rate cap.

The fleet's Linux boxes are containers whose kernel has neither sch_netem nor
sch_tbf, so the bench carries its own shaper. On the sender, the worker and
the viewer's relay only ever talk to a local forwarder bound to the host
address, which paces, delays and drops both directions. The control channel
and the clock probes are not shaped, so the clock fit keeps measuring the
real path.
"""

import asyncio
import math
import socket
from collections import deque


def show(value):
    """A phase value for the shape string: inf is a lifted cap."""
    return "none" if value == math.inf else f"{value:g}"


OVERHEAD = 28  # IP + UDP, the same wire accounting as the single-host Link
TICK = 0.00085  # do not turn a scheduler pause into a burst at the socket
BATCH = 8


class Socket(asyncio.DatagramProtocol):
    def __init__(self, callback):
        self.datagram_received = callback


class Shape:
    """delay ms one way, loss percent per datagram, rate kbit/s cap, queue ms of backlog."""

    def __init__(self, delay_ms=0.0, loss=0.0, rate_kbps=None, queue_ms=230.0, seed=0, phases=()):
        self.delay_ms, self.loss, self.rate_kbps, self.queue_ms, self.seed = (
            delay_ms,
            loss,
            rate_kbps,
            queue_ms,
            seed,
        )
        # (seconds after arm(), overrides): "rate=3000+at5:rate=500+at8:rate=0"
        # narrows the path at 5 s and blacks it out from 8 s.
        self.phases = list(phases)
        self.t0 = None

    @classmethod
    def parse(cls, text, seed=0):
        base, *later = (part.strip() for part in text.split("+"))
        fields = {"delay": 0.0, "loss": 0.0, "rate": None, "queue": 230.0}
        cls._items(base or "", fields)
        phases = []
        previous = -1.0
        for part in later:
            head, _, body = part.partition(":")
            if not head.startswith("at") or not body:
                raise ValueError(f"bad shape phase: {part!r}")
            start = float(head[2:])
            if start <= previous:
                raise ValueError(f"shape phases must move forward: {part!r}")
            previous = start
            over = {"delay": None, "loss": None, "rate": None}
            cls._items(body, over, allow_empty_rate=False)
            if all(value is None for value in over.values()):
                raise ValueError(f"empty shape phase: {part!r}")
            phases.append((start, over))
        shape = cls(fields["delay"], fields["loss"], fields["rate"], fields["queue"], seed, phases)
        if shape.delay_ms < 0 or not 0 <= shape.loss <= 100 or shape.queue_ms <= 0:
            raise ValueError(f"bad shape: {text!r}")
        if shape.rate_kbps is not None and shape.rate_kbps <= 0:
            raise ValueError(f"bad shape: {text!r}")
        for _, over in phases:
            if (over["delay"] is not None and over["delay"] < 0) or (
                over["loss"] is not None and not 0 <= over["loss"] <= 100
            ):
                raise ValueError(f"bad shape phase: {text!r}")
        return shape

    @staticmethod
    def _items(text, fields, allow_empty_rate=True):
        for item in filter(None, (part.strip() for part in text.split(","))):
            key, _, value = item.partition("=")
            if key not in fields or not value:
                raise ValueError(f"bad shape item: {item!r}")
            if key == "rate":
                if value in ("none", "0"):
                    # No cap in the base; inside a phase "none" lifts the cap
                    # again and "0" blacks the path out.
                    if allow_empty_rate:
                        fields[key] = None
                    else:
                        fields[key] = math.inf if value == "none" else 0.0
                else:
                    fields[key] = float(value)
            else:
                fields[key] = float(value)

    def arm(self, now):
        """Start the phase clock; call when the trial starts."""
        self.t0 = now

    def at(self, now):
        """Effective (delay seconds, loss %, rate kbit/s or None, blackout) at loop time now."""
        delay, loss, rate = self.delay_ms, self.loss, self.rate_kbps
        if self.t0 is not None:
            elapsed = now - self.t0
            for start, over in self.phases:
                if elapsed >= start:
                    delay = over["delay"] if over["delay"] is not None else delay
                    loss = over["loss"] if over["loss"] is not None else loss
                    rate = over["rate"] if over["rate"] is not None else rate
        return delay / 1000, loss, (rate if rate and rate != math.inf else None), rate == 0

    @property
    def shaped(self):
        return bool(self.delay_ms or self.loss or self.rate_kbps or self.phases)

    def __str__(self):
        text = f"delay={self.delay_ms:g},loss={self.loss:g},queue={self.queue_ms:g}"
        text += f",rate={self.rate_kbps:g}" if self.rate_kbps else ""
        for start, over in self.phases:
            text += f" + at{start:g}:" + ",".join(
                f"{key}={show(value)}" for key, value in over.items() if value is not None
            )
        return text

    def tag(self):
        """Short file-name suffix, e.g. d155-l1-r500, plus -at5r500 per phase."""
        text = f"d{self.delay_ms:g}-l{self.loss:g}"
        text += f"-r{self.rate_kbps:g}" if self.rate_kbps else ""
        for start, over in self.phases:
            text += f"-at{start:g}" + "".join(
                f"{key[0]}{'n' if value == math.inf else f'{value:g}'}"
                for key, value in over.items()
                if value is not None
            )
        return text


class Pacer:
    """Datagrams leave spaced by bits/rate after a fixed delay; loss is drawn per datagram."""

    def __init__(self, shape, send, seed=None):
        import random

        self.shape, self.send = shape, send
        self.rng = random.Random(shape.seed if seed is None else seed)
        self.queue = deque()  # (leave_at, data)
        self.due = 0.0  # pacer time of the last admission
        self.handle = None
        self.counts = {
            "in": 0,
            "out": 0,
            "unsent": 0,
            "lost": 0,
            "blackout": 0,
            "overflow": 0,
            "bits": 0,
            "peak_backlog_ms": 0.0,
        }

    def push(self, data):
        loop = asyncio.get_running_loop()
        now = loop.time()
        self.counts["in"] += 1
        delay, loss, rate_kbps, blackout = self.shape.at(now)
        if blackout:
            self.counts["blackout"] += 1
            return
        if loss and self.rng.random() * 100 < loss:
            self.counts["lost"] += 1
            return
        if rate_kbps:
            # Check the backlog before admitting, or a dropped datagram would
            # still push the pacer further behind.
            backlog = (self.due - now) * 1000
            self.counts["peak_backlog_ms"] = max(self.counts["peak_backlog_ms"], backlog)
            if backlog > self.shape.queue_ms:
                self.counts["overflow"] += 1
                return
            bits = (len(data) + OVERHEAD) * 8
            self.due = max(now, self.due) + bits / (rate_kbps * 1000)
        else:
            self.due = now
        self.counts["bits"] += (len(data) + OVERHEAD) * 8
        self.queue.append((self.due + delay, data))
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
            # send() returns False when there is nowhere to send yet.
            self.counts["unsent" if self.send(data) is False else "out"] += 1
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
    """Both directions, on the sender's side.

    The worker learns its peer from the source of the first return packet, so
    a one-way forwarder in front of it is bypassed: the worker keeps sending
    straight to the viewer's relay. Here the forwarder binds the host address,
    the viewer is told to return to it, and the worker only ever sees it.
    TailRemote's host port is only known after its first answer and the page's
    relay only after the page writes: both may be None at construction."""

    def __init__(self, shape, host, dest=None, listen=None):
        self.host, self.dest = host, dest  # our worker's address, the viewer's relay
        self.listen = listen  # bind here when the host address is not known yet
        self.transport = self.address = None
        self.out = Pacer(shape, self.to_viewer)  # host -> viewer
        # Same shape and phase clock, its own loss draws.
        self.back = Pacer(shape, self.to_host, seed=shape.seed + 1)  # viewer -> host

    async def bind(self):
        loop = asyncio.get_running_loop()
        self.transport, _ = await loop.create_datagram_endpoint(
            lambda: Socket(self.receive), local_addr=(self.listen or self.host[0], 0)
        )
        self.transport.get_extra_info("socket").setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2**21)
        self.address = self.transport.get_extra_info("sockname")
        return self.address

    def receive(self, data, addr):
        if self.host is None or addr == self.host:
            self.out.push(data)
            return
        if self.dest is None:
            # TailRemote: the page's relay is whoever first writes to the forwarder.
            self.dest = addr
        self.back.push(data)

    def to_viewer(self, data):
        if not (self.dest and self.transport and not self.transport.is_closing()):
            return False
        self.transport.sendto(data, self.dest)

    def to_host(self, data):
        if self.transport and not self.transport.is_closing():
            self.transport.sendto(data, self.host)

    def stats(self):
        return {"host_to_viewer": self.out.stats(), "viewer_to_host": self.back.stats()}

    def close(self):
        self.out.close()
        self.back.close()
        if self.transport:
            self.transport.close()
            self.transport = None
