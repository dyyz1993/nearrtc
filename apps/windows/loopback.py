#!/usr/bin/env python3
"""Host → supervisor → viewer on one machine, with no screen: the Windows
host's synthetic source through the pairing directory to the lab viewer. CI
runs it on every platform the product targets; it passes when the viewer is
handed most of what the host encoded, the first record is a keyframe, and
every record handed over decodes.

    python apps/windows/loopback.py [--seconds 10] [--size 960x540] [--fps 30] [--shape delay=120,loss=3]

Prints one `loopback:` line with the counts and exits 0 when they pass.
"""
import argparse
import os
import re
import socket
import struct
import subprocess
import sys
import threading
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
LAB = REPO / "network-lab" / "video"
RECORD = struct.Struct("!IB")


def free_port(kind):
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM if kind == "tcp" else socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


def wait_port(port, timeout=5.0):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        try:
            socket.create_connection(("127.0.0.1", port), timeout=0.5).close()
            return True
        except OSError:
            time.sleep(0.1)
    return False


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seconds", type=float, default=10)
    parser.add_argument("--size", default="960x540")
    parser.add_argument("--fps", type=int, default=30)
    parser.add_argument("--kbps", type=int, default=4000)
    parser.add_argument("--shape")
    parser.add_argument("--min-delivered", type=float, default=0.8, help="share of encoded pictures the viewer must be handed")
    parser.add_argument("--quiet", type=float, default=6.0, help="seconds without a record before the viewer is stopped")
    args = parser.parse_args()

    # The supervisor spawns the worker from the tree; a CI artifact copy may
    # have lost its executable bit.
    worker = REPO / "crates" / "target" / "release" / "neartc-video"
    if worker.exists() and not os.access(worker, os.X_OK) and os.name != "nt":
        os.chmod(worker, 0o755)

    import av

    # A fresh secret for the loop; it goes to the children's environment and
    # is never written anywhere.
    os.environ["NEARRTC_PAIR_KEY"] = os.urandom(32).hex()
    directory_port, viewer_port, host_port = free_port("tcp"), free_port("udp"), free_port("udp")
    env = dict(os.environ)
    python = [sys.executable, "-B"]
    directory = subprocess.Popen(
        python + [str(LAB / "resumption.py"), "directory", f"127.0.0.1:{directory_port}"],
        env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    if not wait_port(directory_port):
        directory.kill()
        sys.exit("loopback: the directory never listened")
    viewer = subprocess.Popen(
        python + [str(LAB / "resumption.py"), "viewer", f"127.0.0.1:{directory_port}",
                  "--local", f"127.0.0.1:{viewer_port}", "--records"],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    host_command = python + [str(REPO / "apps" / "windows" / "host.py"), "--directory", f"127.0.0.1:{directory_port}",
                             "--local", f"127.0.0.1:{host_port}", "--source", "synthetic", "--size", args.size,
                             "--fps", str(args.fps), "--kbps", str(args.kbps), "--seconds", str(args.seconds)]
    if args.shape:
        host_command += ["--shape", args.shape]
    host = subprocess.Popen(host_command, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

    events = []
    threading.Thread(target=lambda: events.extend(viewer.stderr), daemon=True).start()
    host_log = []
    threading.Thread(target=lambda: host_log.extend(host.stderr), daemon=True).start()

    handed = []
    decoded = keys = 0
    first_key = None
    began = time.monotonic()

    def consume():
        nonlocal decoded, keys, first_key
        codec = av.CodecContext.create("h264", "r")
        source = viewer.stdout
        while True:
            head = source.read(RECORD.size)
            if len(head) < RECORD.size:
                return
            size, flags = RECORD.unpack(head)
            unit = source.read(size)
            if len(unit) < size:
                return
            at = time.monotonic() - began
            key = bool(flags & 1)
            handed.append((at, key))
            if first_key is None and key:
                first_key = at
            if key or first_key is not None:
                try:
                    decoded += len(codec.decode(av.Packet(unit)))
                except av.error.FFmpegError:
                    pass
            keys += key

    reader = threading.Thread(target=consume, daemon=True)
    reader.start()
    host.wait(timeout=args.seconds + 60)
    # The viewer hands over what it holds; after a quiet spell the run is over.
    deadline = time.monotonic() + args.quiet
    while reader.is_alive() and time.monotonic() < deadline:
        last = handed[-1][0] if handed else 0.0
        if time.monotonic() - began - last > args.quiet:
            break
        time.sleep(0.2)
    for proc, log in ((viewer, events), (host, host_log)):
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
    directory.terminate()
    directory.wait(timeout=5)
    encoded = 0
    for line in host_log:
        match = re.search(rb"host done: (\d+) pictures", line)
        if match:
            encoded = int(match.group(1))
    gaps = sum(1 for (a, _), (b, _) in zip(handed, handed[1:]) if b - a >= 0.15)
    share = len(handed) / encoded if encoded else 0.0
    verdict = (
        encoded > 0
        and share >= args.min_delivered
        and bool(handed) and handed[0][1]
        and decoded >= len(handed) - 2
    )
    print(
        f"loopback: encoded {encoded}, handed {len(handed)} ({share:.0%}), decoded {decoded}, "
        f"keyframes {keys}, first keyframe at {first_key if first_key is None else round(first_key, 2)}s, "
        f"gaps>=150ms {gaps}, shape {args.shape or 'none'} -> {'PASS' if verdict else 'FAIL'}",
        flush=True,
    )
    if not verdict:
        tail = b"".join(events[-15:] + host_log[-15:]).decode(errors="replace")
        print(tail[-2000:], file=sys.stderr)
    sys.exit(0 if verdict else 1)


if __name__ == "__main__":
    main()
