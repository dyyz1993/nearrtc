"""Exercise two-path striping with a four-second outage on path zero."""

import asyncio
import os
import struct
from contextlib import AsyncExitStack

from mobility import LOCAL, Pipe, free_port, shutdown
from video import BINARY


async def check():
    loop = asyncio.get_running_loop()
    count = 180
    secret = os.urandom(32)
    broken = False
    async with AsyncExitStack() as stack:
        pipes = []
        for i in range(2):
            sock, pipe = await loop.create_datagram_endpoint(
                lambda i=i: Pipe(lambda: broken and i == 0), local_addr=(LOCAL, 0)
            )
            stack.callback(sock.close)
            pipes.append(pipe)

        ports = set()

        def address():
            while (addr := free_port()) in ports:
                pass
            ports.add(addr)
            return addr

        async def endpoint(role):
            args = []
            for p in pipes:
                addr = address()
                if role == "recv":
                    p.client = addr
                else:
                    p.server = addr
                args.extend([f"{LOCAL}:{addr[1]}", f"{LOCAL}:{p.port}"])
            proc = await asyncio.create_subprocess_exec(
                BINARY,
                role,
                str(count),
                *args,
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
            )
            stack.push_async_callback(shutdown, proc)
            proc.stdin.write(secret)
            await proc.stdin.drain()
            return proc

        rx = await endpoint("recv")
        await rx.stderr.readuntil(b"ready\n")
        tx = await endpoint("stripe")

        async def output():
            seen = set()
            while header := await rx.stdout.read(8):
                index, length = struct.unpack("!II", header)
                if await rx.stdout.readexactly(length) != bytes([index]) * 1600:
                    raise RuntimeError(f"corrupt frame {index}")
                seen.add(index)
            return seen

        task = asyncio.create_task(output())
        stack.callback(task.cancel)
        start = loop.time()
        for i in range(count):
            await asyncio.sleep(max(0, start + i / 30 - loop.time()))
            broken = 30 <= i < 150
            # Exactly two fragments, normally one on each path.
            tx.stdin.write(struct.pack("!I", 1600) + bytes([i]) * 1600)
            await tx.stdin.drain()
        seen = await task
        if await tx.wait() or await rx.wait():
            raise RuntimeError("transport exited with errors")
        log = (await tx.stderr.read()).decode()
        print(log.strip())
        if not pipes[0].drops or pipes[1].drops or "path=0 resumed" not in log:
            raise RuntimeError("missing outage or resume")
        for begin, end in [(5, 25), (110, 145), (165, 180)]:
            complete = len(seen.intersection(range(begin, end)))
            print(f"frames [{begin},{end}) complete={complete}/{end - begin}")
            if complete != end - begin:
                raise RuntimeError("incomplete frames in a stable interval")


if __name__ == "__main__":
    asyncio.run(asyncio.wait_for(check(), 12))
