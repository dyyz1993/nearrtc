"""H.264 lab endpoints for neartc-video, 60 Hz I420 input and SDL output."""

import argparse
import hmac
import json
import os
import queue
import struct
import subprocess
import sys
import threading
import time
from fractions import Fraction
from pathlib import Path

from cryptography.hazmat.primitives.ciphers.aead import AESGCM

# PyAV and numpy are imported where they are used: the supervisor (resumption.py)
# and its tests only need this module for BINARY and transport_secret.
BINARY = Path(__file__).resolve().parents[2] / "crates/target/release" / (
    "neartc-video.exe" if os.name == "nt" else "neartc-video"
)
FPS = 60


def wait_until(deadline):
    delay = deadline - time.monotonic()
    if delay > 0:
        time.sleep(delay)


def transport_secret(key):
    return hmac.digest(key, b"NearRTC lab transport v2", "sha256")


def encode(args, cipher, output, refresh):
    import av
    import numpy as np

    codec = av.CodecContext.create("libx264", "w")
    codec.width, codec.height = args.width, args.height
    codec.pix_fmt = "yuv420p"
    codec.time_base = Fraction(1, FPS)
    codec.framerate = Fraction(FPS, 1)
    codec.bit_rate = args.mbps * 1_000_000
    codec.thread_count = 3
    codec.options = {
        "preset": "ultrafast",
        "tune": "zerolatency",
        "x264-params": "keyint=60:scenecut=0:repeat-headers=1:bframes=0"
        f":vbv-maxrate={args.mbps * 1000}:vbv-bufsize={args.mbps * 100}",
    }
    codec.open()
    size = args.width * args.height * 3 // 2
    total = 0
    mapped = None
    if args.input != "-":
        mapped = np.memmap(
            args.input,
            dtype=np.uint8,
            mode="c",
            shape=(args.frames, args.height * 3 // 2, args.width),
        )
    with sys.stdin.buffer if args.input == "-" else open(args.input, "rb") as source:
        start = time.monotonic()
        for i in range(args.frames):
            if mapped is None:
                raw = source.read(size)
                if len(raw) != size:
                    raise EOFError(f"short I420 input at frame {i}")
                pixels = np.frombuffer(raw, dtype=np.uint8).reshape(-1, args.width)
            else:
                pixels = mapped[i]
            frame = av.VideoFrame.from_numpy_buffer(pixels, format="yuv420p")
            frame.pts = i
            wait_until(start + i / FPS)
            if refresh.is_set():
                refresh.clear()
                frame.pict_type = av.video.frame.PictureType.I
            (packet,) = codec.encode(frame)
            nonce = os.urandom(12)
            payload = bytes([packet.is_keyframe]) + bytes(packet)
            body = nonce + cipher.encrypt(nonce, payload, struct.pack("!I", i))
            output.write(struct.pack("!I", len(body)) + body)
            output.flush()
            total += len(body)
    print(
        json.dumps(
            {
                "encoded": args.frames,
                "encoded_bytes_with_auth": total,
                "elapsed": time.monotonic() - start,
            }
        )
    )


def pictures(args, cipher, stream, pixels):
    import av

    codec = av.CodecContext.create("h264", "r")
    codec.thread_count = 2
    codec.thread_type = "SLICE"
    expected = 0
    need_key = True
    while header := stream.read(8):
        i, size = struct.unpack("!II", header)
        body = stream.read(size)
        payload = cipher.decrypt(body[:12], body[12:], header[:4])
        if i != expected:
            need_key = True
        expected = i + 1
        if need_key and not payload[0]:
            yield i, None
            continue
        need_key = False
        (frame,) = codec.decode(av.Packet(payload[1:]))
        if (frame.width, frame.height) != (args.width, args.height):
            raise ValueError("receiver dimensions differ from source")
        yield i, frame.to_ndarray(format=pixels)


def decode(args, cipher, stream):
    os.environ["PYGAME_HIDE_SUPPORT_PROMPT"] = "1"
    os.environ.setdefault("SDL_FRAMEBUFFER_ACCELERATION", "0")
    import pygame

    pygame.display.init()
    screen = pygame.display.set_mode((args.width, args.height), pygame.NOFRAME)
    pygame.mouse.set_visible(False)
    direct = (
        screen.get_masks() == (16711680, 65280, 255, 0)
        and screen.get_pitch() == 4 * args.width
        and sys.byteorder == "little"
    )
    pending = queue.Queue(maxsize=6)

    def produce():
        try:
            for item in pictures(args, cipher, stream, "bgra" if direct else "rgb24"):
                pending.put(item)
        except Exception as exc:  # noqa: BLE001 - re-raised on the display thread
            pending.put(exc)
        finally:
            pending.put(None)

    threading.Thread(target=produce, daemon=True).start()
    shown = skipped = late = 0
    origin = None
    while (item := pending.get()) is not None:
        if isinstance(item, Exception):
            raise item
        i, rgb = item
        if rgb is None:
            skipped += 1
            continue
        if origin is None:
            origin = time.monotonic() + args.buffer_ms / 1000 - i / FPS
        deadline = origin + i / FPS
        # A late frame is still fresher than a frozen screen. Only discard
        # it when another decoded frame is already available to present.
        if i + 1 < args.frames and time.monotonic() > deadline + 1 / FPS and not pending.empty():
            late += 1
            continue
        wait_until(deadline)
        pygame.event.pump()
        if direct:
            screen.get_buffer().write(rgb)
        else:
            screen.blit(pygame.image.frombuffer(rgb, (args.width, args.height), "RGB"), (0, 0))
        pygame.display.flip()
        shown += 1
    if origin is not None:
        wait_until(origin + args.frames / FPS)
    pygame.display.quit()
    print(
        json.dumps(
            {
                "shown": shown,
                "lost": args.frames - shown - skipped - late,
                "waiting_for_key": skipped,
                "late": late,
            }
        )
    )
    if not shown:
        raise RuntimeError("no frames displayed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("role", choices=["send", "recv"])
    parser.add_argument(
        "--path", nargs=2, action="append", metavar=("LOCAL", "PEER"), required=True
    )
    parser.add_argument("--mode", choices=["mirror", "stripe"], default="mirror")
    parser.add_argument("--input", help="I420 file or - for live stdin")
    parser.add_argument("--width", type=int, default=1280)
    parser.add_argument("--height", type=int, default=720)
    parser.add_argument("--frames", type=int, default=1320)
    parser.add_argument("--mbps", type=int, default=10)
    parser.add_argument("--buffer-ms", type=int, default=32)
    args = parser.parse_args()
    if args.role == "send" and not args.input:
        parser.error("--input is required for send")
    if args.mbps < 1 or any(n <= 0 or n % 2 for n in (args.width, args.height)):
        parser.error("expected a positive bitrate and positive even I420 dimensions")
    if len(args.path) > 2 or args.buffer_ms < 0 or not 1 <= args.frames <= 1_000_000:
        parser.error("expected 1-2 paths, non-negative playout buffer and 1-1000000 frames")
    key = bytes.fromhex(os.environ.pop("NEARRTC_VIDEO_KEY", ""))
    if len(key) != 32:
        parser.error("NEARRTC_VIDEO_KEY must be a fresh per-run 32-byte hex secret")
    cipher = AESGCM(key)
    sender = args.role == "send"
    command = [BINARY, args.mode if sender else "recv", str(args.frames)]
    for pair in args.path:
        command.extend(pair)
    with subprocess.Popen(
        command,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    ) as process:
        try:
            process.stdin.write(transport_secret(key))
            process.stdin.flush()
            if sender:
                refresh = threading.Event()

                def feedback():
                    while process.stdout.read(1) == b"K":
                        refresh.set()

                worker = threading.Thread(target=feedback, daemon=True)
                worker.start()
                encode(args, cipher, process.stdin, refresh)
                process.stdin.close()
                worker.join(timeout=3)
            else:
                decode(args, cipher, process.stdout)
        except BaseException:
            process.kill()
            raise
    if process.returncode:
        raise SystemExit(f"transport failed ({process.returncode})")


if __name__ == "__main__":
    main()
