#!/usr/bin/env python3
"""Measure RTT through the userspace impairment echo proxy."""
from __future__ import annotations

import argparse
import json
import socket
import statistics
import time


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", default="127.0.0.1:34780")
    parser.add_argument("--count", type=int, default=20)
    parser.add_argument("--timeout", type=float, default=1.0)
    parser.add_argument("--json", dest="json_path")
    args = parser.parse_args()
    host, port_s = args.target.rsplit(":", 1)
    port = int(port_s)
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.settimeout(args.timeout)
    rtts = []
    lost = 0
    for i in range(args.count):
        payload = f"neartc-impair-{i}".encode()
        t0 = time.perf_counter()
        sock.sendto(payload, (host, port))
        try:
            data, _addr = sock.recvfrom(65535)
        except socket.timeout:
            lost += 1
            continue
        if data != payload:
            lost += 1
            continue
        rtts.append((time.perf_counter() - t0) * 1000.0)
    sock.close()
    report = {
        "schema": "neartc-impair-measure/1",
        "target": args.target,
        "sent": args.count,
        "received": len(rtts),
        "lost": lost,
        "rtt_ms": {
            "min": min(rtts) if rtts else None,
            "median": statistics.median(rtts) if rtts else None,
            "max": max(rtts) if rtts else None,
            "samples": [round(v, 3) for v in rtts],
        },
    }
    text = json.dumps(report, indent=2)
    print(text)
    if args.json_path:
        with open(args.json_path, "w", encoding="utf-8") as fh:
            fh.write(text + "\n")
    return 0 if rtts else 1


if __name__ == "__main__":
    raise SystemExit(main())
