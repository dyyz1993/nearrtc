package nearrtc.probe;

import java.util.ArrayList;
import java.util.List;

// The sequence parameter set, read down to its VUI flag. VideoToolbox writes
// an SPS without a VUI, and without the VUI's bitstream_restriction the
// H.264 spec lets a decoder hold as many frames as its DPB fits (four at
// 1080p Level 4.0) before handing any out; Apple's decoder does not wait,
// Android's do — about 130 ms at 30 fps. This rewrites the SPS to say
// "no reordering, one frame of buffering". It reads the header only; an
// SPS with a shape it does not know (scaling matrices, a VUI already) is
// left alone.
final class Sps {
    private final byte[] rbsp;
    private int bit;

    private Sps(byte[] nal) {
        rbsp = unescape(nal);
    }

    // The NAL with its SPS rewritten, or null when nothing was changed.
    static byte[] lowLatency(byte[] nal) {
        Sps sps = new Sps(nal);
        byte[] payload = sps.rewrite();
        if (payload == null) {
            return null;
        }
        payload = escape(payload);
        byte[] out = new byte[1 + payload.length];
        out[0] = nal[0];
        System.arraycopy(payload, 0, out, 1, payload.length);
        return out;
    }

    private byte[] rewrite() {
        try {
            int profile = u(8);
            u(8); // constraint flags + reserved
            u(8); // level_idc
            ue();
            int[] high = {100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135};
            boolean highProfile = false;
            for (int p : high) {
                highProfile |= p == profile;
            }
            if (highProfile) {
                int chroma = ue();
                if (chroma == 3) {
                    u(1);
                }
                ue();
                ue();
                u(1);
                if (u(1) != 0) {
                    return null; // scaling matrices: not read here
                }
            }
            ue();
            int poc = ue();
            if (poc == 0) {
                ue();
            } else if (poc == 1) {
                u(1);
                se();
                se();
                int cycle = ue();
                for (int i = 0; i < cycle; i++) {
                    se();
                }
            }
            ue();
            u(1);
            ue();
            ue();
            if (u(1) == 0) {
                u(1);
            }
            u(1);
            if (u(1) != 0) {
                ue();
                ue();
                ue();
                ue();
            }
            if (u(1) != 0) {
                return null; // a VUI is already there
            }
        } catch (IndexOutOfBoundsException truncated) {
            return null;
        }
        // Everything before the VUI flag stays; the flag turns on and a
        // bitstream_restriction follows, then the trailing bits.
        BitWriter out = new BitWriter();
        for (int i = 0; i < bit - 1; i++) {
            out.bit(at(i));
        }
        out.bit(true); // vui_parameters_present_flag
        out.bit(false); // aspect_ratio_info_present_flag
        out.bit(false); // overscan_info_present_flag
        out.bit(false); // video_signal_type_present_flag
        out.bit(false); // chroma_loc_info_present_flag
        out.bit(false); // timing_info_present_flag
        out.bit(false); // nal_hrd_parameters_present_flag
        out.bit(false); // vcl_hrd_parameters_present_flag
        out.bit(false); // pic_struct_present_flag
        out.bit(true); // bitstream_restriction_flag
        out.bit(true); // motion_vectors_over_pic_boundaries_flag
        out.ue(0); // max_bytes_per_pic_denom
        out.ue(0); // max_bits_per_mb_denom
        out.ue(0); // log2_max_mv_length_horizontal
        out.ue(0); // log2_max_mv_length_vertical
        out.ue(0); // num_reorder_frames
        out.ue(1); // max_dec_frame_buffering
        out.trailing();
        return out.bytes();
    }

    private boolean at(int position) {
        return (rbsp[position / 8] & (1 << (7 - position % 8))) != 0;
    }

    private int u(int count) {
        int value = 0;
        for (int i = 0; i < count; i++) {
            value = (value << 1) | (at(bit++) ? 1 : 0);
        }
        return value;
    }

    private int ue() {
        int zeros = 0;
        while (!at(bit)) {
            zeros++;
            bit++;
            if (zeros > 31) {
                throw new IndexOutOfBoundsException();
            }
        }
        bit++;
        return zeros == 0 ? 0 : (1 << zeros) - 1 + u(zeros);
    }

    private void se() {
        ue(); // signed: the value is mapped from the code, and is unused here
    }

    // RBSP extraction: the 0x03 after two zero bytes is emulation prevention.
    private static byte[] unescape(byte[] nal) {
        List<Byte> out = new ArrayList<>();
        int zeros = 0;
        for (int i = 1; i < nal.length; i++) {
            int b = nal[i] & 0xff;
            if (zeros >= 2 && b == 3) {
                zeros = 0;
                continue;
            }
            out.add((byte) b);
            zeros = b == 0 ? zeros + 1 : 0;
        }
        byte[] bytes = new byte[out.size()];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = out.get(i);
        }
        return bytes;
    }

    private static byte[] escape(byte[] rbsp) {
        List<Byte> out = new ArrayList<>();
        int zeros = 0;
        for (byte b : rbsp) {
            int v = b & 0xff;
            if (zeros >= 2 && v <= 3) {
                out.add((byte) 3);
                zeros = 0;
            }
            out.add(b);
            zeros = v == 0 ? zeros + 1 : 0;
        }
        byte[] bytes = new byte[out.size()];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = out.get(i);
        }
        return bytes;
    }

    private static final class BitWriter {
        private final List<Byte> bytes = new ArrayList<>();
        private int current;
        private int filled;

        void bit(boolean value) {
            current = (current << 1) | (value ? 1 : 0);
            filled++;
            if (filled == 8) {
                bytes.add((byte) current);
                current = 0;
                filled = 0;
            }
        }

        void ue(int value) {
            int code = value + 1;
            int length = 32 - Integer.numberOfLeadingZeros(code);
            for (int i = 0; i < length - 1; i++) {
                bit(false);
            }
            for (int i = length - 1; i >= 0; i--) {
                bit(((code >> i) & 1) != 0);
            }
        }

        void trailing() {
            bit(true);
            while (filled != 0) {
                bit(false);
            }
        }

        byte[] bytes() {
            byte[] out = new byte[bytes.size()];
            for (int i = 0; i < out.length; i++) {
                out[i] = bytes.get(i);
            }
            return out;
        }
    }
}
