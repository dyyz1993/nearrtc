import unittest

from mobility import Heartbeat
from score_mobility import groups, measure, recovery


class MobilityTests(unittest.TestCase):
    def test_rebinding_cannot_wait_for_original_port(self):
        data = {
            "case": "rebind",
            "transport_feedback": True,
            "blackouts": [[4.1, 4.9]],
            "exceptions": [],
            "errors": [],
            "offers": [],
            "packets": [[100, 10], [100, 10]],
            "rebound_packets": [30, 35],
            "rx": "peer_validated\npeer_validated\n",
            "source": [[5000], [5033], [5066], [14000], [14033], [14066]],
            "near": [[14100, 3], [14133, 4], [14166, 5]],
            "tail": [[5100, 0], [5133, 1], [5166, 2]],
        }
        row = next(measure(data))
        self.assertIsNone(row["near_ms"])
        self.assertEqual(row["tail_ms"], 200)
        data["rx"] = "peer_validated"
        with self.assertRaisesRegex(ValueError, "peer validation"):
            next(measure(data))

    def test_new_picture_excludes_stale_frames_and_isolated_refresh(self):
        source = [[10], [20], [105], [650], [660], [680]]
        pixels = [(120, 0), (140, 1), (150, 2), (700, 3), (730, 4), (760, 5)]
        self.assertEqual(recovery(pixels, source, 100, 1000), 600)
        self.assertIsNone(recovery(pixels, source, 100, 750))

    def test_flicker_is_one_event_measured_from_last_return(self):
        events = groups([(1, 1.5), (1.75, 2), (2.2, 2.75), (4, 6)])
        self.assertEqual(events, [[1, 2.75, 3], [4, 6, 1]])

    def test_authenticated_gap_only_triggers_once(self):
        h = Heartbeat()
        h.datagram_received(h.packet(3), None)
        h.datagram_received(Heartbeat().packet(100), None)
        h.datagram_received(h.packet(6), None)
        h.datagram_received(h.packet(1), None)
        self.assertFalse(h.take())
        h.datagram_received(h.packet(10), None)
        self.assertTrue(h.take())
        self.assertFalse(h.take())
        h.datagram_received(h.packet(10), None)
        self.assertFalse(h.take())


if __name__ == "__main__":
    unittest.main()
