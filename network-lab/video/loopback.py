"""Record only on a dedicated, empty X display. All traffic stays on loopback."""

import argparse
import os
import secrets
import socket
import subprocess
import sys
import time
from contextlib import ExitStack
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source")
    parser.add_argument("recording", type=Path)
    parser.add_argument("--display", required=True, help="dedicated X11 display, e.g. :97")
    parser.add_argument("--mode", choices=["mirror", "stripe"], default="mirror")
    parser.add_argument("--width", type=int, default=1280)
    parser.add_argument("--height", type=int, default=720)
    parser.add_argument("--frames", type=int, default=1320)
    parser.add_argument("--buffer-ms", type=int, default=32)
    parser.add_argument("--mbps", type=int, default=10)
    parser.add_argument("--delay-ms", type=int, default=0, help="one-way delay on both paths")
    parser.add_argument("--outage", action="store_true", help="drop path 1 for two seconds at t=8s")
    args = parser.parse_args()
    if args.recording.exists():
        parser.error("recording already exists")
    env = dict(os.environ, DISPLAY=args.display, SDL_VIDEO_WINDOW_POS="0,0")
    host = "127.0.0.1:"
    pair = [host + str(port) for port in range(46500, 46504)]
    cmd = [
        sys.executable,
        Path(__file__).with_name("video.py"),
        "--width",
        str(args.width),
        "--height",
        str(args.height),
        "--frames",
        str(args.frames),
        "--mbps",
        str(args.mbps),
    ]
    record = [
        "ffmpeg",
        "-n",
        "-loglevel",
        "error",
        "-filter_threads",
        "2",
        "-f",
        "x11grab",
        "-draw_mouse",
        "0",
        "-video_size",
        f"{args.width}x{args.height}",
        "-framerate",
        "60",
        "-i",
        args.display,
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "12",
        "-pix_fmt",
        "yuv420p",
        "-threads",
        "2",
        "-fps_mode",
        "cfr",
        args.recording,
    ]
    with ExitStack() as stack:
        proxies = []
        peers = [pair[0], pair[2]]
        targets = [pair[1], pair[3]]
        if args.delay_ms or args.outage:
            sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
            from run_adaptive_matrix import UdpImpairmentProxy

            for i in range(2):
                proxy = UdpImpairmentProxy(
                    ("127.0.0.1", 46501 + 2 * i),
                    args.delay_ms * 2,
                    0,
                    0,
                    0,
                    i,
                    outage_start_ms=8000,
                    outage_duration_ms=2000 if args.outage and i == 0 else 0,
                )
                proxy.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2**20)
                proxy.start()
                proxies.append(proxy)
                stack.callback(proxy.close)
                peers[i] = targets[i] = host + str(proxy.address[1])
        grab = stack.enter_context(subprocess.Popen(record, env=env, stdin=subprocess.PIPE))
        try:
            env["NEARRTC_VIDEO_KEY"] = secrets.token_hex(32)
            rx = subprocess.Popen(
                [
                    *cmd,
                    "recv",
                    "--buffer-ms",
                    str(args.buffer_ms),
                    "--path",
                    pair[1],
                    peers[0],
                    "--path",
                    pair[3],
                    peers[1],
                ],
                env=env,
            )
            try:
                time.sleep(1)
                if rx.poll() is not None or grab.poll() is not None:
                    raise RuntimeError("receiver or screen recorder failed to start")
                subprocess.run(
                    [
                        *cmd,
                        "send",
                        "--mode",
                        args.mode,
                        "--input",
                        args.source,
                        "--path",
                        pair[0],
                        targets[0],
                        "--path",
                        pair[2],
                        targets[1],
                    ],
                    env=env,
                    check=True,
                    timeout=args.frames / 60 + 30,
                )
                if rx.wait(timeout=155):
                    raise RuntimeError("receiver failed")
            finally:
                if rx.poll() is None:
                    rx.kill()
                    rx.wait()
        finally:
            if grab.poll() is None:
                grab.communicate(b"q", timeout=10)
        for index, proxy in enumerate(proxies):
            print(f"path={index} forwarded={proxy.forwarded} dropped={proxy.dropped}")
        if args.outage and args.frames >= 600 and not proxies[0].dropped:
            raise RuntimeError("requested path outage did not occur")
    if grab.returncode:
        raise RuntimeError("screen recorder failed")


if __name__ == "__main__":
    main()
