#!/usr/bin/env python3
"""Black-box measurement of the vertical rounding offsets FFmpeg's scale applies to 9-12-bit
sources (12-bit here). Source W=4096x64 yuv420p12le; every 8-column group has k columns at v+1
and 8-k at v, so an exact 8x area downscale gives the intermediate t = 8v + k (if the 8 taps
are equal). Frame j uses t = 128*m - j (j = 0..127). Height is unchanged (one vertical tap):
out = (t + D) >> 7, so out == m exactly when D >= j; D = (#frames with out == m) - 1."""
import subprocess, sys, struct, os
W, H, M = 4096, 64, int(sys.argv[1]) if len(sys.argv) > 1 else 8
OW = W // 8
def plane(w, h, t):
    v, k = divmod(t, 8)
    row = b''.join(struct.pack('<H', v + 1) * k + struct.pack('<H', v) * (8 - k) for _ in range(w // 8))
    return row * h
src = 'src.yuv'
with open(src, 'wb') as f:
    for j in range(128):
        t = 128 * M - j
        f.write(plane(W, H, t)); f.write(plane(W // 2, H // 2, t)); f.write(plane(W // 2, H // 2, t))
out = subprocess.run(['ffmpeg', '-v', 'error', '-threads', '1', '-f', 'rawvideo', '-pix_fmt', 'yuv420p12le', '-s', f'{W}x{H}', '-i', src,
                      '-vf', f'scale={OW}:{H}:flags=area,format=yuv420p', '-f', 'rawvideo', '-'], capture_output=True, check=True).stdout
os.remove(src)
fs = OW * H * 3 // 2
assert len(out) == 128 * fs, len(out)
res = {}
for name, off, w, h in (('Y', 0, OW, H), ('U', OW * H, OW // 2, H // 2), ('V', OW * H * 5 // 4, OW // 2, H // 2)):
    cnt = [[0] * w for _ in range(h)]
    bad = 0
    for j in range(128):
        fr = out[j * fs + off: j * fs + off + w * h]
        for y in range(h):
            for x in range(w):
                o = fr[y * w + x]
                if o == M: cnt[y][x] += 1
                elif o != M - 1: bad += 1
    D = [[c - 1 for c in r] for r in cnt]
    # check the 8x8 periodicity
    tile = [[D[y][x] for x in range(8)] for y in range(8)]
    periodic = all(D[y][x] == tile[y % 8][x % 8] for y in range(h) for x in range(w))
    res[name] = (tile, periodic, bad)
    print(name, 'periodic', periodic, 'unexpected outputs', bad)
    for r in tile: print('  ', r)
