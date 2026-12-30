"""Load the pinned TailRemote Linux H.264 fallback without modifying its sources."""

import ctypes as ct
import subprocess
from pathlib import Path

import cv2
import numpy as np

from focus import HD, Mosaic, barcode, block_for, planes, scale
from mobility import REV


def build_encoder(repo, folder):
    if subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=repo, text=True
    ).strip() != REV or subprocess.check_output(
        ["git", "status", "--porcelain", "--", "linux"], cwd=repo
    ):
        raise ValueError(f"expected clean TailRemote Linux sources at {REV}")
    linux = repo / "linux"
    enc = linux / "src" / "encoder"
    library = folder / "encoder.so"
    subprocess.run(
        [
            "cc",
            "-std=gnu11",
            "-O2",
            "-shared",
            "-fPIC",
            "-I",
            linux / "include",
            "-I",
            linux / "src",
            Path(__file__).with_suffix(".c"),
            enc / "tr_sw_csc.c",
            enc / "tr_encoder_sw.c",
            "-ldl",
            "-o",
            library,
        ],
        check=True,
    )
    return library


class TailEncoder:
    def __init__(self, path, kbps, filtered):
        cv2.setNumThreads(1)
        self.lib = ct.CDLL(str(path))
        self.lib.start_encoder.argtypes = [ct.c_uint]
        self.lib.start_encoder.restype = ct.c_char_p
        self.lib.encode_nv12.argtypes = [ct.c_void_p, ct.c_int, ct.c_int, ct.c_void_p, ct.c_size_t]
        self.lib.close_encoder.restype = None
        if self.lib.start_encoder(kbps * 1000) != b"sw_x264":
            self.lib.close_encoder()
            raise RuntimeError("expected TailRemote sw_x264")
        self.filter = Mosaic(HD)
        self.block = block_for(kbps) if filtered else 0
        self.buf = ct.create_string_buffer(2**21)
        self.nv12 = np.empty((1620, 1920), np.uint8)

    def encode(self, raw, tick, refresh):
        pic = scale(raw, HD)
        if self.block:
            self.filter.apply(pic, self.block)
        barcode(pic, tick * 2)
        y, u, v = planes(pic, HD)
        self.nv12[:1080] = y
        self.nv12[1080:, ::2] = u
        self.nv12[1080:, 1::2] = v
        n = self.lib.encode_nv12(self.nv12.ctypes.data, tick, int(refresh), self.buf, len(self.buf))
        if not n:
            raise RuntimeError("no output from TailRemote software encoder")
        return n > 0, self.buf[: abs(n)]

    def close(self):
        self.lib.close_encoder()
