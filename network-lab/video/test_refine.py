import unittest
from types import SimpleNamespace

from refine import Refinement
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
