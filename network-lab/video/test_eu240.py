"""EU240 experiment checks. Requires the optional zfec dependency."""

import unittest

from eu240 import HALF, Link, Profile, playout, recover


class Eu240Tests(unittest.TestCase):
    def test_pooled_repairs_cover_four_losses_without_more_traffic(self):
        raw = bytes(range(256)) * 88
        traces = []
        ready = []
        for pooled in (False, True):
            packets = []

            def transmit(size, packets=packets):
                packets.append(size)
                return None if len(packets) <= 4 else len(packets)

            ready.append(recover(raw, 3, transmit, pooled))
            traces.append(packets)
        self.assertEqual(traces[0], traces[1])
        self.assertIsNone(ready[0])
        self.assertIsNotNone(ready[1])

    def test_erasure_recovery_waits_for_actual_parity(self):
        raw = bytes(range(256)) * 12
        # Three source and two repair packets. Rebuild when the third arrives.
        times = iter([None, 15, None, 30, 45])
        self.assertEqual(recover(raw, 2, lambda _: next(times)), 45)
        times = iter([None, 15, None, None, 45])
        self.assertIsNone(recover(raw, 2, lambda _: next(times)))

    def test_parity_consumes_capacity_even_when_not_needed(self):
        link = Link(Profile(0, 0, 3), 1, 4_000_000)
        ready, failures = link.stream([(True, b"x" * 1160)])
        self.assertEqual((link.seq, link.wire, failures), (4, 4800, 0))
        self.assertLess(ready[0], link.last)

    def test_lost_reference_blocks_until_keyframe(self):
        link = Link(Profile(0, 0, 0), 1, 4_000_000)
        times = iter([10, None, 30, 40])
        link.transmit = lambda _: next(times)
        ready, failures = link.stream([(i in (0, 3), b"x") for i in range(4)])
        self.assertEqual(failures, 1)
        self.assertEqual(ready, [10, None, None, 40])
        self.assertEqual(playout(ready)[0], [0, 0, 0, 3])

    def test_feedback_cannot_see_trailing_loss(self):
        class Reference:
            def feedback(self, *_):
                return 4_000_000

        link = Link(Profile(0, 0, 0), 1, 4_000_000, ref=Reference())
        link.feedback = HALF + 1000
        link.pending.extend(
            [(0, 0, 250, False, 100), (1, 0, 500, True, 100), (2, 0, 1250, False, 100)]
        )
        link.update()
        self.assertEqual(len(link.gaps), 1)
        self.assertEqual(len(link.pending), 1)
        link.feedback += 500
        link.update()
        self.assertFalse(link.gaps)

    def test_held_and_blank_frames_are_preserved(self):
        selected, age = playout([None, 185_000, None, None])
        self.assertEqual(selected, [-1, 1, 1, 1])
        self.assertAlmostEqual(age, 201.68)


if __name__ == "__main__":
    unittest.main()
