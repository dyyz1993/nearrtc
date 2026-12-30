import unittest

import av
import numpy as np

from focus import (
    HD,
    QHD,
    UHD,
    DesktopEncoder,
    Mosaic,
    block_for,
    planes,
    scale,
    size_for,
)
from focus_source import LINES
from score_focus import TextScore, cer


def picture(w=128, h=72):
    return np.full((h * 3 // 2, w), 128, np.uint8)


class DesktopTest(unittest.TestCase):
    def test_uhd_floor_is_independent_of_feedback(self):
        self.assertEqual(
            [size_for(k) for k in (100, 190, 750, 4800, 9600, 14400)], [HD, HD, HD, HD, QHD, UHD]
        )
        self.assertEqual([block_for(k) for k in (375, 750, 1500, 3000, 9600)], [64, 32, 16, 8, 0])
        with self.assertRaises(ValueError):
            scale(b"", (1280, 720))
        with self.assertRaises(ValueError):
            scale(b"", HD)

    def test_motion_never_rewrites_neighboring_static_cells(self):
        for block in (8, 16, 32, 64, 96):
            detector = Mosaic((128, 72))
            raw = picture()
            raw[:72, :64] = np.arange(64, dtype=np.uint8)
            detector.apply(raw.copy(), block)
            raw[:72, 64:] = np.arange(64, dtype=np.uint8)
            filtered = raw.copy()
            detector.apply(filtered, block)
            np.testing.assert_array_equal(filtered[:72, :64], raw[:72, :64])
            self.assertFalse(np.array_equal(filtered[:72, 64:], raw[:72, 64:]))
            self.assertEqual(detector.fraction, 0.5)
            for _ in range(4):
                settled = raw.copy()
                detector.apply(settled, block)
            np.testing.assert_array_equal(settled, raw)
            self.assertEqual(detector.fraction, 0)

    def test_color_only_motion_and_disabled_filter(self):
        detector = Mosaic((128, 72))
        raw = picture()
        detector.apply(raw.copy(), 16)
        _, u, v = planes(raw, (128, 72))
        u[:, 32:] = np.arange(32, dtype=np.uint8)
        before = raw.copy()
        detector.apply(raw, 16)
        self.assertEqual(detector.fraction, 0.5)
        self.assertTrue(np.all(v == 128))
        self.assertFalse(np.array_equal(raw, before))
        sample = before.copy()
        detector.apply(sample, 0)
        np.testing.assert_array_equal(sample, before)

    def test_standard_h264_decode_and_refresh(self):
        data = picture(*UHD)
        enc = DesktopEncoder(750)
        decoder = av.CodecContext.create("h264", "r")
        for i in range(3):
            data[:360, :480] = i * 90
            key, payload = enc.encode(data, i, refresh=i == 2)
            if i in (0, 2):
                self.assertTrue(key)
            (frame,) = decoder.decode(av.Packet(payload))
            self.assertEqual((frame.width, frame.height), HD)

    def test_idle_refinement(self):
        enc = DesktopEncoder(550, long_gop=True, settle=True)
        self.assertIsNone(enc.encode(None, 0))
        raw = picture(*UHD)
        self.assertTrue(enc.encode(raw, 1)[0])
        raw[:360, :480] = 16
        enc.encode(raw, 2)
        self.assertGreater(enc.filter.fraction, 0)
        np.testing.assert_array_equal(enc.latest, scale(raw, HD))
        self.assertFalse(enc.encode(raw, 3)[0])
        self.assertEqual(enc.filter.fraction, 0)
        self.assertFalse(enc.encode(None, 152)[0])
        self.assertIsNone(enc.encode(None, 153))
        self.assertFalse(enc.encode(None, 155)[0])
        raw[:360, :480] = 200
        self.assertTrue(enc.encode(raw, 156)[0])
        self.assertGreater(enc.filter.fraction, 0)
        self.assertTrue(enc.encode(None, 165, refresh=True)[0])

    def test_lean_profile_is_decodable_without_barcode(self):
        enc = DesktopEncoder(300, long_gop=True, settle=True, lean=True)
        self.assertEqual(enc.block, 64)
        dec = av.CodecContext.create("h264", "r")
        raw = picture(*UHD)
        for tick in range(12):
            raw[:120, :200] = tick * 20
            key, data = enc.encode(raw if tick < 3 else None, tick, refresh=tick == 10)
            if key:
                self.assertIn(b"\x00\x00\x01\x67\x4d", data)
            (frame,) = dec.decode(av.Packet(data))
            self.assertEqual((frame.width, frame.height), HD)
        self.assertEqual(enc.last_idr, 10)
        self.assertEqual(enc.filter.fraction, 0)

    def test_bounded_idle_and_loss(self):
        enc = DesktopEncoder(265, long_gop=True, settle=True, lean=True, eco=True)
        raw = picture(*UHD)
        self.assertTrue(enc.encode(raw, 0)[0])
        self.assertFalse(enc.hold_after)
        self.assertFalse(enc.encode(None, 1)[0])
        self.assertTrue(enc.hold_after)
        self.assertIsNone(enc.encode(raw, 15))
        for i in range(16, 25):
            self.assertIsNotNone(enc.encode(None, i))
            self.assertEqual(enc.hold_after, i == 24)
        self.assertIsNone(enc.encode(None, 323))
        self.assertTrue(enc.encode(None, 324)[0])
        raw[:300, :200] = 60
        self.assertIsNotNone(enc.encode(raw, 325))
        self.assertGreater(enc.filter.fraction, 0)
        self.assertIsNotNone(enc.encode(None, 326))
        self.assertTrue(enc.hold_after)
        self.assertTrue(enc.encode(None, 335, refresh=True)[0])
        for i in range(336, 351):
            self.assertIsNotNone(enc.encode(None, i))
        self.assertTrue(enc.hold_after)
        self.assertIsNone(enc.encode(None, 351))

    def test_new_capture_preempts_idle_without_periodic_key(self):
        enc = DesktopEncoder(265, long_gop=True, settle=True, lean=True, eco=True)
        raw = picture(*UHD)
        enc.encode(raw, 0)
        enc.encode(None, 125)
        raw[:300, :200] = 60
        self.assertFalse(enc.encode(raw, 126)[0])
        self.assertFalse(enc.hold_after)
        self.assertGreater(enc.filter.fraction, 0)

    def test_text_scores(self):
        sample = picture(*HD)[:1080]
        sample[:, ::2] = 0
        scorer = TextScore(sample)
        self.assertAlmostEqual(scorer.compare(sample), 1)
        self.assertLess(scorer.compare(np.full_like(sample, 128)), 0.1)
        self.assertEqual(cer(" ".join(" ".join(LINES).split())), 0)
        self.assertEqual(cer(""), 100)


if __name__ == "__main__":
    unittest.main()
