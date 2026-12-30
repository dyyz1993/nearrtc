"""Smoke-test the real directory, desktop sender, viewer and decoder on loopback."""

import asyncio
import os
import socket
import sys
from contextlib import AsyncExitStack
from pathlib import Path

import av
import numpy as np

from check_restarts import stop, unused
from focus import HD, UHD


async def verify(
    rate,
    expected,
    settle=False,
    lean=False,
    eco=False,
    auto=False,
    quick=False,
    refill=None,
    replay=False,
    latest=False,
):
    env = {**os.environ, "NEARRTC_PAIR_KEY": os.urandom(32).hex()}
    directory = unused("127.0.0.1", socket.SOCK_STREAM)
    async with AsyncExitStack() as stack:

        async def spawn(role, *options):
            cmd = [sys.executable, "-B", Path(__file__).with_name("resumption.py"), role, directory]
            if role != "directory":
                cmd += ["--local", unused("127.0.0.1")]
            proc = await asyncio.create_subprocess_exec(
                *cmd,
                *options,
                env=env,
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
            )
            stack.push_async_callback(stop, proc)
            return proc

        await spawn("directory")
        rx = await spawn("viewer")
        extra = ["--desktop-kbps", str(rate)] if rate else []
        if latest:
            extra += ["--desktop-latest"]
        elif replay:
            extra += ["--desktop-replay"]
        elif quick:
            extra += ["--desktop-quick"]
            if refill is not None:
                extra += ["--desktop-refill-kbps", str(refill)]
        elif auto:
            extra += ["--desktop-auto"]
        elif eco:
            extra += ["--desktop-eco"]
        elif lean:
            extra += ["--desktop-lean"]
        elif settle:
            extra += ["--desktop-settle", "--protect"]
        tx = await spawn("sender", "--desktop-i420", *extra)

        async def read():
            decoder = av.CodecContext.create("h264", "r")
            count = 0
            while chunk := await rx.stdout.read(32768):
                for packet in decoder.parse(chunk):
                    for pic in decoder.decode(packet):
                        if (pic.width, pic.height) != expected:
                            raise RuntimeError("unexpected size")
                        count += 1
                        if count == 6:
                            return count
            raise EOFError("early viewer exit")

        task = asyncio.create_task(read())
        stack.callback(task.cancel)
        data = np.full((3240, 3840), 128, dtype=np.uint8)
        tick = 0
        async with asyncio.timeout(12):
            while not task.done():
                data[:160, :256] = 32 + (tick * 23) % 190
                tx.stdin.write(data.tobytes())
                await tx.stdin.drain()
                await asyncio.sleep(1 / 30)
                tick += 1
                if settle or lean or eco or auto or quick or replay or latest:
                    # A single input frame and an open, silent stdin must suffice.
                    await task
            label = (
                "latest"
                if latest
                else "replay"
                if replay
                else f"quick-{refill or 135}"
                if quick
                else rate or "auto"
            )
            print("desktop", label, expected, "decoded", await task)


if __name__ == "__main__":
    asyncio.run(verify(750, HD))
    asyncio.run(verify(None, UHD))
    asyncio.run(verify(550, HD, settle=True))
    asyncio.run(verify(300, HD, lean=True))
    asyncio.run(verify(265, HD, eco=True))
    asyncio.run(verify(None, HD, auto=True))
    asyncio.run(verify(None, HD, quick=True))
    asyncio.run(verify(None, HD, quick=True, refill=36))
    asyncio.run(verify(None, HD, replay=True))
    asyncio.run(verify(None, HD, latest=True))
