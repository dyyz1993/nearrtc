#!/usr/bin/env bash
# Pass-through that timestamps every chunk flowing from the viewer to the decoder.
#
# stdin -> stdout unchanged; one line per chunk appended to argv[1]:
#     <monotonic seconds> <unix seconds> <bytes>   (or EOF when the viewer exits)
#
# Used by round1.sh between resumption.py and ffmpeg so that inter-frame gaps and
# restart stalls are measured from arrival times instead of polling samples.
# A process group killed with TERM/KILL writes no EOF line; split sessions by the
# known restart instant instead.

import sys
import time

log = open(sys.argv[1], "a", buffering=1)
out = sys.stdout.buffer
while True:
    chunk = sys.stdin.buffer.read1(65536)
    if not chunk:
        break
    out.write(chunk)
    out.flush()
    log.write(f"{time.monotonic():.6f}\t{time.time():.3f}\t{len(chunk)}\n")
log.write(f"{time.monotonic():.6f}\t{time.time():.3f}\tEOF\n")
