"""The sequence parameter set's bitstream restriction.

VideoToolbox writes an SPS without a VUI, and without the VUI's bitstream
restriction the H.264 spec lets a decoder hold as many frames as its DPB
fits — four at 1080p Level 4.0 — before handing any out. Apple's decoder does
not wait; Android's do: 130 ms at 30 fps on a Redmi Note 7
(docs/VIDEO_MOBILE_PROBE_ZH.md). `restrict` walks an AVCC access unit and
gives every SPS the restriction: no reordering, one frame buffered. An SPS
with a shape this does not read (scaling matrices, a VUI already there) is
left alone.

The rewrite happens here, before the record is encrypted: the worker only
ever sees ciphertext. Stdlib only, like the rest of the bench's tested parts.
"""

HIGH_PROFILES = {100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135}


class Bits:
    """A big-endian bit reader; StopIteration marks a truncated SPS."""

    def __init__(self, data, at=0):
        self.data = data
        self.at = at

    def bit(self):
        byte = self.data[self.at // 8]
        bit = bool(byte & (1 << (7 - self.at % 8)))
        self.at += 1
        return bit

    def u(self, count):
        value = 0
        for _ in range(count):
            value = (value << 1) | self.bit()
        return value

    def ue(self):
        zeros = 0
        while not self.bit():
            zeros += 1
            if zeros > 31:
                raise ValueError("exp-golomb code too long")
        return 0 if zeros == 0 else (1 << zeros) - 1 + self.u(zeros)


class Writer:
    def __init__(self):
        self.bytes = bytearray()
        self.current = 0
        self.filled = 0

    def bit(self, value):
        self.current = (self.current << 1) | bool(value)
        self.filled += 1
        if self.filled == 8:
            self.bytes.append(self.current)
            self.current = 0
            self.filled = 0

    def ue(self, value):
        code = value + 1
        length = code.bit_length()
        for _ in range(length - 1):
            self.bit(0)
        for i in range(length - 1, -1, -1):
            self.bit(code >> i & 1)

    def trailing(self):
        self.bit(1)
        while self.filled:
            self.bit(0)


def unescape(nal):
    """RBSP extraction: the 0x03 after two zero bytes is emulation prevention."""
    out = bytearray()
    zeros = 0
    for b in nal:
        if zeros >= 2 and b == 3:
            zeros = 0
            continue
        out.append(b)
        zeros = zeros + 1 if b == 0 else 0
    return bytes(out)


def escape(rbsp):
    out = bytearray()
    zeros = 0
    for b in rbsp:
        if zeros >= 2 and b <= 3:
            out.append(3)
            zeros = 0
        out.append(b)
        zeros = zeros + 1 if b == 0 else 0
    return bytes(out)


def rewrite(nal):
    """The NAL with its SPS restricted, None when nothing was changed."""
    rbsp = unescape(nal[1:])
    try:
        bits = Bits(rbsp)
        profile = bits.u(8)
        bits.u(8)  # constraint flags + reserved
        bits.u(8)  # level_idc
        bits.ue()  # seq_parameter_set_id
        if profile in HIGH_PROFILES:
            if bits.ue() == 3:
                bits.u(1)
            bits.ue()
            bits.ue()
            bits.u(1)
            if bits.u(1) != 0:
                return None  # scaling matrices: not read here
        bits.ue()  # log2_max_frame_num_minus4
        poc_type = bits.ue()
        if poc_type == 0:
            bits.ue()
        elif poc_type == 1:
            bits.u(1)
            bits.ue()  # se: offset_for_non_ref_pic
            bits.ue()  # se: offset_for_top_to_bottom_field
            for _ in range(bits.ue()):
                bits.ue()  # se: offset_for_ref_frame
        bits.ue()  # max_num_ref_frames
        bits.u(1)  # gaps_in_frame_num_value_allowed_flag
        bits.ue()  # pic_width_in_mbs_minus1
        bits.ue()  # pic_height_in_map_units_minus1
        if bits.u(1) == 0:
            bits.u(1)  # mb_adaptive_frame_field_flag
        bits.u(1)  # direct_8x8_inference_flag
        if bits.u(1) != 0:
            for _ in range(4):
                bits.ue()  # frame_crop_*_offset
        if bits.u(1) != 0:
            return None  # a VUI is already there
    except (IndexError, ValueError):
        return None
    # Everything before the VUI flag stays; the flag turns on and a
    # bitstream restriction follows, then the trailing bits.
    kept = bits.at - 1
    writer = Writer()
    for i in range(kept):
        writer.bit(rbsp[i // 8] & (1 << (7 - i % 8)))
    writer.bit(1)  # vui_parameters_present_flag
    for _ in range(8):  # aspect, overscan, video signal, chroma loc, timing, both HRDs, pic struct
        writer.bit(0)
    writer.bit(1)  # bitstream_restriction_flag
    writer.bit(1)  # motion_vectors_over_pic_boundaries_flag
    writer.ue(0)  # max_bytes_per_pic_denom
    writer.ue(0)  # max_bits_per_mb_denom
    writer.ue(0)  # log2_max_mv_length_horizontal
    writer.ue(0)  # log2_max_mv_length_vertical
    writer.ue(0)  # num_reorder_frames
    writer.ue(1)  # max_dec_frame_buffering
    writer.trailing()
    return bytes([nal[0]]) + escape(writer.bytes)


def restrict(payload):
    """Every SPS in the AVCC access unit restricted; the same bytes when
    there is nothing to change, so callers can compare identity."""
    out = bytearray()
    at = 0
    changed = False
    while at + 4 <= len(payload):
        size = int.from_bytes(payload[at : at + 4], "big")
        if size == 0 or at + 4 + size > len(payload):
            break
        nal = payload[at + 4 : at + 4 + size]
        fixed = rewrite(nal) if nal[0] & 0x1F == 7 else None
        if fixed is None:
            out += payload[at : at + 4 + size]
        else:
            out += len(fixed).to_bytes(4, "big") + fixed
            changed = True
        at += 4 + size
    out += payload[at:]
    return bytes(out) if changed else payload
