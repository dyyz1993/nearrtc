"""Control channel and clock probes between bench_sender and bench_viewer.

One TCP connection carries JSON lines. A message with an "op" is handled by
the handler registered for it; if it also has an "id" the handler's dict is
sent back as a reply with the same "id" (an exception becomes "error"). A
message without "op" is a reply and resolves the matching request.

Clock probes are the NTP four-timestamp exchange in monotonic milliseconds:
t1 sender at send, t2 viewer on receipt, t3 viewer at reply, t4 sender on
receipt of the reply. Only the sender keeps the samples.
"""

import asyncio
import inspect
import json
import sys
import time


# The viewer's final reply carries the whole trial (every frame row), so the
# line limit must be far above asyncio's 64 KiB default.
LIMIT = 64 << 20


def mono():
    return time.monotonic() * 1000


class ChannelError(RuntimeError):
    """The remote handler failed; the message is its exception."""


class Channel:
    def __init__(self, reader, writer):
        self.reader, self.writer = reader, writer
        self.handlers = {}
        self.pending = {}
        self.next_id = 0
        self.closed = asyncio.Event()
        self.task = None

    def on(self, op, handler):
        self.handlers[op] = handler

    async def start(self):
        self.task = asyncio.create_task(self.run())
        return self

    async def send(self, **msg):
        self.writer.write(json.dumps(msg).encode() + b"\n")
        await self.writer.drain()

    async def request(self, op, timeout=10, **fields):
        self.next_id += 1
        future = asyncio.get_running_loop().create_future()
        self.pending[self.next_id] = future
        await self.send(id=self.next_id, op=op, **fields)
        try:
            reply = await asyncio.wait_for(future, timeout)
        finally:
            self.pending.pop(self.next_id, None)
        if "error" in reply:
            raise ChannelError(reply["error"])
        return reply

    async def run(self):
        # Handlers run as tasks so a handler may itself issue a request on
        # this channel (the viewer's hello waits for a TailRemote offer that
        # travels back over the same connection) without deadlocking on the
        # reader loop.
        tasks = set()

        async def serve(msg, handler, mid):
            try:
                if not handler:
                    raise LookupError(f"no handler for {msg['op']}")
                result = handler(msg)
                if inspect.isawaitable(result):
                    result = await result
            except Exception as exc:  # reported to the requester, not raised
                print(f"{msg['op']} failed: {exc!r}", file=sys.stderr, flush=True)
                result = {"error": repr(exc)}
            if mid is not None:
                await self.send(id=mid, **result)

        def spawn(coroutine):
            task = asyncio.create_task(coroutine)
            tasks.add(task)
            task.add_done_callback(tasks.discard)

        try:
            while line := await self.reader.readline():
                msg = json.loads(line)
                if msg.get("op") == "probe":
                    # Stamp receipt before any await so t2 is the wire arrival.
                    msg["t2"] = mono()
                mid = msg.get("id")
                if "op" not in msg:
                    future = self.pending.get(mid)
                    if future and not future.done():
                        future.set_result(msg)
                    continue
                spawn(serve(msg, self.handlers.get(msg["op"]), mid))
        except (asyncio.IncompleteReadError, ConnectionError, json.JSONDecodeError):
            pass
        finally:
            self.closed.set()
            for task in tasks:
                task.cancel()
            for future in self.pending.values():
                if not future.done():
                    future.set_exception(ConnectionError("control channel closed"))
            self.pending.clear()


def trace_start(endpoint, role):
    """Log the peer address the directory hands to a worker when it starts."""
    original = endpoint.start

    async def start(epoch, peer):
        print(f"{mono() / 1000:.3f} {role} start peer={peer[0]}:{peer[1]}", file=sys.stderr, flush=True)
        await original(epoch, peer)

    endpoint.start = start


async def connect(addr):
    reader, writer = await asyncio.open_connection(*addr, limit=LIMIT)
    return await Channel(reader, writer).start()


async def probe(channel):
    """One sample [t1, t2, t3, t4] in ms; None when the viewer did not answer."""
    t1 = mono()
    reply = await channel.request("probe", timeout=3)
    t4 = mono()
    if "t3" in reply:
        return [t1, reply["t2"], reply["t3"], t4]
    return None


async def probe_forever(channel, out, interval=0.2):
    """Sample until the channel closes. Failed probes are skipped, not stored."""
    while not channel.closed.is_set():
        try:
            sample = await probe(channel)
        except (asyncio.TimeoutError, ConnectionError):
            sample = None
        if sample:
            out.append(sample)
        await asyncio.sleep(interval)


async def on_probe(msg):
    return {"t2": msg["t2"], "t3": mono()}
