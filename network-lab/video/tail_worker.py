"""Process boundary for the native TailRTC host in restart tests."""

import ctypes as ct
import struct
import sys


def main():
    lib = ct.CDLL(sys.argv[1])
    lib.set_max_rate(int(sys.argv[2]))
    lib.answer_tail.argtypes = [ct.c_char_p, ct.c_char_p, ct.c_size_t]
    lib.send_tail.argtypes = [ct.c_char_p, ct.c_size_t, ct.c_uint32, ct.c_int]
    stream = sys.stdin.buffer
    while header := stream.read(9):
        index, key, length = struct.unpack("!IBI", header)
        body = stream.read(length)
        if key == 3:
            sys.stdout.buffer.write(b"1" if lib.take_refresh() else b"0")
            sys.stdout.buffer.flush()
        elif key == 2:
            answer = ct.create_string_buffer(65536)
            port = lib.answer_tail(body, answer, len(answer))
            sys.stdout.buffer.write(struct.pack("!iI", port, len(answer.value)) + answer.value)
            sys.stdout.buffer.flush()
        else:
            lib.send_tail(body, length, index * 1500, key)
    lib.stop_tail()


if __name__ == "__main__":
    main()
