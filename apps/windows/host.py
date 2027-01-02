#!/usr/bin/env python3
"""A Windows host for the lab's sender — the same contract as the macOS host
(apps/macos), in Python so it needs no Xcode: the screen through ffmpeg's
gdigrab (or any raw I420 pipe on stdin), H.264 through libx264 (PyAV), and
`!IB` + access unit records on the supervisor's stdin. A `K` line from the
supervisor makes the next picture a keyframe; a `B <kbps>` line moves the
encoder's target. Nothing here is Windows-only: with `--source raw` it runs
wherever PyAV does, which is how CI exercises it.

    python apps/windows/host.py --directory 10.0.0.9:45780 --local 10.0.0.8:45782 \\
        --size 1920x1080 --fps 60 --kbps 8000 --arm replay [--shape delay=120,loss=3]

The pairing secret comes from the environment (NEARRTC_PAIR_KEY) or a file
(--key-file), and is passed to the supervisor the same way, never on a
command line. `host-stats` lines on stderr every two seconds: frames, keys,
kbps, encode milliseconds — the macOS host's line.
"""
import argparse
import os
import signal
import struct
import subprocess
import sys
import threading
import time
from fractions import Fraction
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SUPERVISOR = REPO / "network-lab" / "video" / "resumption.py"
RECORD = struct.Struct("!IB")
KEYFRAME = 1


def parse_size(text):
    try:
        width, height = (int(part) for part in text.lower().split("x"))
    except ValueError as error:
        raise argparse.ArgumentTypeError(f"size is WxH, not {text!r}") from error
    if width < 16 or height < 16 or width % 2 or height % 2:
        raise argparse.ArgumentTypeError(f"size must be even and at least 16x16, not {text!r}")
    return width, height


def screen_frames(ffmpeg, size, fps, offset):
    """Raw I420 pictures of the desktop, as ffmpeg's gdigrab sees them."""
    command = [
        ffmpeg, "-v", "error", "-nostdin",
        "-f", "gdigrab", "-framerate", str(fps),
        "-offset_x", str(offset[0]), "-offset_y", str(offset[1]),
        "-video_size", f"{size[0]}x{size[1]}", "-i", "desktop",
        "-pix_fmt", "yuv420p", "-f", "rawvideo", "pipe:1",
    ]
    proc = subprocess.Popen(command, stdout=subprocess.PIPE)
    plane = size[0] * size[1] * 3 // 2
    try:
        while True:
            raw = proc.stdout.read(plane)
            if len(raw) != plane:
                return
            yield raw
    finally:
        proc.kill()
        proc.wait()


def stdin_frames(size):
    plane = size[0] * size[1] * 3 // 2
    source = sys.stdin.buffer
    while True:
        raw = source.read(plane)
        if len(raw) != plane:
            return
        yield raw


