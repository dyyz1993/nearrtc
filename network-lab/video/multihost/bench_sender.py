"""Sender half of the two-host bench: the settle_bench encode loop with a remote viewer.

Runs on A. Connects to the viewer's control port, registers the tx worker with
the viewer's directory, negotiates one trial, probes the clock offset from one
second before "start" until after "stop", and merges both halves into the
single-host trial schema. The viewer's raw JSON is kept next to the result.

  NEARRTC_PAIR_KEY=... bench_sender.py --control 10.0.0.9:45790 --local 10.0.0.8:45782 \
      --source desk.i420 --tailremote tail --out trials --mode latest --network moving \
      --rate 500 --seed 103 [--tail-kbps 300] [--iface eth0]

--iface names the interface toward the viewer; its tx/rx byte counters over the
trial, less the idle rate measured during the warm-up second, become "wire".
"""

import argparse
import asyncio
import hashlib
import json
import os
import re
import sys
import tempfile
from contextlib import AsyncExitStack
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from bench_channel import connect, mono, probe_forever, trace_start  # noqa: E402
from merge_bench import merge  # noqa: E402
from focus_tail import build_encoder  # noqa: E402
from mobility import build  # noqa: E402
from qhd import Host  # noqa: E402
from resumption import Endpoint  # noqa: E402
from settle_bench import PROFILES, PauseTrial  # noqa: E402
from shaper import Forwarder, Shape  # noqa: E402


def address(text):
    ip, port = text.rsplit(":", 1)
    return ip, int(port)


class ShapedEndpoint(Endpoint):
    """Sender worker whose datagrams pass through a local forwarder before the peer.

    The forwarder exists before "hello" so the viewer can be told to return
    to it; the viewer's relay address is only known once the directory pairs
    the two, which is when start() fills it in."""

    def __init__(self, *args, shape=None, **kwargs):
        super().__init__(*args, **kwargs)
        self.shape = shape
        self.forwarder = None

    async def start(self, epoch, peer):
        await self.stop()
        if self.forwarder:
            self.forwarder.dest = peer
            peer = self.forwarder.address
        await super().start(epoch, peer)

    def shaper_stats(self):
        if not self.forwarder:
            return None
        return dict(self.forwarder.stats(), shape=str(self.shape))

    def close(self):
        if self.forwarder:
            self.forwarder.close()
            self.forwarder = None


class Iface:
    """Byte counters of one interface, sampled around the trial."""

    def __init__(self, name):
        self.name = name
        self.folder = Path(f"/sys/class/net/{name}/statistics") if name else None
        self.data = None

    def read(self):
        if self.folder:
            return [int((self.folder / f"{direction}_bytes").read_text()) for direction in ("tx", "rx")]

    def mark(self):
        if self.folder:
            self.marked = self.read(), mono()

    def begin(self):
        if not self.folder:
            return
        now, current = mono(), self.read()
        seconds = (now - self.marked[1]) / 1000
        self.data = {
            "name": self.name,
            "start": now,
            "tx": [current[0]],
            "rx": [current[1]],
            "pre": [(current[i] - self.marked[0][i]) / seconds for i in (0, 1)],
        }

    def end(self):
        if self.data:
            current = self.read()
            self.data["stop"] = mono()
            self.data["tx"].append(current[0])
            self.data["rx"].append(current[1])


