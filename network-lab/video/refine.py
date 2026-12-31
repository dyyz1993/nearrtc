"""Single-stream desktop policy. All rates are in kbit/s, clocks in seconds."""

import math
import statistics
import time
from collections import deque
from queue import Empty, SimpleQueue


class Refinement:
    """The network loop posts feedback. Only the encoder thread changes policy."""

    def __init__(
        self,
        trace=None,
        clock=time.monotonic,
        *,
        quick=False,
        replay=False,
        latest=False,
        refill_kbps=135,
        fast_cap_kbps=4500,
    ):
        if not 1 <= refill_kbps <= 135:
            raise ValueError("refill rate must be 1..135 kbps")
        if not 245 <= fast_cap_kbps <= 4500:
            raise ValueError("fast cap must be 245..4500 kbps")
        self.refill_kbps = refill_kbps
        # Ceiling on the recovered (fast) rate: a link that delivers bursts
        # reads as fast, and 45% of that burst rate may still exceed what the
        # uplink sustains. Pacing follows at 4/3 of the cap.
        self.fast_cap_kbps = fast_cap_kbps
        self.latest = latest
        replay = replay or latest
        self.quick = quick or replay
        self.replay = replay
        self.clock = clock
        self.feedback = SimpleQueue()
        self.trace = trace
        self.previous = None
        self.last_sample = self.last_ack = -math.inf
        self.floor = math.inf
        self.high = 0
        self.fast = False
        self.capacity = 500
        self.phase = None
        # Leave some of a narrow link free for replaying missing deltas.
        self.base_rate = 245 if replay else 265
        self.motion_rate = 235 if latest else self.base_rate
        self.current = (self.base_rate, self.base_rate * 4 // 5)
        self.sent = 0
        self.extra = 0
        self.busy_until = 0
        self.large = False
        self.finish = 0
        self.credit_at = 0.0
        self.last_pulse = -math.inf

    def report(self, ms, total, age, sample=0):
        self.feedback.put((ms, total, age, sample, self.clock()))

    def poll(self):
        while True:
            try:
                ms, total, age, sample, now = self.feedback.get_nowait()
            except Empty:
                break
            self.last_pulse = now
            if self.previous is not None:
                stamp, amount = self.previous
                if total < amount or ms < stamp:
                    self.fast = False
                    self.credit_at = now
                    self.floor = math.inf
                    self.high = 0
                    self.capacity = 500
                elif total == amount:
                    # Heartbeats during a hold do not measure queue delay.
                    continue
            self.previous = (ms, total)
            self.last_ack = now
            self.floor = min(self.floor, age)
            if sample:
                self.last_sample = now
                self.capacity = max(150, min(sample, 12000))
            if (sample and sample < 1050) or (
                self.phase in ("motion", "recovered") and age > self.floor + 0.16
            ):
                self.high = 0
                self.fast = False
            elif sample >= 1500:
                self.high += 1
                if self.high >= 2:
                    self.fast = True
            elif sample:
                self.high = 0
        now = self.clock()
        if now - self.last_sample > 1.6 or now - self.last_ack > 0.85:
            self.high = 0
            self.fast = False
        return now

    def configure(self, codec, tick, phase, rate, buffer):
        if self.current != (rate, buffer):
            codec.bit_rate = codec.max_bit_rate = rate * 1000
            codec.rc_buffer_size = buffer * 1000
            self.current = (rate, buffer)
        if self.phase != phase and self.trace is not None:
            self.trace.append([tick, phase, self.capacity, rate])
        self.phase = phase

    def active(self, codec, tick):
        self.poll()
        self.sent = self.extra = 0
        self.busy_until = 0
        rate = min(self.fast_cap_kbps, int(self.capacity * 0.45)) if self.fast else self.base_rate
        if not self.fast and tick:
            rate = self.motion_rate
        self.configure(codec, tick, "recovered" if self.fast else "motion", rate, rate * 4 // 5)
        return rate

    def idle(self, encoder, tick, refresh):
        now = self.poll()
        if not self.sent:
            if self.quick and not refresh and tick - encoder.changed_at < 3:
                return False
            self.large = encoder.filter.fraction > 0.32
        if refresh:
            self.sent = self.extra = 0
            self.busy_until = 0
        first = not self.sent
        # Keep the pause guard separate from pacing subsequent pictures.
        if not first and now < self.busy_until:
            return False
        slow = (
            self.quick
            and not self.fast
            and (
                (self.sent >= 8 or self.extra >= 35_000)
                if self.large
                else (self.sent >= 12 or self.extra >= 20_000)
            )
        )
        # A confirmed still screen needs a small dependent picture before
        # the hold expires. Avoid throwing away detail with a periodic IDR.
        if (
            self.quick
            and not first
            and tick - encoder.last_sent >= 270
            and now - self.last_pulse <= 0.85
        ):
            self.configure(encoder.codec, tick, "maintain", 265, 212)
            self.sent += 1
            return True
        if not first and now - (self.last_pulse if slow else self.last_ack) > 0.85:
            return False
        if first:
            settings = (265, 212) if self.phase == "repair" else self.current
            self.configure(encoder.codec, tick, "clean", *settings)
            if refresh:
                self.configure(encoder.codec, tick, "reset", 265, 212)
        elif self.fast:
            # A higher VBV permits detail-rich P pictures. Account for each
            # actual packet below, independently of this encoder target.
            # Small changes saturate much sooner. Avoid carrying an entire
            # texture budget into a sudden link downgrade.
            budget, pictures = (276_000, 48) if self.large else (55_000, 10)
            if self.extra >= budget or self.sent >= pictures:
                return False
            self.configure(encoder.codec, tick, "detail", 5000, 1200)
        elif slow:
            # Spend spare capacity only after the initial burst has been
            # paid for. A live hold confirms the path even without new data.
            if (
                now < self.credit_at
                or self.sent >= 42
                or self.extra >= (210_000 if self.large else 50_000)
            ):
                return False
            self.configure(encoder.codec, tick, "gradual", 3000 if self.large else 1000, 850)
        elif self.large and self.quick:
            self.configure(encoder.codec, tick, "texture", 2300, 850)
        elif self.large:
            if self.sent >= 7 or self.extra >= 28_000:
                return False
            self.configure(encoder.codec, tick, "texture", 2450, 850)
        else:
            if self.sent >= 12 or self.extra >= 20_000:
                return False
            self.configure(encoder.codec, tick, "text", 265, 212)
        self.sent += 1
        return True

    def charge(self, length):
        now = self.clock()
        if self.quick:
            # Charge both motion and refinement. Bound accumulated debt
            # during a long drag, and never bank credit from a long pause.
            cost = (length * 1.4 + 350) * 8 / min(self.capacity * 270, self.refill_kbps * 1000)
            due = max(now, self.credit_at) + cost
            # Once gradual sending starts, pay for the whole picture even
            # when the refill allowance is below one picture per six seconds.
            self.credit_at = due if self.phase in ("gradual", "maintain") else min(now + 6, due)
        if not self.sent:
            return
        # Estimate headers and parity conservatively, with no carried credit
        # after silence. Motion always cancels pending idle work.
        if self.sent > 1:
            self.extra += length
        rate = min(self.capacity, self.fast_cap_kbps * 4 // 3 if self.fast else 500)
        delay = (length * 1.4 + 350) * 8 / (rate * 1000)
        if self.sent == 1:
            self.finish = now + delay
            guard = 0.18 if self.fast else (0.39 if self.large else 0.49)
            if self.quick:
                guard = 0.09 if self.large or self.fast else 0.16
            self.busy_until = now + max(delay, guard)
        else:
            self.finish = max(self.finish, now) + delay
            # Keep the link busy across clock quantization while bounding
            # the allowed queue to less than three ticks.
            self.busy_until = self.finish - 0.08


class Budget:
    """Target bitrate for an encoder we cannot pace ourselves (VideoToolbox).

    The transport forwards each receiver report: the receiver's byte count and
    clock, the age of the frame it acknowledged and the rate its latest packet
    train arrived at. That rate is the link's drain rate whenever trains arrive
    faster than the link drains (the worker paces at twice it, so they do), so
    it bounds the target — the median of the last five seconds of samples: a
    report that lands two packets into a train under-reads the link, a shaper
    releasing late packets back to back over-reads it, and one sample alone
    moves nothing. The median still wanders a few per cent, so the bound pulls
    the target down only when it is more than a tenth above it, and a raise
    within a tenth of the bound waits. A backlog on the way shows as the
    acknowledged frame ageing while we keep sending; a still screen ages too,
    but sends almost nothing, so only an active sender's age counts, and one
    keyframe's worth of serialization on the link is not a backlog. The age
    also swings with where a report falls between two frames (the receiver
    reports every 25 to 60 ms), so only three reports in a row past the
    allowance cut. Additive increase, multiplicative decrease, as everywhere.
    """

    RATE_WINDOW = 5.0

    def __init__(self, max_kbps, *, start_kbps=2500, min_kbps=300, share=0.7, clock=time.monotonic):
        if not 300 <= max_kbps <= 50000:
            raise ValueError("bitrate ceiling must be 300..50000 kbps")
        self.max_kbps = max_kbps
        self.min_kbps = min_kbps
        self.share = share
        self.clock = clock
        self.feedback = SimpleQueue()
        self.target = min(max_kbps, max(min_kbps, start_kbps))
        self.capacity = None
        self.rates = deque()  # (time, sample) of the last RATE_WINDOW seconds
        self.floor = math.inf  # lowest age of the last five seconds
        self.previous = None
        self.recent = deque()
        self.units = deque()
        self.ages = deque()
        self.hot = 0
        self.last_age = self.last_sample = 0
        self.samples = 0
        self.last_cut = -math.inf
        self.last_raise = clock()
        self.reason = "start"

    def report(self, ms, total, age, sample=0):
        self.feedback.put((ms, total, age, sample, self.clock()))

    def sent(self, length):
        """Every access unit handed to the transport."""
        now = self.clock()
        self.recent.append(now)
        while self.recent and self.recent[0] < now - 1.0:
            self.recent.popleft()
        self.units.append((now, length))
        while self.units and self.units[0][0] < now - 2.0:
            self.units.popleft()

    def bound(self):
        return self.max_kbps if self.capacity is None else int(self.capacity * self.share)

    def poll(self):
        """Apply the reports queued so far; the target when it moved, else None."""
        moved = False
        while True:
            try:
                ms, total, age, sample, now = self.feedback.get_nowait()
            except Empty:
                break
            while self.recent and self.recent[0] < now - 1.0:
                self.recent.popleft()
            while self.units and self.units[0][0] < now - 2.0:
                self.units.popleft()
            if self.previous is not None:
                stamp, amount = self.previous
                if total < amount or ms < stamp:
                    # A new receiver: its floor and its link are unknown again.
                    self.ages.clear()
                    self.hot = 0
                    self.capacity = None
                    self.rates.clear()
            self.previous = (ms, total)
            self.last_age, self.last_sample = age, sample
            # The floor is learned while sending only: an idle age says
            # nothing about the path.
            active = len(self.recent) >= 8
            if active:
                self.ages.append((now, age))
                while self.ages and self.ages[0][0] < now - 5.0:
                    self.ages.popleft()
                self.floor = min(a for _, a in self.ages)
            if sample:
                self.samples += 1
                self.rates.append((now, sample))
                while self.rates and self.rates[0][0] < now - self.RATE_WINDOW:
                    self.rates.popleft()
                # The first sample is all there is; after it, three agree before the bound moves.
                if self.capacity is None or len(self.rates) >= 3:
                    middle = statistics.median(rate for _, rate in self.rates)
                    self.capacity = max(150, min(int(middle), 12000))
            # The largest frame of the last two seconds (a keyframe) takes
            # its serialization time through the link on its own.
            backlog = 0.1 + (max((length for _, length in self.units), default=0) * 8 / (self.capacity * 1000) if self.capacity else 0.0)
            active = len(self.recent) >= 8
            self.hot = self.hot + 1 if active and age - self.floor > backlog else 0
            if (
                self.hot >= 3
                and now - self.last_cut > 0.3
                and self.target > self.min_kbps
            ):
                self.last_cut = now
                self.target = max(self.min_kbps, self.target // 2)
                self.reason = f"cut age {age * 1000:.0f} ms"
                moved = True
            # The bound is the estimate's noise within a tenth either way: a
            # dip has to exceed that to pull the target down, and the target
            # may sit that far above it, so the two stop chasing each other.
            if self.target > self.bound() * 1.1:
                self.target = max(self.min_kbps, self.bound())
                self.reason = f"bound capacity {self.capacity}"
                moved = True
        now = self.clock()
        if moved or self.hot or now - self.last_raise < 1.0 or now - self.last_cut < 2.0:
            return self.target if moved else None
        # The ceiling is exact; only a bound from the link estimate is noisy.
        bound, slack = (self.max_kbps, 1.0) if self.bound() >= self.max_kbps else (self.bound(), 1.1)
        if self.target >= bound / slack:
            return None
        self.last_raise = now
        self.target = min(bound, int(self.target * 1.25) + 1)
        self.reason = "raise"
        return self.target