def synthetic_frames(size):
    """A moving picture for a loop without a screen: numpy writes I420."""
    import numpy as np

    width, height = size
    n = 0
    while True:
        frame = np.empty((height * 3 // 2, width), dtype=np.uint8)
        x = (np.arange(width) + n * 3) % width
        y = np.arange(height)[:, None]
        frame[:height] = ((x[None, :] // 8 + y // 8 + n // 3) % 2) * 160 + 40
        frame[height : height + height // 4] = 128
        frame[height + height // 4 :] = 128
        n += 1
        yield frame.tobytes()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--directory", required=True, help="the pairing directory, IP:port")
    parser.add_argument("--local", required=True, help="this host's UDP address, IP:port")
    parser.add_argument("--arm", choices=("quick", "replay", "latest"), default="replay")
    parser.add_argument("--shape", help="user-space path shaper, e.g. delay=120,loss=3")
    parser.add_argument("--rate-control", type=int, metavar="KBPS", help="let the receiver's reports move the target up to this")
    parser.add_argument("--start-kbps", type=int, default=2500)
    parser.add_argument("--source", choices=("screen", "raw", "synthetic"), default="screen")
    parser.add_argument("--size", type=parse_size, default="1920x1080")
    parser.add_argument("--fps", type=int, default=60)
    parser.add_argument("--offset", default="0,0", help="screen: capture region origin, x,y")
    parser.add_argument("--kbps", type=int, default=8000)
    parser.add_argument("--keyint", type=int, default=0, help="pictures between keyframes; 0 = one second")
    parser.add_argument("--seconds", type=float, default=0, help="stop after this long; 0 = until interrupted")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--key-file", default=os.path.expanduser("~/.nearrtc-pair.key"))
    parser.add_argument("--stats-every", type=float, default=2.0)
    args = parser.parse_args()
    offset = tuple(int(part) for part in args.offset.split(","))
    if "NEARRTC_PAIR_KEY" not in os.environ:
        os.environ["NEARRTC_PAIR_KEY"] = Path(args.key_file).read_text().strip()

    import av
    import numpy as np

    command = [sys.executable, "-B", str(SUPERVISOR), "sender", args.directory, "--local", args.local, "--avcc", "--arm", args.arm]
    if args.shape:
        command += ["--shape", args.shape]
    if args.rate_control:
        command += ["--rate-control", str(args.rate_control), "--start-kbps", str(min(args.start_kbps, args.rate_control))]
        args.kbps = min(args.start_kbps, args.rate_control)
    supervisor = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE)

    keyframe = threading.Event()

    def hear():
        # The supervisor speaks in one-word lines: K asks for a keyframe,
        # B names the target the receiver's reports allow.
        for line in supervisor.stdout:
            if line.startswith(b"K"):
                keyframe.set()
            elif line.startswith(b"B"):
                try:
                    codec.bit_rate = int(line[1:]) * 1000
                except ValueError:
                    pass

    threading.Thread(target=hear, daemon=True).start()

    width, height = args.size
    codec = av.CodecContext.create("libx264", "w")
    codec.width, codec.height = width, height
    codec.pix_fmt = "yuv420p"
    codec.time_base = Fraction(1, args.fps)
    codec.framerate = Fraction(args.fps, 1)
    codec.bit_rate = args.kbps * 1000
    codec.thread_count = 3
    keyint = args.keyint or args.fps
    codec.options = {
        "preset": "ultrafast",
        "tune": "zerolatency",
        "x264-params": f"keyint={keyint}:min-keyint={keyint}:scenecut=0:repeat-headers=1:bframes=0"
        f":vbv-maxrate={args.kbps}:vbv-bufsize={args.kbps // 10}",
    }
    codec.open()

    if args.source == "screen":
        frames = screen_frames(args.ffmpeg, args.size, args.fps, offset)
    elif args.source == "raw":
        frames = stdin_frames(args.size)
    else:
        frames = synthetic_frames(args.size)

    running = True

    def stop(*_):
        nonlocal running
        running = False

    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGTERM, stop)
    out = supervisor.stdin
    start = time.monotonic()
    window = start
    count = keys = 0
    encode_ms = 0
    first = None
    n = -1
    try:
        for n, raw in enumerate(frames):
            if not running or supervisor.poll() is not None:
                break
            now = time.monotonic()
            if args.seconds and now - start >= args.seconds:
                break
            if first is None:
                first = now
            # The source paces itself (gdigrab, a paced pipe); synthetic keeps the clock.
            if args.source == "synthetic":
                time.sleep(max(0.0, first + n / args.fps - time.monotonic()))
            frame = av.VideoFrame.from_numpy_buffer(
                np.frombuffer(raw, dtype=np.uint8).reshape(-1, width), format="yuv420p"
            )
            frame.pts = n
            if keyframe.is_set() or n == 0:
                keyframe.clear()
                frame.pict_type = av.video.frame.PictureType.I
            began = time.monotonic()
            (packet,) = codec.encode(frame)
            encode_ms += (time.monotonic() - began) * 1000
            unit = bytes(packet)
            out.write(RECORD.pack(len(unit), KEYFRAME if packet.is_keyframe else 0) + unit)
            out.flush()
            count += 1
            keys += packet.is_keyframe
            if now - window >= args.stats_every:
                print(
                    f"host-stats frames={count} keys={keys} kbps={codec.bit_rate // 1000} "
                    f"enc_ms={encode_ms / count:.1f} elapsed={now - start:.0f}s",
                    file=sys.stderr,
                    flush=True,
                )
                window = now
                count = keys = encode_ms = 0
    except BrokenPipeError:
        pass
    finally:
        try:
            out.close()
        except BrokenPipeError:
            pass
        supervisor.wait(timeout=10)
    print(f"host done: {n + 1} pictures in {time.monotonic() - start:.1f}s", file=sys.stderr)


if __name__ == "__main__":
    main()
