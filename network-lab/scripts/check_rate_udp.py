"""Exercise the Rust rate controller with real loopback UDP and a shaped proxy."""

import socket
import statistics
import struct
import subprocess
import tempfile
import time
from pathlib import Path

from run_adaptive_matrix import UdpImpairmentProxy

ROOT = Path(__file__).resolve().parents[2]
SIZE = 1200


def exercise(driver, tx, rx, proxy):
    rate = 4_000_000
    seq = received = 0
    last = -1
    start = time.monotonic_ns()
    next_send = start
    medians = []
    for capacity in (8, 2.5, 8):
        proxy.capacity_bps = capacity * 1e6
        targets = []
        for _ in range(60):
            end = start + 50_000_000
            delays = []
            missing = 0
            while (now := time.monotonic_ns()) < end:
                if now >= next_send:
                    tx.sendto(struct.pack("!QQ", seq, now) + bytes(SIZE - 16), proxy.address)
                    seq += 1
                    next_send = now + int(SIZE * 8e9 / rate)
                while True:
                    try:
                        packet = rx.recv(SIZE)
                    except BlockingIOError:
                        break
                    number, stamp = struct.unpack_from("!QQ", packet)
                    if number <= last:
                        raise RuntimeError("unexpected duplicate or reordering in FIFO smoke test")
                    missing += number - last - 1
                    last = number
                    delays.append((time.monotonic_ns() - stamp) // 1000)
                time.sleep(0.00005)
            now = time.monotonic_ns()
            n = len(delays)
            if n:
                received += n
                print(
                    now // 1000,
                    (now - start) // 1000,
                    delays[-1],
                    n * SIZE,
                    n,
                    missing,
                    min(delays),
                    file=driver.stdin,
                    flush=True,
                )
                rate = int(driver.stdout.readline())
                targets.append(rate)
            start = now
        if len(targets) < 30:
            raise RuntimeError("too few feedback windows")
        median = statistics.median(targets[-20:])
        print(f"proxy={capacity} Mbps, final-second median target={median / 1e6:.3f} Mbps")
        medians.append(median)
    print(f"sent={seq}, received before cutoff={received}")
    if not medians[1] < min(medians[0], medians[2]):
        raise RuntimeError("expected backoff and recovery")


def main():
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(
            [
                "cargo",
                "build",
                "--locked",
                "--example",
                "rate",
                "--target-dir",
                tmp,
                "-p",
                "nearrtc-scheduler",
            ],
            cwd=ROOT / "crates",
            check=True,
        )
        binary = Path(tmp) / "debug/examples/rate"
        with (
            socket.socket(type=socket.SOCK_DGRAM) as rx,
            socket.socket(type=socket.SOCK_DGRAM) as tx,
        ):
            rx.bind(("127.0.0.1", 0))
            rx.setblocking(False)
            proxy = UdpImpairmentProxy(rx.getsockname(), 0, 0, 0, 0, 1, capacity_mbps=8)
            proxy.start()
            try:
                with subprocess.Popen(
                    [binary, "300000", "4000000", "25000000"],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    text=True,
                ) as driver:
                    exercise(driver, tx, rx, proxy)
                if driver.returncode:
                    raise RuntimeError("controller driver failed")
            finally:
                proxy.close()


if __name__ == "__main__":
    main()