async def run(opts, tmp):
    secret = bytes.fromhex(os.environ.pop("NEARRTC_PAIR_KEY", ""))
    if len(secret) != 32:
        raise SystemExit("NEARRTC_PAIR_KEY must contain a random 32-byte hex pairing secret")
    opts.out.mkdir(parents=True, exist_ok=True)
    kind = "tail" if opts.mode == "tail" else "near"
    shape = Shape.parse(opts.shape, seed=90 + opts.round) if opts.shape else None
    name = f"{opts.network}-{opts.rate}-r{opts.round}-{opts.mode}"
    if shape:
        name += "-" + shape.tag()
    if opts.fast_cap is not None:
        name += f"-fc{opts.fast_cap}"
    if opts.seconds:
        name += f"-s{opts.seconds}"
    target = opts.out / f"{name}.json"
    if target.exists():
        raise FileExistsError(target)
    library = build_encoder(opts.tailremote, tmp) if kind == "tail" else None
    desktop = PauseTrial(
        opts.source,
        target,
        opts.rate,
        opts.mode,
        library,
        opts.network,
        tail_kbps=opts.tail_kbps,
        fast_cap_kbps=opts.fast_cap,
    )
    if opts.seconds:
        # The motion cycle repeats, so a longer trial is more of the same
        # motion; a path change can then land well inside it.
        desktop.seconds = opts.seconds
    desktop.open()
    host, port = address(opts.local)
    directory = (address(opts.control)[0], opts.directory_port)
    events, offers, stamps = [], [], {}
    refresh = asyncio.Event()

    def log(message):
        events.append([mono() / 1000, message])

    async with AsyncExitStack() as stack:
        if library:
            stack.callback(desktop.encoder.close)
        channel = await connect(address(opts.control))
        stack.callback(channel.writer.close)
        tx = host_process = job = None
        if kind == "near":
            tx = ShapedEndpoint(
                secret,
                directory,
                True,
                (host, port),
                shape=shape,
                protect=desktop.protection,
                on_refresh=refresh.set,
                on_report=desktop.encoder.controller.report
                if desktop.mode in ("auto", "quick")
                else None,
                event=lambda message: log("tx " + message),
            )
            trace_start(tx, "tx")
            job = asyncio.create_task(tx.run())
            stack.callback(job.cancel)
            stack.callback(tx.close)
            if shape:
                # The viewer returns to the forwarder, so the worker's peer is
                # the forwarder on both directions; the relay address arrives
                # with the pairing.
                tx.forwarder = Forwarder(shape, (host, port))
                fwd = await tx.forwarder.bind()
                print(f"shaper {shape} forwarder {fwd}", file=sys.stderr, flush=True)
            else:
                fwd = None
        else:
            native = opts.native or tmp / "lab.so"
            if not opts.native:
                build(opts.tailremote, tmp)
            # The native host binds this address and advertises it as its candidate.
            os.environ["TAILRTC_BIND"] = host
            host_process = Host(native, round(opts.rate * 1000))
            await host_process.start()
            stack.push_async_callback(host_process.stop)
            tail_forwarder = None
            if shape:
                # The page reaches the host only through the forwarder: the
                # candidate below names it, and the page's relay address is
                # learned from the first packet that arrives for the host.
                tail_forwarder = Forwarder(shape, None, listen=host)
                fwd = await tail_forwarder.bind()
                stack.callback(tail_forwarder.close)
                print(f"shaper {shape} forwarder {fwd}", file=sys.stderr, flush=True)
            else:
                fwd = None

            async def offer(msg):
                offers.append(mono() / 1000)
                sdp = re.sub(r"(?m)^a=candidate:.*\r?\n", "", msg["sdp"]).encode()
                local, answer = await host_process.answer(sdp)
                print(f"offer #{len(offers)}: host port {local}, candidates "
                      f"{[l for l in answer.splitlines() if l.startswith('a=candidate')]}", file=sys.stderr, flush=True)
                if local <= 0:
                    return {"error": "offer rejected"}
                if tail_forwarder:
                    tail_forwarder.host = (host, local)
                    public = fwd
                else:
                    public = (host, local)
                # The host binds `host`: loopback in the single-host bench, the
                # machine's own address when the sender is another machine.
                answer = re.sub(
                    r"(?m)^(a=candidate:\S+ 1 udp \d+ )(?:127\.0\.0\.1|"
                    + re.escape(host) + r") \d+",
                    lambda m: f"{m[1]}{public[0]} {public[1]}",
                    answer,
                )
                if f"{public[0]} {public[1]} typ host" not in answer:
                    return {"error": "missing public candidate"}
                return {"sdp": answer, "session": str(len(offers))}

            channel.on("offer", offer)
        await channel.request(
            "hello",
            timeout=90,
            kind=kind,
            name=name,
            mode=opts.mode,
            network=opts.network,
            rate=opts.rate,
            seconds=desktop.seconds,
            tail_kbps=opts.tail_kbps,
            sender="%s:%d" % fwd if fwd else f"{host}:{port}",
            seed=90 + opts.round,
            shape=str(shape) if shape else None,
        )
        if tx:
            await asyncio.wait_for(tx.ready.wait(), 30)
        probes = []
        probing = asyncio.create_task(probe_forever(channel, probes))
        stack.callback(probing.cancel)
        iface = Iface(opts.iface)
        iface.mark()
        await asyncio.sleep(1.0)
        await channel.request("start")
        start = mono()
        if shape:
            # Phases count from the trial start, on the forwarder's own clock.
            shape.arm(asyncio.get_running_loop().time())
        iface.begin()

        def elapsed():
            return (mono() - start) / 1000

        source_hash = hashlib.sha256()
        last_idr = -60
        sent_bytes = 0
        for index in desktop.schedule():
            due = desktop.due(index)
            await asyncio.sleep(max(0, due - elapsed()))
            if host_process and await host_process.refresh_requested():
                refresh.set()
            if index and elapsed() - due > 1 / 30:
                continue
            result = await asyncio.to_thread(
                desktop.encode, index, refresh.is_set() and index - last_idr >= 16
            )
            if result is None:
                continue
            key, payload = result
            if key:
                last_idr = index
                refresh.clear()
            source_hash.update(payload)
            stamps[index] = mono() / 1000
            if host_process:
                await host_process.write(index, int(key), payload)
                sent_bytes += len(payload)
            else:
                if desktop.mode in ("eco", "auto", "quick"):
                    sent = await tx.send(
                        index,
                        key,
                        payload,
                        eco=True,
                        hold=desktop.encoder.hold_after,
                        wide=bool(desktop.encoder.controller and desktop.encoder.controller.fast),
                    )
                else:
                    sent = await tx.send(index, key, payload)
                sent_bytes += len(payload) if sent else 0
                if job.done():
                    job.result()
        await asyncio.sleep(max(0, desktop.seconds - elapsed()))
        await asyncio.sleep(1.5)
        iface.end()
        probing.cancel()
        sender = {
            "role": "sender",
            "name": name,
            "kind": kind,
            "start": start,
            "config": {
                "network": opts.network,
                "rate": opts.rate,
                "mode": opts.mode,
                "seed": 90 + opts.round,
                "seconds": desktop.seconds,
                "protect": desktop.protection,
            },
            "source": stamps,
            "events": events,
            "offers": offers,
            "sha256": source_hash.hexdigest(),
            "desktop": desktop.details(),
            "sent_bytes": sent_bytes,
            "probes": probes,
            "iface": iface.data,
            "shaper": tx.shaper_stats() if tx else (
                dict(tail_forwarder.stats(), shape=str(shape)) if tail_forwarder else None
            ),
        }
        # Both halves go to disk on their own side first, so a lost reply can
        # still be merged later from the two files.
        raw = opts.out / "raw"
        raw.mkdir(exist_ok=True)
        (raw / f"{name}.sender.json").write_text(json.dumps(sender))
        viewer = await channel.request("stop", timeout=60)
    invalid = viewer.pop("invalid")
    (raw / f"{name}.viewer.json").write_text(json.dumps(viewer))
    result = merge(sender, viewer)
    target.write_text(json.dumps(result))
    if invalid:
        raise RuntimeError(f"invalid display: {invalid}")
    print(
        target.name,
        "sent",
        len(stamps) - 1,
        "shown",
        len({index for _, index in result["pixels"]}) - 1,
        "complete",
        result["complete"],
        "clock",
        json.dumps(result["clock"]),
        "wire",
        result["wire"],
        flush=True,
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--control", required=True, help="viewer control ip:port")
    p.add_argument("--local", required=True, help="tx worker ip:port on this host")
    p.add_argument("--source", type=Path, required=True)
    p.add_argument("--tailremote", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--mode", choices=("latest", "replay", "tail"), required=True)
    p.add_argument("--network", choices=tuple(PROFILES), default="clean")
    p.add_argument("--rate", type=int, default=500)
    p.add_argument("--round", type=int, default=1, help="settle_bench round number; the seed is 90 + round")
    p.add_argument("--tail-kbps", type=int)
    p.add_argument(
        "--fast-cap",
        type=int,
        help="ceiling on the recovered (fast) rate in kbps, 245..4500; latest/replay only",
    )
    p.add_argument(
        "--seconds", type=int, help="stretch a moving trial to 20..600 s (the motion cycle repeats)"
    )
    p.add_argument("--native", type=Path, help="prebuilt TailRemote lab.so")
    p.add_argument("--iface", help="interface toward the viewer for wire counters")
    p.add_argument("--directory-port", type=int, default=45780)
    p.add_argument(
        "--shape",
        help="path shaping each way: delay=<ms>,loss=<%>,rate=<kbps>,queue=<ms>, phases with +at<s>:",
    )
    opts = p.parse_args()
    if opts.tail_kbps is not None and (opts.mode != "tail" or not 100 <= opts.tail_kbps <= opts.rate):
        p.error("--tail-kbps applies to --mode tail only")
    if opts.fast_cap is not None and (opts.mode == "tail" or not 245 <= opts.fast_cap <= 4500):
        p.error("--fast-cap applies to --mode latest/replay only, 245..4500 kbps")
    if opts.seconds is not None and (opts.network != "moving" or not 20 <= opts.seconds <= 600):
        p.error("--seconds requires --network moving and a value in 20..600")
    if opts.shape:
        try:
            Shape.parse(opts.shape)
        except ValueError as exc:
            p.error(str(exc))
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(run(opts, Path(tmp)))


if __name__ == "__main__":
    main()
