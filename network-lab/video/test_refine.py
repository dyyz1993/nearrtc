import unittest
from types import SimpleNamespace

from refine import Budget, Refinement
from score_auto import details


class ControlTests(unittest.TestCase):
    def setUp(self):
        self.now = 0.0
        self.encoder = SimpleNamespace(
            codec=SimpleNamespace(), filter=SimpleNamespace(fraction=0.4)
        )
        self.ctl = Refinement(clock=lambda: self.now)

    def step(self, ms, amount, sample, age=0.25):
        self.now += 0.07
        self.ctl.report(ms, amount, age, sample)
        return self.ctl.active(self.encoder.codec, ms // 33)

    def test_upgrade_hysteresis_and_fast_fallback(self):
        self.assertEqual(self.step(50, 2000, 3100), 265)
        self.assertEqual(self.step(100, 2000, 3100), 265)
        self.assertEqual(self.step(150, 4000, 1050), 265)
        self.assertEqual(self.step(200, 5000, 3000), 265)
        self.assertEqual(self.step(250, 6000, 3000), 1350)
        self.assertEqual(self.step(300, 7000, 500), 265)
        self.assertEqual(self.encoder.codec.max_bit_rate, 265000)
        self.assertEqual(self.encoder.codec.rc_buffer_size, 212000)
        self.step(350, 8000, 3050)
        self.assertGreater(self.step(400, 9000, 3050), 265)
        self.assertEqual(self.step(450, 10000, 3050, age=0.55), 265)

    def test_clock_reset_and_stale_pulses(self):
        self.step(500, 2000, 2500)
        self.step(550, 4000, 2500)
        self.assertTrue(self.ctl.fast)
        self.now += 1
        self.assertEqual(self.step(600, 4000, 3000), 265)
        self.step(650, 6000, 2200)
        self.assertEqual(self.step(10, 800, 2100), 265)
        self.assertFalse(self.ctl.fast)

    def test_fast_cap_bounds_recovered_rate_and_pacing(self):
        for bad in (244, 0, 4501):
            with self.assertRaises(ValueError, msg=bad):
                Refinement(clock=lambda: self.now, fast_cap_kbps=bad)
        # The default leaves the recovered rate at 45% of the sample, 4500 at most.
        self.assertEqual(self.ctl.fast_cap_kbps, 4500)
        self.ctl = Refinement(clock=lambda: self.now, fast_cap_kbps=1000)
        self.assertEqual(self.step(50, 2000, 3100), 265)
        self.assertEqual(self.step(100, 4000, 3100), 1000)
        self.assertEqual(self.encoder.codec.bit_rate, 1000000)
        self.assertEqual(self.step(150, 6000, 12000), 1000)
        # Pacing follows the cap at 4/3 like the default (4500 -> 6000):
        # 16 kB at 1333 kbit/s is 136 ms, at the default 6000 it would be 30 ms.
        self.ctl.sent = 1
        self.ctl.charge(16000)
        self.assertGreater(self.ctl.finish - self.now, 0.13)
        self.assertLess(self.ctl.finish - self.now, 0.15)

    def test_feedback_is_required_and_motion_preempts_refinement(self):
        self.assertTrue(self.ctl.idle(self.encoder, 1, False))
        self.ctl.charge(4000)
        self.assertFalse(self.ctl.idle(self.encoder, 2, False))
        self.now = 0.6
        self.assertFalse(self.ctl.idle(self.encoder, 20, False))
        self.ctl.report(600, 4000, 0.3, 490)
        self.assertTrue(self.ctl.idle(self.encoder, 21, False))
        self.assertEqual(self.encoder.codec.bit_rate, 2450000)
        self.ctl.charge(16000)
        self.assertFalse(self.ctl.idle(self.encoder, 22, False))
        self.assertEqual(self.ctl.active(self.encoder.codec, 23), 265)
        self.assertEqual(self.ctl.sent, 0)
        self.assertEqual(self.ctl.extra, 0)
        self.assertEqual(self.encoder.codec.bit_rate, 265000)

    def test_small_mask_uses_a_separate_detail_budget(self):
        self.encoder.filter.fraction = 0.2
        self.ctl.idle(self.encoder, 1, False)
        self.ctl.charge(2000)
        self.now = 0.55
        self.ctl.report(350, 5000, 0.31, 3100)
        self.ctl.report(450, 8000, 0.30, 3000)
        self.assertTrue(self.ctl.idle(self.encoder, 18, False))
        self.assertEqual(self.ctl.phase, "detail")
        self.ctl.extra = 55000
        self.assertFalse(self.ctl.idle(self.encoder, 19, False))
        self.ctl.active(self.encoder.codec, 20)
        self.assertEqual(self.ctl.extra, 0)

    def test_idle_upgrade_and_bound(self):
        self.ctl.idle(self.encoder, 1, False)
        self.ctl.charge(18000)
        self.now = 0.55
        self.ctl.report(350, 5000, 0.31, 3150)
        self.ctl.report(450, 8000, 0.30, 3000)
        self.assertTrue(self.ctl.idle(self.encoder, 18, False))
        self.assertEqual(self.ctl.phase, "detail")
        self.ctl.extra = 280000
        self.assertFalse(self.ctl.idle(self.encoder, 19, False))
        self.assertTrue(self.ctl.idle(self.encoder, 20, True))
        self.assertEqual(self.ctl.phase, "reset")

    def test_frozen_picture_excluded_and_late_retransmission_counted_separately(self):
        pixels = [[1600, 88], [2100, 90], [5000, 270], [5810, 340], [6600, 362]]
        d = {
            "desktop": {"variant": "eco", "target": 265, "keys": [0], "refinements": [362]},
            "errors": [],
            "stats": [
                {"quality": [[i, 0.53, 0.8 if i in (90, 362) else 0.98, 600] for _, i in pixels]}
            ],
            "source": {str(i): t for t, i in [*pixels, (6000, 360)]},
            "pixels": pixels,
            "seconds": 11,
            "network": "handoff",
            "capacity": 0.5,
            "seed": 91,
            "injected": [0, 10, 0, 4, 0],
            "repaired": 3,
            "wire": [11000, 1000],
        }
        row, _ = details(d)
        self.assertEqual(row["first_text"], 0.8)
        self.assertEqual(row["first_ms"], 600)
        self.assertEqual(row["changed"], 4)
        self.assertEqual(row["timely_fps"], round(2 / 3.5, 2))
        self.assertEqual(row["texture_50_ms"], 600)
        self.assertIsNone(row["texture_ms"])


class BudgetTests(unittest.TestCase):
    def setUp(self):
        self.now = 0.0
        self.ctl = Budget(8000, clock=lambda: self.now)

    def feed(self, frames=10, length=5000):
        for _ in range(frames):
            self.ctl.sent(length)

    def report(self, ms, total, age, sample, seconds=0.04):
        self.now += seconds
        self.ctl.report(ms, total, age, sample)
        return self.ctl.poll()

    def test_fast_link_raises_one_step_per_second_to_the_ceiling(self):
        self.feed()
        self.assertEqual(self.report(50, 1000, 0.05, 100000), None)
        self.assertEqual(self.ctl.capacity, 12000)
        raises = []
        for second in range(1, 8):
            self.feed()
            raises.append(self.report(50 + second * 40, 1000 + second * 50, 0.05, 100000, 1.0))
        self.assertEqual(raises, [3126, 3908, 4886, 6108, 7636, 8000, None])
        self.assertEqual(self.ctl.target, 8000)

    def test_link_rate_bounds_the_target_and_one_sample_moves_nothing(self):
        self.feed()
        self.report(50, 1000, 0.05, 100000)
        self.assertEqual(self.ctl.capacity, 12000)
        # A 5 Mbit/s link: three samples agree before the bound comes down.
        for n in (1, 2, 3):
            self.feed()
            self.report(50 + n * 40, 1000 + n * 1000, 0.05, 5000, 0.4)
        self.assertEqual((self.ctl.capacity, self.ctl.bound()), (5000, 3500))
        # A report two packets into a train under-reads the link, a shaper
        # releasing late packets back to back over-reads it.
        for n, sample in enumerate((652, 2580), 4):
            self.feed()
            self.assertEqual(self.report(50 + n * 40, 1000 + n * 1000, 0.05, sample, 0.4), None)
        self.assertEqual(self.ctl.capacity, 5000)
        # The cap falls to 2 Mbit/s: once half the window says so, down before anything queues.
        moved = None
        for n in range(6, 13):
            self.feed()
            moved = self.report(50 + n * 40, 1000 + n * 1000, 0.05, 2000, 0.4) or moved
        self.assertEqual((self.ctl.capacity, moved, self.ctl.reason), (2000, 1400, "bound capacity 2000"))

    def test_bound_and_target_leave_each_other_alone_within_a_tenth(self):
        """The median of the samples wanders a few per cent on a steady link;
        the target must not chase it, either way."""
        self.feed()
        self.report(50, 1000, 0.05, 2000)
        self.assertEqual((self.ctl.capacity, self.ctl.target), (2000, 1400))
        # The estimate dips 8%: no pull.
        for n in (1, 2, 3):
            self.feed()
            self.assertEqual(self.report(90 + n * 40, 1000 + n * 1000, 0.05, 1850, 0.4), None)
        self.assertEqual((self.ctl.capacity, self.ctl.target), (1850, 1400))
        # ... and reads 8% high: no raise, 1400 is within a tenth of 1512.
        for n in range(4, 9):
            self.feed()
            self.assertEqual(self.report(210 + n * 40, 5000 + n * 1000, 0.05, 2160, 0.4), None)
        self.assertEqual((self.ctl.capacity, self.ctl.target), (2160, 1400))
        # The cap halves: once half the window says so, down before anything queues.
        moved = None
        for n in range(9, 16):
            self.feed()
            moved = self.report(570 + n * 40, 10000 + n * 1000, 0.05, 1000, 0.4) or moved
        self.assertEqual((self.ctl.capacity, moved, self.ctl.reason), (1000, 700, "bound capacity 1000"))

    def aged(self, count, age=0.3, sample=100000, step=0.04):
        """`count` reports in a row whose acknowledged frame is `age` old, from
        a receiver whose byte count keeps growing."""
        out = []
        for _ in range(count):
            self.feed()
            self.now += step
            self.ctl.report(self.ctl.previous[0] + 40, self.ctl.previous[1] + 1000, age, sample)
            out.append(self.ctl.poll())
        return out

    def test_queue_delay_needs_three_reports_and_halves_an_active_sender_only(self):
        self.feed()
        self.assertEqual(self.report(50, 1000, 0.05, 100000), None)
        # One or two old reports are the receiver reporting between frames.
        self.assertEqual(self.aged(2), [None, None])
        self.assertEqual(self.aged(1), [1250])
        self.assertTrue(self.ctl.reason.startswith("cut age 300 ms"))
        # At most one cut per 300 ms, whatever keeps coming.
        self.assertEqual(self.aged(1), [None])
        self.now += 0.3
        self.assertEqual(self.aged(1), [625])
        self.now += 0.3
        self.assertEqual(self.aged(1), [312])
        self.now += 0.3
        self.assertEqual(self.aged(1), [300])
        # A still screen ages the same way but sends nothing: no cut, the
        # floor does not follow the idle age, and the target may recover.
        self.now += 5.0
        self.assertEqual(self.report(5250, 6000, 5.3, 0, 5.0), 376)
        self.assertEqual(self.ctl.floor, 0.05)

    def test_no_raise_right_after_a_cut_and_never_below_the_floor(self):
        self.feed()
        self.assertEqual(self.report(50, 1000, 0.05, 100000), None)
        self.assertEqual(self.aged(3)[-1], 1250)
        self.feed()
        self.assertEqual(self.report(130, 3000, 0.05, 100000, 1.0), None)
        self.feed()
        self.assertEqual(self.report(170, 4000, 0.05, 100000, 1.0), 1563)
        moves = self.aged(8, step=0.5)
        self.assertEqual(moves, [None, None, 781, 390, 300, None, None, None])
        self.assertEqual(self.ctl.target, 300)
        self.assertEqual(self.ctl.poll(), None)

    def test_one_keyframes_worth_of_serialization_is_not_a_backlog(self):
        # 2 Mbit/s link: a 60 KB keyframe takes 240 ms through it, and the
        # frames behind it age by as much without anything being wrong.
        self.feed()
        self.report(50, 1000, 0.05, 2000)
        self.assertEqual(self.ctl.target, 1400)
        self.feed(1, length=60_000)
        self.assertEqual(self.aged(2, age=0.33, sample=2000), [None, None])
        # Past the allowance it still takes three in a row.
        self.assertEqual(self.aged(3, age=0.4, sample=2000), [None, None, 700])
        # The allowance follows the frames: two seconds without a big one and
        # a 300 ms age is past the floor by 250 ms again.
        self.now += 2.0
        self.feed()
        self.assertEqual(self.report(290, 5000, 0.05, 2000), 876)
        self.assertEqual(self.aged(3, age=0.3, sample=2000), [None, None, 438])

    def test_new_receiver_resets_floor_and_link(self):
        self.feed()
        self.assertEqual(self.report(50, 1000, 0.05, 2000), 1400)
        self.assertEqual(self.report(90, 2000, 0.05, 2000), None)
        self.assertEqual(self.ctl.target, 1400)
        # Fewer bytes or an earlier clock: the reports come from a new viewer.
        self.assertEqual(self.report(10, 100, 0.4, 0), None)
        self.assertIsNone(self.ctl.capacity)
        self.assertEqual(self.ctl.floor, 0.4)
        self.assertEqual(self.ctl.bound(), 8000)
        self.feed()
        self.assertEqual(self.report(50, 200, 0.4, 0, 1.0), 1751)
        for bad in (299, 50001):
            with self.assertRaises(ValueError):
                Budget(bad)
