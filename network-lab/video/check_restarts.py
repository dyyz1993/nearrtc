"""Crash and re-launch both H.264 supervisors without resetting the pairing secret."""

import asyncio
import os
import socket
import sys
from contextlib import AsyncExitStack
from pathlib import Path

import av

from resumption import display


def unused(ip, kind=socket.SOCK_DGRAM):
    with socket.socket(socket.AF_INET, kind) as sock:
        sock.bind((ip, 0))
        return display(sock.getsockname())


def fresh_pair():
    """Two fresh local addresses for the "address changed" boot.

    Linux and Windows let a process bind 127.0.0.2 / 127.0.0.3; macOS has only
    127.0.0.1 on lo0, so there the change is a new port on the same address.
    """
    try:
        return unused("127.0.0.2"), unused("127.0.0.3")
    except OSError:
        sender, viewer = unused("127.0.0.1"), unused("127.0.0.1")
        while sender == viewer:
            viewer = unused("127.0.0.1")
        return sender, viewer


async def stop(proc):
    if proc.returncode is None:
        proc.kill()
    await proc.communicate()


async def run():
    secret = os.urandom(32).hex()
    directory = unused("127.0.0.1", socket.SOCK_STREAM)
    script = Path(__file__).with_name("resumption.py")
    async with AsyncExitStack() as stack:

        async def spawn(role, local=None):
            args = ["--local", local] if local else []
            proc = await asyncio.create_subprocess_exec(
                sys.executable,
                "-B",
                script,
                role,
                directory,
                *args,
                env={**os.environ, "NEARRTC_PAIR_KEY": secret},
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
            )
            stack.push_async_callback(stop, proc)
            return proc

        server = await spawn("directory")
        sender = unused("127.0.0.1")
        viewer = unused("127.0.0.1")
        while sender == viewer:
            viewer = unused("127.0.0.1")
        for phase in range(3):
            if phase == 2:
                await stop(server)
                server = await spawn("directory")
                sender, viewer = fresh_pair()
            tx = await spawn("sender", sender)
            rx = await spawn("viewer", viewer)
            # Send actual IDRs and decode returned bytes. Fresh uniform
            # luma values distinguish this boot from either previous boot.
            encoder = av.CodecContext.create("libx264", "w")
            encoder.width, encoder.height = 320, 180
            encoder.pix_fmt = "yuv420p"
            encoder.options = {"preset": "ultrafast", "tune": "zerolatency", "g": "1"}
            decoder = av.CodecContext.create("h264", "r")
            luma = 48 + phase * 60

            async def verify(rx=rx, decoder=decoder, luma=luma):
                seen = 0
                while data := await rx.stdout.read(4096):
                    for packet in decoder.parse(data):
                        for pic in decoder.decode(packet):
                            if abs(bytes(pic.planes[0])[0] - luma) > 3:
                                raise RuntimeError("stale decoded frame")
                            seen += 1
                            if seen == 5:
                                return
                raise RuntimeError("unexpected EOF")

            task = asyncio.create_task(verify())
            stack.callback(task.cancel)
            async with asyncio.timeout(9):
                while not task.done():
                    frame = av.VideoFrame(320, 180, "yuv420p")
                    for plane, value in zip(frame.planes, [luma, 128, 128], strict=True):
                        plane.update(bytes([value]) * plane.buffer_size)
                    for packet in encoder.encode(frame):
                        tx.stdin.write(bytes(packet))
                    await tx.stdin.drain()
                    await asyncio.sleep(0.03)
                await task
            print(f"boot={phase + 1} decoded=5 verified_luma={luma}", flush=True)
            await asyncio.gather(stop(tx), stop(rx))


if __name__ == "__main__":
    asyncio.run(run())
