"""Check the base RTT and forward loss using two serial loopback UDP proxies."""

import json
import socket
import statistics
import struct
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from run_adaptive_matrix import UdpImpairmentProxy


def probe(loss, count=5000):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(("127.0.0.1", 0))
        back = UdpImpairmentProxy(sock.getsockname(), 240.7, 0, 0, 0, 11)
        front = UdpImpairmentProxy(back.address, 240.7, 0, loss, 0, 12)
        for endpoint in (sock, front.sock, back.sock):
            endpoint.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2**20)
        back.start()
        front.start()
        received = {}
        start = time.monotonic()
        try:
            sent = 0
            while time.monotonic() < start + count / 1000 + 1:
                now = time.monotonic()
                if sent < count and now >= start + sent / 1000:
                    sock.sendto(struct.pack("!Id", sent, now).ljust(1200, b"\0"), front.address)
                    sent += 1
                sock.settimeout(max(0.0001, start + sent / 1000 - now) if sent < count else 0.05)
                try:
                    data, peer = sock.recvfrom(1200)
                except TimeoutError:
                    continue
                if peer == back.address:
                    index, stamp = struct.unpack_from("!Id", data)
                    received[index] = 1000 * (time.monotonic() - stamp)
        finally:
            front.close()
            back.close()
        if sent != count or len(received) + front.dropped != count:
            raise RuntimeError("unexpected local socket loss or incomplete probe")
        return {
            "target_pct": 100 * loss,
            "sent": sent,
            "lost": front.dropped,
            "loss_pct": round(100 * front.dropped / sent, 3),
            "rtt_p50_ms": round(statistics.median(received.values()), 2),
            "rtt_p95_ms": round(statistics.quantiles(received.values(), n=20)[18], 2),
        }


if __name__ == "__main__":
    for probability in (0, 0.01, 0.03):
        print(json.dumps(probe(probability)), flush=True)
