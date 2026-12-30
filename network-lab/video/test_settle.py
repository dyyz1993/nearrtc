import unittest

from score_eco import breakdown, comparable, data_fragments
from score_settle import recovery, score
from settle_bench import PauseTrial, source


class StoppingTests(unittest.TestCase):
    def test_recovery_uses_held_intervals(self):
        self.assertEqual(recovery([(100, 0.91), (250, 0.89), (400, 0.91)], 600), 400)
        self.assertEqual(recovery([(10, 0.90), (210, 0.70)], 500), 10)
        self.assertIsNone(recovery([(10, 0.7), (310, 0.92)], 500))
        self.assertIsNone(recovery([], 500))

    def test_traffic_match_includes_reverse_and_uses_raw_bits(self):
        self.assertTrue(comparable((1100, 110), (1000, 100)))
        self.assertFalse(comparable((1101, 99), (1000, 100)))
        self.assertFalse(comparable((1000, 211), (1000, 100)))
        self.assertFalse(comparable((880, 220), (1000, 100)))

    def test_forward_byte_balance(self):
        self.assertEqual(data_fragments(960), 3)
        d = {
            "desktop": {"refinements": [2], "sizes": [927, 927]},
            "kind": "near",
            "protected": "balanced",
            "source": {"0": 0, "2": 33},
            "seconds": 11,
            "wire": [3208 * 8, 100],
            "media_bits": [2406 * 8, 802 * 8],
            "datagrams": [6, 2],
        }
        r = breakdown(d)
        self.assertEqual(r["active_payload"], r["idle_payload"])
        self.assertEqual(r["repair_wire"], round(802 * 8 / 11000, 2))
        d["wire"][0] += 1
        with self.assertRaises(ValueError):
            breakdown(d)

    def test_schedule(self):
        self.assertEqual(
            [source(i) for i in (45, 46, 119, 120, 180, 181)], [45, None, None, 143, 203, None]
        )
        trial = PauseTrial.__new__(PauseTrial)
        trial.delays = {}
        trial.arm(45)
        trial.arm(180)
        self.assertEqual(
            [round((v - 1.5) * 1000) for v in list(trial.delays.values())[:6]],
            [35, 85, 155, 250, 370, 520],
        )
        trial.arm(47, requested=True)
        self.assertEqual(len(trial.delays), 12)
        self.assertAlmostEqual(trial.due(392), 6.52)
        self.assertAlmostEqual(trial.due(123 * 2), 4.1)

    def test_no_idle_fps_or_early_recovery(self):
        pixels = [[1600, 88], [1850, 92], [2100, 94], [5900, 350], [6150, 360], [10900, 654]]
        d = {
            "desktop": {
                "variant": "settle",
                "target": 550,
                "keys": [0],
                "refinements": [92, 94, 654],
            },
            "errors": [],
            "stats": [{"quality": [[i, 0.91, 0.6, 600] for _, i in pixels]}],
            "source": {str(i): t for t, i in [*pixels, (1500, 90)]},
            "network": "random",
            "capacity": 1,
            "seed": 91,
            "injected": [4],
            "repaired": 3,
            "pixels": pixels,
            "wire": [11000, 0],
        }
        row, _ = score(d)
        self.assertEqual(row["code_ms"], 350)
        self.assertEqual(row["texture_ms"], 150)
        self.assertEqual(row["shown"], 3)
        self.assertEqual(row["age_ms"], 133)
        self.assertEqual(row["age_p95_ms"], 150)
        self.assertEqual(row["changed"], 3)
        d["stats"][0]["quality"].pop()
        with self.assertRaises(ValueError):
            score(d)
