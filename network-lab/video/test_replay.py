import json
import tempfile
import unittest
from pathlib import Path

import numpy as np

from focus import DesktopEncoder, Mosaic
from refine import Refinement
from score_replay import load, recoveries, score
from settle_bench import MOTION_CYCLE, PROFILES


class MotionReplayTests(unittest.TestCase):
    def test_filter_scratch_space_is_bit_exact_including_colour_and_edge_tiles(self):
        size = (160, 104)
        rng = np.random.default_rng(673)
        original = rng.integers(0, 256, (156, 160), dtype=np.uint8)
        scratch = Mosaic(size, reuse=True)
        reference = Mosaic(size)
        for index, block in enumerate((64, 64, 16, 8, 32, 96, 0, 64, 64, 64, 64, 64)):
            raw = original.copy()
            if index in (1, 3, 4):
                raw[-1, -8:] = 128
            if index in (5, 6, 7):
                raw[80:103, 130:] = 100
            a, b = raw.copy(), raw.copy()
            scratch.apply(a, block, original=raw)
            reference.apply(b, block, original=raw)
            np.testing.assert_array_equal(a, b)
            np.testing.assert_array_equal(scratch.hold, reference.hold)
            self.assertEqual(scratch.fraction, reference.fraction)

    def test_replay_preserves_reset_and_returns_to_reserved_rate(self):
        controller = Refinement(replay=True)
        self.assertTrue(controller.quick)
        self.assertEqual(Refinement(quick=True).base_rate, 265)
        enc = DesktopEncoder(
            245, long_gop=True, settle=True, lean=True, eco=True, controller=controller
        )
        raw = np.full((3240, 3840), 128, np.uint8)
        self.assertTrue(enc.encode(raw, 0)[0])
        raw[:128] = 64
        self.assertTrue(enc.encode(raw, 1, True)[0])
        raw[:128] = 128
        self.assertFalse(enc.encode(raw, 2)[0])
        self.assertEqual(controller.current, (245, 196))
        self.assertEqual(enc.latest[0, 0], 128)

    def trace(self):
        # 94 and 364 were captured before restoration. 96 has too little change.
        ids = [0, 94, 96, 98, 364, 366]
        return {
            "network": "moving",
            "source": {str(i): i / 60 * 1000 + 20 for i in ids},
            "pixels": [[i / 60 * 1000 + 300, i] for i in ids],
            "stats": [{"quality": [[i, 0, 0.9, 573 if i == 96 else 574] for i in ids]}],
            "wire": [70000, 2000],
            "capacity": 0.5,
            "mbps": 0.5,
            "seed": 120,
            "view": "paced",
            "fps": 30,
            "seconds": 20,
            "lost": 0,
            "overflow": 0,
            "errors": [],
            "events": [],
            "protected": "replay",
            "injected": [0, 5, 0, 5, 0],
            "desktop": {
                "variant": "replay",
                "motion_cycle": list(MOTION_CYCLE),
                "windows": [list(w) for w in PROFILES["moving"]],
                "keys": [0],
                "refinements": [],
                "input_signature": "same",
                "target": 245,
            },
        }

    def test_recovery_excludes_stale_ids_and_insufficient_change(self):
        d = self.trace()
        row = score(d)
        self.assertEqual([row["cut1_id"], row["cut2_id"]], [98, 366])
        self.assertEqual(row["cut2_encode_ready_ms"], 50)
        self.assertEqual(row["cut2_after_encode_ms"], 280)
        self.assertEqual(row["cut2_delay_ms"], 330)
        self.assertEqual(row["below_threshold"], 1)
        self.assertEqual(row["changed"], 4)
        self.assertFalse(row["full_30"])
        d["desktop"]["target"] = 300
        with self.assertRaises(ValueError):
            score(d)

    def test_missing_last_recovery_cannot_improve_the_mean(self):
        d = self.trace()
        d["stats"][0]["quality"][-1][-1] = 0
        with self.assertRaisesRegex(ValueError, "no changed"):
            list(recoveries(d))

    def test_comparison_requires_shared_input_and_two_traffic_limits(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            d = self.trace()

            def save(mode, target, wire):
                d["desktop"].update(variant=mode, target=target)
                d["protected"] = mode if mode != "tail" else False
                d["wire"] = wire
                (folder / f"moving-500-r30-{mode}.json").write_text(json.dumps(d))

            save("quick", 265, [70000, 10000])
            save("tail", 300, [70000, 10000])
            with self.assertRaisesRegex(ValueError, "incomplete triple"):
                load(folder)
            save("replay", 245, [77000, 11000])
            self.assertTrue(all(r["matched"] for r in load(folder)))
            for wire in ([77001, 10000], [74000, 14001]):
                save("replay", 245, wire)
                rows = load(folder)
                self.assertTrue(all(r["quick_matched"] and not r["matched"] for r in rows))
            d["desktop"]["input_signature"] = "different"
            save("replay", 245, [70000, 10000])
            with self.assertRaisesRegex(ValueError, "shared desktop"):
                load(folder)

    def test_catch_up_after_a_pause_cannot_fill_an_empty_wall_second(self):
        d = self.trace()
        ids = list(range(0, 1200, 2))
        d["source"] = {str(i): i * 1000 / 60 + 20 for i in ids}
        d["stats"][0]["quality"] = [[i, 0, 0.9, 600] for i in ids]
        d["pixels"] = [[round(i * 1000 / 60) + 200, i] for i in ids]
        for entry in d["pixels"]:
            if 4000 <= entry[0] < 6000:
                entry[0] = 5000 + (entry[0] - 4000) * 0.5
        row = score(d)
        self.assertTrue(row["full_30"])
        self.assertEqual(row["min_wall_fps"], 0)
        self.assertEqual(row["seconds_under_30"], 1)
        self.assertGreater(row["over_350ms"], 0)

    def test_latest_keeps_wide_link_and_initial_rate(self):
        latest = Refinement(latest=True)
        self.assertEqual(latest.base_rate, 245)
        self.assertTrue(latest.replay)
        enc = DesktopEncoder(
            latest.base_rate, long_gop=True, settle=True, lean=True, eco=True, controller=latest
        )
        self.assertEqual(latest.active(enc.codec, 0), 245)
        self.assertEqual(latest.active(enc.codec, 1), 235)
        latest.fast = True
        latest.capacity = 4000
        latest.last_sample = latest.last_ack = latest.clock()
        self.assertEqual(latest.active(enc.codec, 2), 1800)
        self.assertEqual(Refinement(replay=True).motion_rate, 245)

    def test_paced_recovery_waits_for_three_timely_changes(self):
        d = self.trace()
        d["protected"] = "latest"
        d["desktop"].update(variant="latest", target=245, motion_kbps=235, catchup_ms=165)
        # The first qualifying change is still 300 ms old. The next three
        # are all fresh, with gaps under 100 ms.
        ids = [0, 98, 108, 110, 112, 366]
        times = [200, 1933, 1990, 2020, 2050, 6400]
        d["source"] = {str(i): i * 1000 / 60 + 10 for i in ids}
        d["pixels"] = list(zip(times, ids))
        d["stats"][0].update(
            quality=[[i, 0, 0.95, 700] for i in ids],
            decoded=[[t - 30, i] for t, i in zip(times, ids)],
            trimmed=5,
        )
        row = score(d, latest=True)
        self.assertEqual(row["cut1_draw_wait_ms"], 30)
        self.assertEqual(row["cut1_delay_ms"], 363)
        self.assertEqual(row["cut1_fresh_ms"], 480)
        self.assertEqual(row["trimmed"], 5)
        self.assertEqual(row["gaps_ge_200ms"], 1)
        self.assertEqual(row["gaps_ge_400ms"], 1)
        self.assertIsNone(row["cut2_fresh_ms"])
        d["desktop"]["motion_kbps"] = 161
        with self.assertRaises(ValueError):
            score(d, latest=True)
