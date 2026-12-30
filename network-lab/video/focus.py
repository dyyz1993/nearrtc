"""Single-stream desktop encoder. Pixelate motion before a normal H.264 encode."""

import asyncio
import sys
from fractions import Fraction

import av
import cv2
import numpy as np

UHD = (3840, 2160)
HD = (1920, 1080)
QHD = (2560, 1440)


def planes(raw, size):
    w, h = size
    data = np.frombuffer(raw, np.uint8)
    if data.size != w * h * 3 // 2:
        raise ValueError("invalid I420 frame")
    n = w * h
    return (
        data[:n].reshape(h, w),
        data[n : n + n // 4].reshape(h // 2, w // 2),
        data[n + n // 4 :].reshape(h // 2, w // 2),
    )


def scale(raw, size):
    if size not in (UHD, QHD, HD):
        raise ValueError("4K desktop has a 1080p floor")
    w, h = size
    out = np.empty((h * 3 // 2, w), np.uint8)
    for src, dst in zip(planes(raw, UHD), planes(out, size), strict=True):
        cv2.resize(src, dst.shape[::-1], dst, interpolation=cv2.INTER_AREA)
    return out


class Mosaic:
    """8x8 change detector, temporal hold and configurable pixelation on I420."""

    def __init__(self, size, *, reuse=False):
        w, h = size
        self.work = [np.empty(w * h, np.uint8) for _ in range(2)] if reuse else None
        self.size = size
        self.hold = np.zeros((h // 8, w // 8), np.uint8)
        self.prev = None
        self.fraction = 0.0

    def apply(self, pic, block, *, original=None):
        if block not in (0, 8, 16, 32, 64, 96):
            raise ValueError("unsupported mosaic size")
        current = planes(pic, self.size)
        previous = self.prev
        self.prev = (
            planes(original, self.size)
            if original is not None
            else tuple(a.copy() for a in current)
        )
        if previous is None or block == 0:
            self.hold.fill(0)
            self.fraction = 0.0
            return
        # Compare the unfiltered inputs. A filtered previous picture would
        # keep the mask active indefinitely after scrolling stopped.
        grid = self.hold.shape[::-1]
        active = np.zeros_like(self.hold)
        for new, old in zip(current, previous, strict=True):
            dst = None if self.work is None else self.work[0][: new.size].reshape(new.shape)
            change = cv2.resize(cv2.absdiff(new, old, dst), grid, interpolation=cv2.INTER_AREA)
            cv2.max(active, change, active)
        cv2.subtract(self.hold, 1, self.hold)
        self.hold[active >= 4] = 4
        self.fraction = cv2.countNonZero(self.hold) / self.hold.size
        if self.fraction == 0:
            return
        # Align the work area to the original pixelation grid. Pixels
        # outside the mask are unchanged, including inside partial blocks.
        x, y, width, height = cv2.boundingRect(self.hold)
        step = block // 8
        x0, y0 = x // step * step, y // step * step
        x1, y1 = ((x + width + step - 1) // step) * step, ((y + height + step - 1) // step) * step
        region = self.hold[y0:y1, x0:x1]
        for i, plane in enumerate(current):
            cell = 8 if i == 0 else 4
            plane = plane[y0 * cell : y1 * cell, x0 * cell : x1 * cell]
            stride = block if i == 0 else block // 2
            h, w = plane.shape
            mask = None if self.work is None else self.work[0][: w * h].reshape(h, w)
            mask = cv2.resize(region, (w, h), mask, interpolation=cv2.INTER_NEAREST)
            padded = cv2.copyMakeBorder(plane, 0, -h % stride, 0, -w % stride, cv2.BORDER_REPLICATE)
            coarse = cv2.resize(
                padded,
                (padded.shape[1] // stride, padded.shape[0] // stride),
                interpolation=cv2.INTER_AREA,
            )
            dst = None
            if self.work is not None and padded.size <= self.work[1].size:
                dst = self.work[1][: padded.size].reshape(padded.shape)
            pixels = cv2.resize(coarse, padded.shape[::-1], dst, interpolation=cv2.INTER_NEAREST)
            cv2.copyTo(pixels[:h, :w], mask, plane)


def block_for(kbps):
    if kbps >= 6000:
        return 0
    if kbps >= 3000:
        return 8
    if kbps >= 1500:
        return 16
    if kbps >= 750:
        return 32
    if kbps >= 375:
        return 64
    return 96


def barcode(pic, index):
    # Same CRC-8 and 36 cells as rd-bench, applied after preprocessing.
    data = [0xA0, (index >> 8) & 255, index & 255]
    crc = 0
    for value in data:
        crc ^= value
        for _ in range(8):
            crc = ((crc << 1) ^ (7 if crc & 128 else 0)) & 255
    bits = [0, 1, *np.unpackbits(np.array([*data, crc], np.uint8)), 1, 0]
    width = pic.shape[1]
    for i, value in enumerate(bits):
        pic[:32, i * width // 36 : (i + 1) * width // 36] = 235 if value else 16
    for chroma in planes(pic, (width, pic.shape[0] * 2 // 3))[1:]:
        chroma[:16] = 128


class DesktopEncoder:
    """30 Hz 3840x2160 I420. The receiver requires no custom codec or mask."""

    def __init__(
        self,
        kbps,
        *,
        mosaic=True,
        size=HD,
        mark=False,
        long_gop=False,
        settle=False,
        lean=False,
        eco=False,
        controller=None,
    ):
        if size not in (HD, QHD, UHD) or not 100 <= kbps <= 50000:
            raise ValueError("invalid desktop size or rate")
        cv2.setNumThreads(1)
        self.size = size
        self.mark = mark
        self.settle = settle
        if eco and not (settle and long_gop):
            raise ValueError("bounded refinement requires long GOP and idle refinement")
        if controller and not (eco and lean and kbps == controller.base_rate):
            raise ValueError("auto requires the controller's lean eco base rate")
        self.controller = controller
        self.replay = bool(controller and controller.replay)
        self.eco = eco
        self.hold_after = False
        self.remaining = 0
        self.resume_at = 0
        self.latest = None
        self.changed_at = None
        self.last_idr = None
        self.gop_size = 0
        self.last_sent = None
        self.filter = Mosaic(size, reuse=self.replay)
        self.block = block_for(kbps) if mosaic else 0
        self.codec = av.CodecContext.create("libx264", "w")
        c = self.codec
        c.width, c.height = size
        c.pix_fmt = "yuv420p"
        c.time_base = Fraction(1, 30)
        c.framerate = Fraction(30, 1)
        c.thread_count = 3
        c.bit_rate = kbps * 1000
        # While the screen is still, avoid spending the entire buffer on
        # periodic IDRs. Honor explicit refreshes and start a new GOP on motion.
        period = "infinite" if settle else 120 if long_gop else 30
        if lean:
            if not settle or not long_gop or size != HD:
                raise ValueError("lean requires 1080p idle refinement and long GOP")
            self.block = min(64, self.block)
        vbv = kbps // (2 if lean else 3 if long_gop else 6)
        if eco and lean:
            vbv = kbps * 4 // 5
        # Main profile enables CABAC. Search subpixel motion without
        # lookahead and avoid starving the fixed text with spatial AQ.
        params = f"keyint={period}:scenecut=0:bframes=0:repeat-headers=1:vbv-maxrate={kbps}:vbv-bufsize={vbv}"
        if self.replay:
            # Keep startup motion visible while the first IDR consumes VBV.
            qcomp = 0.32 if controller.latest else 0.58
            params += f":qcomp={qcomp}:deadzone-inter=10:qpmax=49:qpstep=6"
        elif controller and controller.quick:
            params += ":qcomp=0.48:deadzone-inter=10"
        c.options = {
            "preset": "veryfast" if eco and lean else "superfast" if lean else "ultrafast",
            "tune": "zerolatency",
            "profile": "main" if lean else "baseline",
            "x264-params": params + (":aq-mode=0:subme=2" if lean else ""),
        }
        c.open()

    def encode(self, raw, tick, refresh=False):
        self.hold_after = False
        pic = scale(raw, self.size) if raw is not None else None
        if self.settle:
            if pic is not None and (
                self.latest is None or cv2.norm(pic, self.latest, cv2.NORM_INF) > 0
            ):
                if self.controller:
                    rate = self.controller.active(self.codec, tick)
                    self.block = min(64, block_for(rate))
                self.changed_at = tick
                self.remaining = 10
                self.resume_at = 0
                self.latest = pic.copy()
                # Silence consumes no reference pictures in the bounded mode.
                age = self.gop_size if self.eco else tick - (self.last_idr or 0)
                quick = self.controller and self.controller.quick
                # Reference gaps still force an IDR immediately. Avoid periodic
                # keyframe queues during long drags on a constrained link.
                refresh = refresh or self.last_idr is None or age >= (600 if quick else 120)
                if quick and refresh and self.last_idr is not None and not self.controller.fast:
                    # Tighten the VBV for this recovery picture only. The next
                    # active or idle tick restores the regular buffer.
                    self.controller.configure(self.codec, tick, "repair", 265, 96)
                if self.block:
                    self.filter.apply(pic, self.block, original=self.latest)
            elif self.latest is None:
                return None
            else:
                quiet = tick - self.changed_at
                if self.controller:
                    refresh = refresh or tick - self.last_sent >= 300
                    if not self.controller.idle(self, tick, refresh):
                        return None
                    # Any paced refinement may be the last for a while.
                    self.hold_after = True
                elif self.eco:
                    # Show one clean picture immediately. Leave a feedback
                    # window before spending more bits on dependent frames.
                    first = self.last_sent == self.changed_at and not refresh
                    if refresh:
                        self.remaining = 16
                        self.resume_at = 0
                    elif first:
                        self.resume_at = tick + 15
                    elif tick < self.resume_at:
                        return None
                    if not self.remaining:
                        if tick - self.last_sent < 300:
                            return None
                        refresh = True
                        self.remaining = 8
                    self.remaining -= 1
                    self.hold_after = first or self.remaining == 0
                elif not refresh and quiet > 150 and tick - self.last_sent < 3:
                    return None
                # Re-submit the original, never the pixelated buffer. A new
                # capture takes precedence over these bounded refinement ticks.
                pic = self.latest.copy() if self.mark else self.latest
                self.filter.hold.fill(0)
                self.filter.fraction = 0
        elif self.block:
            self.filter.apply(pic, self.block)
        if self.mark:
            barcode(pic, 2 * tick)
        # A fresh, tightly packed 1080p array remains owned by the frame.
        wrap = av.VideoFrame.from_numpy_buffer if self.replay else av.VideoFrame.from_ndarray
        frame = wrap(pic, format="yuv420p")
        frame.pts = tick
        if refresh:
            frame.pict_type = av.video.frame.PictureType.I
        (packet,) = self.codec.encode(frame)
        if self.controller:
            self.controller.charge(packet.size)
        self.last_sent = tick
        if packet.is_keyframe:
            self.last_idr = tick
            self.gop_size = 0
        self.gop_size += 1
        return packet.is_keyframe, bytes(packet)


def size_for(kbps):
    return UHD if kbps >= 12000 else QHD if kbps >= 6000 else HD


async def capture_ticks(reader, length, worker, settle):
    """Keep exactly one read pending during a damage-only capture pause."""
    loop = asyncio.get_running_loop()
    deadline = None
    pending = None
    try:
        while True:
            if pending is None:
                pending = asyncio.create_task(asyncio.to_thread(reader.read, length))
            timeout = None if deadline is None else max(0, deadline - loop.time())
            await asyncio.wait(
                (pending, worker), timeout=timeout, return_when=asyncio.FIRST_COMPLETED
            )
            if worker.done():
                worker.result()
                return
            if pending.done():
                raw = pending.result()
                pending = None
                if not raw:
                    return
                if len(raw) != length:
                    raise ValueError("truncated UHD frame")
                if settle:
                    deadline = loop.time() + 0.05
                yield raw
            else:
                deadline = loop.time() + 1 / 30
                yield None
    finally:
        if pending is not None:
            pending.cancel()


async def stream_desktop(
    endpoint,
    motion,
    refresh,
    worker,
    fixed_kbps,
    long_gop,
    settle=False,
    lean=False,
    eco=False,
    controller=None,
):
    """Use the existing delivery estimator for bitrate only, never its sub-HD sizes."""
    from motion import LEVELS

    current = None
    tick = 0
    last_idr = -30
    length = UHD[0] * UHD[1] * 3 // 2
    async for raw in capture_ticks(sys.stdin.buffer, length, worker, settle):
        if raw is not None:
            rate = fixed_kbps or max(100, LEVELS[motion.choose()].kbps)
            if current != rate:
                encoder = DesktopEncoder(
                    rate,
                    size=size_for(rate),
                    long_gop=long_gop,
                    settle=settle,
                    lean=lean and rate < 375,
                    eco=eco,
                    controller=controller,
                )
                current = rate
                print("desktop", rate, encoder.size, encoder.block, file=sys.stderr)
        result = await asyncio.to_thread(
            encoder.encode, raw, tick, refresh.is_set() and tick - last_idr >= 8
        )
        if result:
            key, payload = result
            if key:
                last_idr = tick
                refresh.clear()
            await endpoint.send(
                tick,
                key,
                payload,
                eco=eco,
                hold=encoder.hold_after,
                wide=bool(controller and controller.fast),
            )
        tick += 1
