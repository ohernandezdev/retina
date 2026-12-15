#!/usr/bin/env python3
"""Writes the two synthetic inputs of fade-facts.json: fade_src.yuv (yuv420p 256x8, 60 frames) and
fade_src.rgb (rgb24 256x8, 60 frames). Frame k, column x, row y:
  Y = (x + 7k) mod 256; U = (2x + 3k) mod 256; V = (255 - 2x + 5k) mod 256;
  R = (x + 7k) mod 256; G = (3x + y) mod 256; B = (255 - x + 5k) mod 256."""
W, H, N = 256, 8, 60
with open('fade_src.yuv', 'wb') as f:
    for k in range(N):
        f.write(bytes((x + 7 * k) % 256 for x in range(W)) * H)
        f.write(bytes((2 * x + 3 * k) % 256 for x in range(W // 2)) * (H // 2))
        f.write(bytes((255 - 2 * x + 5 * k) % 256 for x in range(W // 2)) * (H // 2))
with open('fade_src.rgb', 'wb') as f:
    for k in range(N):
        for y in range(H):
            for x in range(W):
                f.write(bytes(((x + 7 * k) % 256, (3 * x + y) % 256, (255 - x + 5 * k) % 256)))
