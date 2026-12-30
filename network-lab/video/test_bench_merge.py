import random
import unittest

from multihost.merge_bench import Clock, merge


def probes_for(offset, drift_ppm=0.0, forward=0.15, backward=0.15, jitter=0.3, n=200, seed=1):
    """Simulate sender-initiated probes against a viewer clock ahead by offset ms."""
    rng = random.Random(seed)
    viewer = lambda s: s + offset + drift_ppm * 1e-6 * s
    out = []
    t1 = 50_000.0
    for _ in range(n):
        t2 = viewer(t1 + forward + rng.expovariate(1 / jitter))
        t3 = t2 + 0.05
        t4 = t1 + forward + backward + (t3 - t2) + rng.expovariate(1 / jitter) + (t2 - viewer(t1) - forward)
        out.append([t1, t2, t3, t4])
        t1 += 200.0
    return out


class ClockTests(unittest.TestCase):
    def test_recovers_offset_and_drift_within_the_reported_error(self):
        probes = probes_for(offset=37.5, drift_ppm=20.0, forward=0.30, backward=0.12)
        clock = Clock(probes)
        bias = (0.30 - 0.12) / 2  # a one-sided path shifts every sample by this much
        true_at = 37.5 + 20.0 * 1e-6 * clock.at
        self.assertAlmostEqual(clock.offset, true_at + bias, delta=0.3)
        self.assertAlmostEqual(clock.slope * 1e6, 20.0, delta=2.0)
        self.assertGreaterEqual(clock.summary()["error_ms"], abs(clock.offset - true_at))
        self.assertLess(clock.summary()["error_ms"], 1.0)

    def test_relay_path_error_is_half_the_rtt(self):
        # A DERP-like path: ~84 ms RTT, several ms of jitter, 10 ms one-sided.
        clock = Clock(probes_for(offset=-1250.0, forward=47.0, backward=37.0, jitter=3.0))
        summary = clock.summary()
        self.assertGreaterEqual(summary["min_rtt_ms"], 83.0)
        self.assertLess(summary["min_rtt_ms"], 88.0)
        self.assertAlmostEqual(clock.offset, -1250.0 + 5.0, delta=1.5)
        self.assertGreaterEqual(summary["error_ms"], abs(clock.offset + 1250.0))
        self.assertGreaterEqual(summary["error_ms"], 40.0)
        self.assertGreaterEqual(summary["selected"], 5)

    def test_needs_three_probes(self):
        with self.assertRaises(ValueError):
            Clock(probes_for(offset=0.0, n=2))


class MergeTests(unittest.TestCase):
    def fixture(self):
        start = 10_000_000.0  # sender monotonic ms at "start"
        ahead = 100.0  # viewer clock leads the sender by exactly this
        probes = [[s, s + ahead + 0.1, s + ahead + 0.15, s + 0.25] for s in range(9_999_000, 10_020_000, 200)]
        sender = {
            "kind": "near",
            "name": "clean-500-r1-latest",
            "start": start,
            "config": {"network": "clean", "rate": 500, "seed": 91, "seconds": 20, "protect": "latest"},
            "source": {"0": (start + 2) / 1000, "2": (start + 1000.0) / 1000},
            "events": [[(start - 500) / 1000, "tx media_started"]],
            "sha256": "abc",
            "desktop": {"variant": "latest", "rx": [], "captures": {}},
            "probes": probes,
            "iface": {
                "name": "eth0",
                "start": start,
                "stop": start + 20_000,
                "tx": [1000, 21_000],
                "rx": [500, 3500],
                "pre": [10, 5],
            },
        }
        viewer = {
            "start": start + ahead,
            "epoch": {"wall": 1_700_000_000_000.0, "mono": start + ahead},
            "received": [[(start + ahead + 1500.0) / 1000, 2]],
            "events": [[(start + ahead + 1400.0) / 1000, "rx media_started"]],
            "stats": [{"decoded": [[1_700_000_000_000.0 + 1700.0, 2]], "quality": [[2, 0.9, 0.95, 600]]}],
            "pixels": [[1_700_000_000_000.0 + 1800.0, 2]],
            "states": [[1_700_000_000_000.0 + 100.0, "connected"]],
            "errors": [],
            "offers": [],
            "repaired": 1,
            "complete": 1,
            "rx_ids": [2],
            "captures": {"72": 72},
            "relay": "10.0.0.9:40000",
        }
        return sender, viewer

    def test_maps_every_stamp_onto_the_sender_clock(self):
        result = merge(*self.fixture())
        self.assertEqual(result["source"], {"0": 2.0, "2": 1000.0})
        self.assertEqual(result["received"], [[1500.0, 2]])
        self.assertEqual(result["pixels"], [[1800.0, 2]])
        self.assertEqual(result["stats"][0]["decoded"], [[1700.0, 2]])
        self.assertEqual(result["states"], [[100.0, "connected"]])
        self.assertEqual([round(t, 3) for t, _ in result["events"]], [-0.5, 1.4])
        self.assertEqual(result["clock"]["error_ms"], 0.1)
        self.assertTrue(result["two_host"])

    def test_wire_comes_from_interface_counters_minus_idle_rate(self):
        result = merge(*self.fixture())
        self.assertEqual(result["wire"], [(20_000 - 200) * 8, (3000 - 100) * 8])
        self.assertEqual(result["wire_source"], "if:eth0")
        sender, viewer = self.fixture()
        del sender["iface"]
        self.assertEqual(merge(sender, viewer)["wire"], [0, 0])

    def test_viewer_records_fill_the_desktop_section(self):
        result = merge(*self.fixture())
        self.assertEqual(result["desktop"]["rx"], [2])
        self.assertEqual(result["desktop"]["captures"], {"72": 72})
        self.assertIsNone(result["lost"])
        self.assertIsNone(result["transport"])
        self.assertIsNone(result["shaper"])

    def test_shaped_halves_report_both_directions_and_the_drops(self):
        sender, viewer = self.fixture()
        counts = lambda lost, overflow: {"in": 100, "out": 90, "lost": lost, "overflow": overflow, "bits": 1}
        sender["shaper"] = {
            "shape": "delay=155,loss=1,queue=400,rate=500",
            "host_to_viewer": counts(7, 3),
            "viewer_to_host": counts(1, 0),
        }
        viewer["shaper"] = {"shape": "delay=155,loss=1,queue=400,rate=500", "viewer_to_host": None}
        result = merge(sender, viewer)
        self.assertEqual(result["shaper"]["host_to_viewer"]["lost"], 7)
        self.assertEqual(result["shaper"]["viewer_to_host"]["overflow"], 0)
        self.assertEqual(result["lost"], 11)
        self.assertEqual(result["overflow"], 3)
        sender["shaper"] = {"shape": None, "host_to_viewer": None}
        viewer["shaper"] = {"shape": None, "viewer_to_host": None}
        self.assertIsNone(merge(sender, viewer)["shaper"])


if __name__ == "__main__":
    unittest.main()
