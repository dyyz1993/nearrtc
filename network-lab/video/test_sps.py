import unittest

from sps import Bits, Writer, escape, restrict, rewrite, unescape


def hex(text):
    return bytes.fromhex(text)


def text(bytes_):
    return bytes_.hex()


def vui_flag(rbsp):
    """Where the VUI flag sits: the same walk as rewrite, down to the flag."""
    bits = Bits(rbsp, 24)
    bits.ue()
    if rbsp[0] in {100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135}:
        if bits.ue() == 3:
            bits.u(1)
        bits.ue()
        bits.ue()
        bits.u(1)
        bits.u(1)
    bits.ue()
    poc_type = bits.ue()
    if poc_type == 0:
        bits.ue()
    elif poc_type == 1:
        bits.u(1)
        bits.ue()
        bits.ue()
        for _ in range(bits.ue()):
            bits.ue()
    bits.ue()
    bits.u(1)
    bits.ue()
    bits.ue()
    if bits.u(1) == 0:
        bits.u(1)
    bits.u(1)
    if bits.u(1):
        for _ in range(4):
            bits.ue()
    return bits.at


def restricted(rbsp):
    """(num_reorder_frames, max_dec_frame_buffering) of the VUI we write."""
    bits = Bits(rbsp, vui_flag(rbsp))
    assert bits.bit(), "vui_parameters_present_flag"
    for _ in range(10):
        bits.bit()
    for _ in range(4):
        bits.ue()
    return bits.ue(), bits.ue()


class SpsTests(unittest.TestCase):
    def test_apple_sps_gets_the_restriction(self):
        # The SPS VideoToolbox sent to the Redmi, then the bytes the device
        # decoded with 100 ms less buffering.
        nal = rewrite(hex("27640028ac5680780227e540"))
        self.assertEqual(text(nal), "27640028ac5680780227e5807f50")
        self.assertEqual(restricted(unescape(nal[1:])), (0, 1))

    def test_sps_with_a_vui_is_left_alone(self):
        self.assertIsNone(rewrite(hex("27640028ac5680780227e5c0")))

    def test_truncated_sps_is_left_alone(self):
        self.assertIsNone(rewrite(hex("2764")))

    def test_baseline_profile_has_no_chroma_fields(self):
        # profile 66, level 30: sps_id 0, log2_max_frame_num 1, poc type 0,
        # one ref frame, 120×68 macroblocks, no cropping, no VUI.
        writer = Writer()
        writer.ue(0)
        writer.ue(1)
        writer.ue(0)
        writer.ue(0)
        writer.ue(1)
        writer.bit(0)
        writer.ue(119)
        writer.ue(67)
        writer.bit(1)
        writer.bit(1)
        writer.bit(0)
        writer.bit(0)  # vui_parameters_present_flag
        writer.trailing()
        nal = rewrite(hex("2742c01e") + writer.bytes)
        self.assertEqual(nal[:4], hex("2742c01e"))
        self.assertEqual(restricted(unescape(nal[1:])), (0, 1))

    def test_access_unit_lengths_follow_the_new_sps(self):
        sps = hex("27640028ac5680780227e540")
        pps = hex("28ee3cb0")
        idr = hex("65888400")
        unit = b"".join(len(nal).to_bytes(4, "big") + nal for nal in (sps, pps, idr))
        fixed = restrict(unit)
        self.assertEqual(len(fixed), len(unit) + 2)
        at = 0
        types = []
        nals = []
        while at + 4 <= len(fixed):
            size = int.from_bytes(fixed[at : at + 4], "big")
            types.append(fixed[at + 4] & 0x1F)
            nals.append(text(fixed[at + 4 : at + 4 + size]))
            at += 4 + size
        self.assertEqual(types, [7, 8, 5])
        self.assertEqual(nals, ["27640028ac5680780227e5807f50", "28ee3cb0", "65888400"])
        # A restricted access unit is stable, and the same bytes come back.
        self.assertIs(restrict(fixed), fixed)

    def test_delta_frames_are_returned_as_is(self):
        unit = len(hex("419a3c")).to_bytes(4, "big") + hex("419a3c")
        self.assertIs(restrict(unit), unit)

    def test_emulation_prevention_round_trips(self):
        self.assertEqual(escape(hex("00000001")), hex("0000030001"))
        self.assertEqual(unescape(hex("0000030001")), hex("00000001"))
        self.assertEqual(escape(hex("000003")), hex("00000303"))
        self.assertEqual(unescape(hex("00000303")), hex("000003"))


if __name__ == "__main__":
    unittest.main()
