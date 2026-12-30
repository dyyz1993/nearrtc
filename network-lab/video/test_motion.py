import unittest

from motion import LEVELS, LiveEncoder, Motion
from score_motion import distorted


class FeedbackTest(unittest.TestCase):
    def test_constant_high_delay_alone_does_not_trigger_a_downgrade(self):
        policy = Motion()
        for t in range(0, 2000, 30):
            policy.report(t, t * 1500, 0.620)
        self.assertEqual(policy.choose(), 7)

    def test_headroom_caps_upward_probes_and_allows_downshift(self):
        policy = Motion(live=True, reserve=True)
        self.assertEqual(policy.choose(), 6)
        for t in range(0, 6000, 30):
            policy.report(t, t * 2400, 0.25)
            self.assertLessEqual(policy.choose(), 6)
        for t in range(6000, 6900, 30):
            policy.report(t, 6000 * 2400 + (t - 6000) * 250, 0.45)
        self.assertEqual(policy.choose(), 3)

    def test_no_new_data_is_not_a_queue_sample(self):
        policy = Motion(initial=1)
        for t in range(0, 1600, 200):
            policy.report(t, t * 17, 0.250)
            for delta in range(25, 180, 25):
                policy.report(t + delta, t * 17, 0.25 + delta / 1000)
        self.assertEqual(policy.queue_ms, 0)
        self.assertEqual(policy.choose(), 1)

    def test_growing_queue_reduces_pixels_before_abandoning_motion(self):
        for rate, target in [(2000, 3), (400, 1), (150, 0)]:
            with self.subTest(rate=rate):
                policy = Motion()
                for t in range(0, 990, 30):
                    policy.report(t, t * rate // 8, 0.25 if t < 480 else 0.45)
                choice = policy.choose()
                self.assertEqual(choice, target)
                self.assertEqual(LEVELS[choice].fps, 15 if target else 5)

    def test_burst_can_promote_after_a_stable_interval(self):
        policy = Motion(initial=2)
        for t in range(0, 1100, 30):
            policy.report(t, t * 280, 0.250)
        self.assertEqual(policy.choose(), 3)
        self.assertEqual(policy.choose(), 3)

    def test_live_switch_starts_with_idr(self):
        encoder = LiveEncoder()
        raw = bytes([128]) * (2560 * 2160)
        for i, level in enumerate((1, 2, 3, 0)):
            key, packet = encoder.encode(raw, i * 60, level, False)
            self.assertTrue(key)
            self.assertTrue(packet)
            self.assertIsNone(encoder.encode(raw, i * 60 + 1, level, False))

    def test_sparse_damage_requires_four_material_differences(self):
        expected = [128] * 128
        self.assertFalse(distorted([144] * 3 + expected[3:], expected))
        self.assertTrue(distorted([144] * 4 + expected[4:], expected))
        with self.assertRaises(ValueError):
            distorted([], expected)
