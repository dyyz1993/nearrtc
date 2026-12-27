#!/usr/bin/env python3
"""Userspace UDP impairment proxy and echo server.

Applies delay, jitter, random loss and a token-bucket rate cap to real
datagrams. Used when the kernel has no sch_netem. The same process can
echo packets back so a client can measure the impaired path RTT.

A deterministic total-outage window can be configured with
--outage-at-ms / --outage-ms (milliseconds since proxy start): every
datagram arriving inside the window is dropped, and delayed datagrams
whose release would fall inside the window are dropped too. That models
a link going down and coming back, which loss/jitter alone do not.
"""
from __future__ import annotations

import argparse
import heapq
import random
import select
import socket
import time


def parse_hostport(value: str) -> tuple[str, int]:
    host, port = value.rsplit(":", 1)
    return host, int(port)


class TokenBucket:
    def __init__(self, rate_bps: int) -> None:
        self.rate_bps = rate_bps
        self.tokens = float(rate_bps) / 8.0 if rate_bps > 0 else 0.0
        self.updated = time.monotonic()

    def allow(self, nbytes: int) -> bool:
        if self.rate_bps <= 0:
            return True
        now = time.monotonic()
        elapsed = now - self.updated
        self.updated = now
        capacity = float(self.rate_bps) / 8.0
        self.tokens = min(capacity, self.tokens + elapsed * capacity)
        if self.tokens >= nbytes:
            self.tokens -= nbytes
            return True
        return False


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--listen", required=True, help="host:port to bind")
    parser.add_argument("--forward", help="host:port to forward to")
    parser.add_argument("--echo", action="store_true", help="echo datagrams to the sender")
    parser.add_argument("--delay-ms", type=float, default=0.0)
    parser.add_argument("--jitter-ms", type=float, default=0.0)
    parser.add_argument("--loss", type=float, default=0.0, help="random loss probability 0..1")
    parser.add_argument("--rate-bps", type=int, default=0, help="0 means unlimited")
    parser.add_argument("--outage-at-ms", type=float, default=0.0,
                        help="start of the total-outage window, ms since start")
    parser.add_argument("--outage-ms", type=float, default=0.0,
                        help="length of the total-outage window in ms (0 disables)")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--seconds", type=float, default=0.0, help="0 runs until SIGTERM")
    args = parser.parse_args()
    if not args.echo and not args.forward:
        parser.error("need --echo or --forward")
    if args.echo and args.forward:
        parser.error("use either --echo or --forward")
    if args.outage_ms > 0 and args.outage_at_ms < 0:
        parser.error("--outage-at-ms must not be negative")

    rng = random.Random(args.seed)
    listen = parse_hostport(args.listen)
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(listen)
    sock.setblocking(False)
    dest = None
    upstream = None
    if args.forward:
        dest = parse_hostport(args.forward)
        upstream = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        upstream.bind((listen[0], 0))
        upstream.setblocking(False)

    bucket = TokenBucket(args.rate_bps)
    delayed: list[tuple[float, int, bytes, tuple[str, int], str]] = []
    seq = 0
    client = None
    started = time.monotonic()
    deadline = started + args.seconds if args.seconds > 0 else None
    dropped = 0
    outage_dropped = 0
    forwarded = 0

    def in_outage() -> bool:
        if args.outage_ms <= 0:
            return False
        now_ms = (time.monotonic() - started) * 1000.0
        return args.outage_at_ms <= now_ms < args.outage_at_ms + args.outage_ms

    def schedule(payload: bytes, addr: tuple[str, int], direction: str) -> None:
        nonlocal seq, dropped, outage_dropped
        if in_outage():
            outage_dropped += 1
            return
        if args.loss > 0 and rng.random() < args.loss:
            dropped += 1
            return
        if not bucket.allow(len(payload)):
            dropped += 1
            return
        jitter = rng.uniform(-args.jitter_ms, args.jitter_ms) if args.jitter_ms else 0.0
        wait_ms = max(0.0, args.delay_ms + jitter)
        seq += 1
        heapq.heappush(
            delayed,
            (time.monotonic() + wait_ms / 1000.0, seq, payload, addr, direction),
        )

    def flush() -> None:
        nonlocal forwarded, outage_dropped
        while delayed:
            if in_outage():
                # The link is down: due datagrams are dropped, not held.
                while delayed and delayed[0][0] <= time.monotonic():
                    heapq.heappop(delayed)
                    outage_dropped += 1
                return
            now = time.monotonic()
            if delayed[0][0] > now:
                return
            _, _, payload, addr, direction = heapq.heappop(delayed)
            if direction == "echo":
                sock.sendto(payload, addr)
            elif direction == "to-upstream" and upstream and dest:
                upstream.sendto(payload, dest)
            elif direction == "to-client" and client:
                sock.sendto(payload, client)
            forwarded += 1

    try:
        while deadline is None or time.monotonic() < deadline:
            flush()
            timeout = 0.05
            if delayed:
                timeout = max(0.0, min(timeout, delayed[0][0] - time.monotonic()))
            readers = [sock] + ([upstream] if upstream else [])
            readable, _, _ = select.select(readers, [], [], timeout)
            if sock in readable:
                payload, addr = sock.recvfrom(65535)
                if args.echo:
                    schedule(payload, addr, "echo")
                else:
                    client = addr
                    schedule(payload, addr, "to-upstream")
            if upstream and upstream in readable:
                payload, _addr = upstream.recvfrom(65535)
                schedule(payload, client or ("0.0.0.0", 0), "to-client")
        flush()
    except KeyboardInterrupt:
        pass
    finally:
        sock.close()
        if upstream:
            upstream.close()
    print(
        f"impair-proxy forwarded={forwarded} dropped={dropped} "
        f"outage_dropped={outage_dropped}",
        flush=True,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
