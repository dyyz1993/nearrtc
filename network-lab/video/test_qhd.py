import json
import tempfile
import unittest
from pathlib import Path

from score_qhd import compare, measure


def fixture():
    return {
        "case": "dual",
        "kind": "near",
        "mbps": 18,
        "fps": 60,
        "seconds": 7,
        "sha256": "same",
        "source": {str(i): i * 1000 / 60 for i in range(420)},
        "pixels": [
            [130, 0],
            [150, 1],
            [170, 2],
            [5050, 242],
            [5200, 300],
            [5220, 301],
            [5240, 302],
        ],
        "moves": [[["127.0.0.1", 1], ["127.0.0.1", 2]], [["127.0.0.2", 3], ["127.0.0.3", 4]]],
        "errors": [],
        "wire": [1000, 200],
        "events": [
            [4.1, "offline"],
            [4.9, "online"],
            [4.95, "tx media_started"],
            [4.96, "rx media_started"],
        ],
    }


class ScoreTest(unittest.TestCase):
    def test_recovery_excludes_in_flight_data_and_requires_three_frames(self):
        d = fixture()
        self.assertEqual(measure(d)["fresh_ms"], 300)
        d["pixels"].pop()
        self.assertEqual(measure(d)["fresh_ms"], "DNF")

    def test_incomplete_handoff_and_bad_frame_id(self):
        d = fixture()
        d["moves"][1][0][0] = "127.0.0.1"
        with self.assertRaisesRegex(ValueError, "unchanged"):
            measure(d)
        d = fixture()
        d["pixels"][-1][1] = 301
        with self.assertRaisesRegex(ValueError, "reordered"):
            measure(d)

    def test_rejects_missing_peer_and_unmatched_encodes(self):
        with tempfile.TemporaryDirectory() as folder:
            a = Path(folder) / "case_near.json"
            b = Path(folder) / "case_tail.json"
            d = fixture()
            a.write_text(json.dumps(d))
            with self.assertRaisesRegex(ValueError, "missing peer"):
                list(compare([a]))
            d.update(kind="tail", sha256="different")
            b.write_text(json.dumps(d))
            with self.assertRaisesRegex(ValueError, "sha256"):
                list(compare([a, b]))
            d["sha256"] = "same"
            b.write_text(json.dumps(d))
            self.assertEqual(len(list(compare([a, b]))), 2)
            a.with_suffix(".log").write_text("Fatal error")
            with self.assertRaisesRegex(ValueError, "proxy"):
                list(compare([a, b]))
