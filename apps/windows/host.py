#!/usr/bin/env python3
"""A Windows host for the lab's sender — the same contract as the macOS host
(apps/macos), in Python so it needs no Xcode: the screen through ffmpeg's
gdigrab (or any raw I420 pipe on stdin), H.264 through PyAV (libx264 by
default, or the platform's hardware encoders with --encoder), and `!IB` +
access unit records on the supervisor's stdin. A `K` line from the supervisor
makes the next picture a keyframe; a `B <kbps>` line moves the encoder's
target (libx264 follows it live; the hardware encoders here keep the target
they started with). Nothing here is Windows-only: with `--source raw` it runs
wherever PyAV does, which is how CI exercises it.

    python apps/windows/host.py --directory 10.0.0.9:45780 --local 10.0.0.8:45782 \\
        --size 1920x1080 --fps 60 --kbps 8000 --arm replay [--shape delay=120,loss=3] [--encoder h264_mf]

The pairing secret comes from the environment (NEARRTC_PAIR_KEY) or a file
(--key-file), and is passed to the supervisor the same way, never on a
command line. `host-stats` lines on stderr every two seconds: frames, keys,
kbps, encode milliseconds, encoder — the macOS host's line.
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

# Every encoder here keeps the lab's three promises: each picture comes out
# on its own (no reordering, no lookahead), a keyframe every `keyint`
# pictures or when a `K` asks for one, and the bitrate is a target the
# encoder holds by itself. The options are the FFmpeg ones (`-h encoder=…`).
ENCODERS = {
    "libx264": "software; the CI default",
    "h264_mf": "Media Foundation (Windows 8+): the vendor's MFT, hardware when the machine has one",
    "h264_nvenc": "NVIDIA",
    "h264_qsv": "Intel Quick Sync (oneVPL)",
    "h264_amf": "AMD Advanced Media Framework",
    "h264_videotoolbox": "macOS; here so the hardware path can be tried where CI builds it",
}


def encoder_options(name, keyint, kbps):
    if name == "libx264":
        return {
            "preset": "ultrafast",
            "tune": "zerolatency",
            "x264-params": f"keyint={keyint}:min-keyint={keyint}:scenecut=0:repeat-headers=1:bframes=0"
            f":vbv-maxrate={kbps}:vbv-bufsize={kbps // 10}",
        }
    if name == "h264_mf":
        # `quality` here is a 0–100 number, not a preset.
        return {"rate_control": "cbr", "scenario": "display_remoting"}
    if name == "h264_nvenc":
        return {"preset": "p1", "tune": "ull", "rc": "cbr", "bf": 0, "zerolatency": 1, "forced-idr": 1, "no-scenecut": 1}
    if name == "h264_qsv":
        return {"preset": "veryfast", "look_ahead": 0, "async_depth": 1, "bf": 0}
    if name == "h264_amf":
        return {"usage": "ultralowlatency", "rc": "cbr", "bf": 0, "enforce_hrd": 1, "preanalysis": 0}
    if name == "h264_videotoolbox":
        return {"realtime": 1}
    raise ValueError(f"no options for encoder {name!r}")


def open_encoder(name, size, fps, kbps, keyint):
    """The encoder, opened; libx264 also gets its threads and a live bitrate."""
    import av

    codec = av.CodecContext.create(name, "w")
    codec.width, codec.height = size
    codec.pix_fmt = "yuv420p"
    codec.time_base = Fraction(1, fps)
    codec.framerate = Fraction(fps, 1)
    codec.bit_rate = kbps * 1000
    codec.gop_size = keyint
    codec.max_b_frames = 0
    if name == "libx264":
        codec.thread_count = 3
    if name == "h264_mf":
        # Media Foundation reads the generic LOW_DELAY flag as its own
        # AVLowLatencyMode (AV_CODEC_FLAG_LOW_DELAY).
        codec.flags = codec.flags | (1 << 18)
    codec.options = encoder_options(name, keyint, kbps)
    codec.open()
    return codec


def available_encoders():
    """The H.264 encoders this PyAV can write with, and whether they open here.

    Compiled in is one thing; the hardware (or, for h264_mf, the vendor's
    encoder) being present is another, so each candidate is opened at 64x64
    for the answer."""
    import av

    found = {}
    for name in ENCODERS:
        try:
            open_encoder(name, (64, 64), 30, 1000, 30)
            found[name] = "ok"
        except Exception as error:  # noqa: BLE001 — any failure means "not here"
            found[name] = f"{type(error).__name__}: {str(error).strip()[:160]}"
    return found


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
    parser.add_argument("--directory", help="the pairing directory, IP:port")
    parser.add_argument("--local", help="this host's UDP address, IP:port")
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
    parser.add_argument(
        "--encoder", default="libx264", choices=("list", *ENCODERS),
        help="H.264 encoder; list prints the ones this PyAV has and whether they open here",
    )
    parser.add_argument("--key-file", default=os.path.expanduser("~/.nearrtc-pair.key"))
    parser.add_argument("--stats-every", type=float, default=2.0)
    args = parser.parse_args()
    offset = tuple(int(part) for part in args.offset.split(","))
    if args.encoder == "list":
        for name, verdict in available_encoders().items():
            print(f"{name:20s} {verdict}  — {ENCODERS[name]}")
        return
    if not args.directory or not args.local:
        parser.error("--directory and --local are required unless --encoder list")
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
    keyint = args.keyint or args.fps
    codec = open_encoder(args.encoder, args.size, args.fps, args.kbps, keyint)
    print(f"host encoder={args.encoder} live-bitrate={args.encoder == 'libx264'}", file=sys.stderr, flush=True)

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
    count = keys = total = total_keys = pictures = 0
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
                # Both spellings: encoders differ in which one they read.
                frame.pict_type = av.video.frame.PictureType.I
                frame.key_frame = 1
            began = time.monotonic()
            # One picture, one packet is the promise; a hardware encoder that
            # breaks it is seen in the counts rather than crashing the host.
            pictures += 1
            packets = codec.encode(frame)
            encode_ms += (time.monotonic() - began) * 1000
            for packet in packets:
                unit = bytes(packet)
                out.write(RECORD.pack(len(unit), KEYFRAME if packet.is_keyframe else 0) + unit)
                out.flush()
                count += 1
                keys += packet.is_keyframe
                total += 1
                total_keys += packet.is_keyframe
            if now - window >= args.stats_every:
                print(
                    f"host-stats frames={count} keys={keys} kbps={codec.bit_rate // 1000} "
                    f"enc_ms={encode_ms / count:.1f} encoder={args.encoder} elapsed={now - start:.0f}s",
                    file=sys.stderr,
                    flush=True,
                )
                window = now
                count = keys = encode_ms = 0
    except BrokenPipeError:
        pass
    finally:
        # What the encoder still holds (x264 one picture, VideoToolbox a few)
        # goes out before the pipe closes, so pictures and packets can be compared.
        try:
            for packet in codec.encode(None):
                unit = bytes(packet)
                out.write(RECORD.pack(len(unit), KEYFRAME if packet.is_keyframe else 0) + unit)
                total += 1
                total_keys += packet.is_keyframe
            out.flush()
        except (BrokenPipeError, av.error.FFmpegError):
            pass
        try:
            out.close()
        except BrokenPipeError:
            pass
        supervisor.wait(timeout=10)
    print(
        f"host done: {pictures} pictures in {time.monotonic() - start:.1f}s, {total} packets and {total_keys} keyframes, encoder {args.encoder}",
        file=sys.stderr,
    )


if __name__ == "__main__":
    main()
