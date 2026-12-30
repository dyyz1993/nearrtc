import unittest
from types import SimpleNamespace

import numpy as np

from focus import DesktopEncoder, Mosaic, planes
from refine import Refinement
from score_moving import score as score_moving
from score_quick import summarize_trace
from settle_bench import MOTION_CYCLE, PROFILES


class QuickTests(unittest.TestCase):
    def setUp(self):
        self.now = 0
        self.policy = Refinement(quick=True, clock=lambda: self.now)
        self.encoder = SimpleNamespace(
            changed_at=25,
            last_sent=25,
            filter=SimpleNamespace(fraction=0.5),
            codec=SimpleNamespace(),
        )

    def test_motion_refresh_is_prompt_and_avoids_periodic_idr_spikes(self):
        enc = DesktopEncoder(
            265, long_gop=True, settle=True, lean=True, eco=True, controller=self.policy
        )
        raw = np.full((3240, 3840), 128, np.uint8)
        self.assertTrue(enc.encode(raw, 0)[0])
        enc.gop_size = 120
        raw[:192, :256] = 64
        self.assertFalse(enc.encode(raw, 120)[0])
        raw[:192, :256] = 80
        self.assertTrue(enc.encode(raw, 121, True)[0])
        self.assertEqual(self.policy.current, (265, 96))
        raw[:192, :256] = 32
        self.assertFalse(enc.encode(raw, 122)[0])
        self.assertEqual(self.policy.current, (265, 212))
        enc.gop_size = 600
        raw[:192, :256] = 180
        self.assertTrue(enc.encode(raw, 721)[0])
        self.assertEqual(self.policy.phase, "repair")
        self.assertFalse(enc.encode(None, 724)[0])
        self.assertEqual(self.policy.current, (265, 212))

    def test_guard_can_be_cancelled_and_refresh_bypasses_it(self):
        self.assertFalse(self.policy.idle(self.encoder, 27, False))
        self.policy.active(self.encoder.codec, 27)
        self.encoder.changed_at = 27
        self.assertFalse(self.policy.idle(self.encoder, 28, False))
        self.assertTrue(self.policy.idle(self.encoder, 29, True))
        self.assertEqual(self.policy.phase, "reset")

    def test_no_idle_debt_forgiveness_until_live_feedback(self):
        self.policy.charge(120000)
        self.assertEqual(self.policy.credit_at, 6)
        self.assertTrue(self.policy.idle(self.encoder, 28, False))
        self.policy.sent = 8
        self.policy.extra = 33000
        self.policy.report(400, 9000, 0.3, 510)
        self.assertFalse(self.policy.idle(self.encoder, 40, False))
        self.now = 6.1
        self.assertFalse(self.policy.idle(self.encoder, 206, False))
        self.policy.report(6100, 9000, 6.4)
        self.assertTrue(self.policy.idle(self.encoder, 207, False))
        self.assertEqual(self.policy.phase, "gradual")
        self.policy.charge(12000)
        self.assertFalse(self.policy.idle(self.encoder, 208, False))
        self.policy.active(self.encoder.codec, 209)
        self.assertEqual(self.policy.phase, "motion")
        self.assertEqual(self.policy.extra, 0)
        self.assertEqual(self.encoder.codec.max_bit_rate, 265000)

    def test_sustained_rate_only_limits_gradual_refinement(self):
        with self.assertRaises(ValueError):
            Refinement(quick=True, refill_kbps=0)
        with self.assertRaises(ValueError):
            Refinement(quick=True, refill_kbps=136)
        limited = Refinement(quick=True, clock=lambda: self.now, refill_kbps=36)
        for controller in (limited, self.policy):
            self.assertEqual(controller.active(self.encoder.codec, 25), 265)
            self.assertTrue(controller.idle(self.encoder, 28, False))
            controller.charge(3000)
            self.assertEqual(controller.busy_until, 0.09)
        self.assertAlmostEqual(limited.credit_at, (3000 * 1.4 + 350) * 8 / 36000)
        self.assertAlmostEqual(self.policy.credit_at, (3000 * 1.4 + 350) * 8 / 135000)

    def test_very_low_refill_keeps_full_debt_until_motion_resumes(self):
        limited = Refinement(quick=True, clock=lambda: self.now, refill_kbps=5)
        limited.phase = "gradual"
        limited.charge(12000)
        self.assertGreater(limited.credit_at, 25)
        self.now = 9
        limited.phase = "maintain"
        limited.charge(180)
        self.assertGreater(limited.credit_at, 25)
        limited.active(self.encoder.codec, 302)
        limited.charge(1000)
        self.assertEqual(limited.credit_at, 15)

    def test_repeated_hold_keeps_the_reference_chain(self):
        self.policy.sent = 42
        self.policy.extra = 214000
        self.now = 9
        self.policy.report(8500, 20000, 8)
        self.assertFalse(self.policy.idle(self.encoder, 294, False))
        self.assertTrue(self.policy.idle(self.encoder, 295, False))
        self.assertEqual(self.policy.phase, "maintain")
        self.assertEqual(self.policy.sent, 43)

    def test_filtered_bounds_match_whole_picture_at_partial_blocks(self):
        # Test luma and both chroma planes at unaligned bottom/right edges.
        size = (232, 136)
        rng = np.random.default_rng(42)
        pic = rng.integers(16, 236, (204, 232), np.uint8)
        for block in (8, 16, 32, 64, 96):
            for y, x in [(32, 64), (112, 200)]:
                m = Mosaic(size)
                m.apply(pic.copy(), block)
                raw = pic.copy()
                raw[y : y + 16, x : x + 24] = 9
                actual = raw.copy()
                m.apply(actual, block, original=raw)
                expected = raw.copy()
                for i, plane in enumerate(planes(expected, size)):
                    w = block if i == 0 else block // 2
                    target = np.repeat(
                        np.repeat(m.hold, 8 if i == 0 else 4, axis=0), 8 if i == 0 else 4, axis=1
                    )
                    full = np.pad(
                        plane, ((0, -plane.shape[0] % w), (0, -plane.shape[1] % w)), mode="edge"
                    )
                    averages = full.reshape(full.shape[0] // w, w, -1, w).mean((1, 3))
                    coarse = np.rint(averages.repeat(w, axis=0).repeat(w, axis=1))[
                        : plane.shape[0], : plane.shape[1]
                    ]
                    plane[target > 0] = coarse[target > 0]
                # OpenCV kernels may round half intensities in either direction.
                np.testing.assert_allclose(actual, expected, atol=1)

    def test_long_hold_scoring_preserves_the_five_second_snapshot(self):
        pixels = [[1600, 90], [6200, 360], [7100, 382], [15700, 908], [24100, 1400]]
        d = {
            "desktop": {
                "variant": "quick",
                "target": 265,
                "keys": [0],
                "refinements": [382, 908, 1400],
            },
            "errors": [],
            "stats": [
                {
                    "quality": [
                        [i, q, 0.9, 600]
                        for (_, i), q in zip(pixels, [0.91, 0.3, 0.53, 0.74, 0.92], strict=True)
                    ]
                }
            ],
            "source": {str(i): t for t, i in pixels},
            "pixels": pixels,
            "seconds": 30,
            "network": "sustained",
            "capacity": 0.5,
            "seed": 91,
            "injected": [2],
            "repaired": 1,
            "wire": [30000, 15000],
            "repeat_bits": 400,
            "media_bits": [20000, 10000],
            "events": [],
        }
        row, _ = summarize_trace(d)
        self.assertEqual(row["wire_kbps"], 1)
        self.assertEqual(row["texture_at_5000"], 0.53)
        self.assertEqual(row["texture_ms"], 18100)
        self.assertEqual(row["texture_end"], 0.92)
        self.assertEqual(row["changed"], 2)
        self.assertFalse(row["full_rate"])
        d["network"] = "extended"
        d["seconds"] = 90
        self.assertEqual(summarize_trace(d)[0]["texture_at_60000"], 0.92)
        d["network"] = "random"
        d["seconds"] = 11
        with self.assertRaises(ValueError):
            summarize_trace(d)

    def test_moving_outages_require_post_link_motion_and_keep_deadline_misses(self):
        pixels = [[200, 0], [1600, 88], [1800, 96], [2000, 98], [6240, 360], [6400, 366]]
        d = {
            "network": "moving",
            "seed": 103,
            "seconds": 20,
            "capacity": 0.5,
            "view": "paced",
            "fps": 30,
            "lost": 0,
            "overflow": 0,
            "errors": [],
            "injected": [0, 5, 1, 3, 0],
            "desktop": {
                "motion_cycle": list(MOTION_CYCLE),
                "target": 265,
                "windows": [list(w) for w in PROFILES["moving"]],
                "variant": "quick",
                "refinements": [],
                "keys": [0],
            },
            "wire": [8000000, 200000],
            "source": {str(i): 0 for _, i in pixels},
            "pixels": pixels,
            "stats": [{"quality": [[i, 0.4, 0.8, 573 if i == 96 else 600] for _, i in pixels]}],
        }
        r = score_moving(d)
        self.assertEqual((r["shown"], r["changed"], r["timely_fps"]), (5, 4, 0.15))
        self.assertEqual((r["first_cut_ms"], r["second_cut_ms"]), (430, 330))
        self.assertEqual(r["post_cut_ms"], 380)
        self.assertEqual(r["total"], 410)
        d["injected"][3] = 0
        with self.assertRaises(ValueError):
            score_moving(d)
