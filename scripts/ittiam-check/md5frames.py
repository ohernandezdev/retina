#!/usr/bin/env python3
"""md5frames.py W H BYTES_PER_SAMPLE < raw: one md5 per frame (yuv420p planes packed), as framemd5."""
import sys, hashlib
w, h, px = map(int, sys.argv[1:4])
size = (w * h + 2 * ((w + 1) // 2) * ((h + 1) // 2)) * px
r = sys.stdin.buffer
while True:
    b = r.read(size)
    if len(b) < size: break
    print(hashlib.md5(b).hexdigest())
