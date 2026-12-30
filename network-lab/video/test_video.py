"""Fast deterministic tests for the video timing model and its measurements."""

import unittest

from replay import PLAYOUT, arrival, display, schedule
from score import passes, verify


class VideoClockTests(unittest.TestCase):
    def test_fallback_only_after_feedback_at_next_idr(self):
        class Fixed:
            def sent(self, *_):
                pass

            def feedback(self, *_):
                return 12_000_000

        sizes = [20000] * 120
        low = [5000] * 120
        for capacity, expected in [(25, []), (6, [1])]:
            ready, used, total = schedule(
                sizes, [capacity] * 3, 12_000_000, ref=Fixed(), fallback=low
            )
            self.assertEqual(len(ready), 120)
            self.assertEqual(used, expected)
            self.assertEqual(total, sum(sizes) - len(expected) * 60 * 15000)

    def test_packet_straddles_a_capacity_change(self):
        self.assertEqual(arrival(6_999_500, 12_000, [16, 8, 16]), 7_000_500)

    def test_no_early_display_even_with_spare_bandwidth(self):
        selected, stats = display([5_000, 22_000, 39_000])
        self.assertEqual(selected, [0, 1, 2])
        self.assertEqual(stats["age_p95_ms"], PLAYOUT / 1000)

    def test_late_frame_causes_hold_then_skip(self):
        selected, stats = display([PLAYOUT, PLAYOUT + 25_000, PLAYOUT + 30_000])
        self.assertEqual(selected, [0, 0, 2])
        self.assertEqual(stats["missing"], 1)

    def test_counts_leading_blank_and_missing_tail(self):
        selected, stats = display([PLAYOUT + 100, PLAYOUT + 60_000, PLAYOUT + 70_000])
        self.assertEqual(selected, [-1, 0, 0])
        self.assertEqual((stats["blank"], stats["unseen_tail"]), (1, 2))

    def test_rejects_disagreement_with_barcode(self):
        with self.assertRaises(ValueError):
            verify(
                {"stats": {"blank": 0, "unique": 1320}},
                {
                    "total_video_frames": 1320,
                    "overall": {"decoded_frames": 1320, "unique_frames": 1300},
                },
            )

    def test_stale_but_smooth_display_fails(self):
        baseline = {"delivered_fps": 53, "drop_pct": 10, "age_p95_ms": 1000}
        result = {
            "delivered_fps": 60,
            "drop_pct": 0,
            "interval_p95_ms": 17,
            "freeze_count": 0,
            "age_p95_ms": 900,
        }
        self.assertFalse(passes(baseline, result))
        self.assertTrue(passes(baseline, {**result, "age_p95_ms": 180}))


if __name__ == "__main__":
    unittest.main()
