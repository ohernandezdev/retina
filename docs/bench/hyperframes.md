# Retina in HyperFrames: speed, VP9 alpha and cropdetect

2026-12-13. Builds: `b0a7fc6` and `0d09263` (SHA-256 `91bc0124…`).

## Summary

- **4K frame extraction (HyperFrames' footage path).**
  - Before: 2.2–2.4× slower than FFmpeg 8.
  - Now: within 0–10 % of FFmpeg when run on its own, with less CPU (18.4 CPU-s against 19.9), and the frames are byte-identical to before.
  - Inside a real render, the extract stage is now faster than FFmpeg's: 2.9 s against 4.8 s, so the 4K-footage MP4 render takes 0.68× FFmpeg's time. In the earlier build it was 1.26×.
  - The main cause was structural, not the kernels; see below.
- **VP9/VP8 alpha decoding (`-c:v libvpx-vp9`).**
  - Was refused with exit 69; it now works as in FFmpeg. The alpha plane is identical to FFmpeg's, byte for byte.
  - HyperFrames' alpha probes now see `yuva420p`.
  - A composition with a transparent WebM overlay renders at parity (1.02×), and its frame looks the same as FFmpeg's.
- **`cropdetect`** (mode black): FFmpeg 8's log lines, identical; `lavfi.cropdetect.*` metadata is set.
- **Re-timing** (6 compositions, median of 3, load recorded): Retina is at parity or faster on 5 of 6. The exception is the transparent WebM, 1.07× FFmpeg's time, because VP9+alpha encoding is slower.

## 1. 4K extraction

**The argv profiled** is HyperFrames 0.10.40's extraction for a 3840×2160 VP9 source:
- input: `-c:v libvpx-vp9 -noaccurate_seek -ss 0 -i src -t 12.03 -frames:v 360`;
- chain: `-vf tpad=stop_mode=clone:stop=1,settb=AVTB,setpts=…,settb=intb/2,setpts=…,fps=30:start_time=0:round=up,setparams…,scale=<halve if the source is ≥ 2× the canvas>:flags=area+accurate_rnd,scale=flags=neighbor+accurate_rnd,format=gbrp,scale=out_color_matrix=bt601:out_range=pc:flags=neighbor,format=yuv420p`;
- output: `-q:v 2 frame_%05d.jpg`.

It is a 2:1 area downscale, then a round trip through RGB to full-range BT.601, then JPEG.

**Profile.** `perf` on the b0a7fc6 binary: 40 CPU-s against FFmpeg's 19, spread as follows.

| Share of CPU | Stage |
|---|---|
| 22 % | horizontal scale pass |
| 34 % | yuv→rgb→yuv |
| 13 % | JPEG |
| 3 % | libm `round` |
| small | NVDEC decode |

| Fix | Effect (360 frames, standalone) | Output |
|---|---|---|
| **Maps hoisted past retiming filters.** HyperFrames' chain starts with `tpad`, which holds state, so no filter ran on the decoder's worker threads: the whole 4K chain ran in the graph thread. Stateless maps (scale, format, …) now move ahead of filters that only retime or retag frames: settb, setpts, setparams, null, tpad in clone mode, and fps to an equal or higher rate. | 7.5 s → 3.7 s | byte-identical |
| **FFmpeg's mjpeg quantiser for `-q:v`.** MPEG-1 intra matrix × q/8, DC 8, so the DQT is FFmpeg's byte for byte. `-q:v 2` used to map to "quality 97". | 233 MB → 137 MB (FFmpeg: 128 MB) | 44–45 dB against FFmpeg's JPEGs |
| **Faster kernels.** Scale filters cached and zero-weight taps trimmed (2:1 area has 2 taps, not 3); the tap loop unrolled per count; chroma blended once per row; exact 32-bit products; no libm `round`. The JPEG encoder is fed plane by plane. AVX2 builds are picked at run time; they use integer or non-FMA f64 arithmetic, so every CPU gets the same bytes (unit-tested). | 22 → 18 CPU-s | byte-identical |
| **Filters after the first run beside the decoder.** The rest of the chain goes to the worker threads, frames delivered in order. | short clips | byte-identical |

`jpeg-encoder`'s `simd` feature was tried and rejected: its AVX2 fdct changes the output (65 dB against the scalar build), so files would depend on the CPU.

**hwdec auto applies, and it matters:**
- 4K VP9 above 200 Mpx goes to NVDEC.
- With `RETINA_HWDEC=none` the same extraction takes 35 CPU-s against 17, and 5.2–6.0 s against 3.3–4.1 s.
- On short clips (2 s of 4K), NVDEC start-up costs 0.1–0.2 s.

**Final standalone medians** (3 interleaved runs, load 11–12):

| Binary | Wall | CPU (user) |
|---|---|---|
| FFmpeg 8 | 2.92 s | 19.9 s |
| Retina b0a7fc6 | 7.05 s | 40.4 s |
| Retina final | 3.22 s | 18.4 s |

At lower load, earlier: 2.29–2.41 s against 2.31–2.35 s.

**Still open on extraction:**
- **H.264 4K sources:** Retina takes 3.1–3.7 s against FFmpeg's 2.5 s, at equal CPU.
  - Decode alone favours Retina (NVDEC 1.0–1.3 s against FFmpeg's CPU decode at 1.4–1.7 s).
  - The cost is in the pipeline: a 2-GOP clip decodes as one or two sequential NVDEC jobs, with the 4K→1080 scale in that thread.
  - Copying the frame out to run the scale asynchronously did not help reliably (more CPU, high variance under load), so it was not kept.
  - The full H.264 render is still at parity (0.995×).
- **Short clips** (60 frames of 4K): 0.6–1.0 s against 0.4–0.6 s, from fixed start-up costs. The compat row `hf-extract-jpg` (a short clip) is SLOW at 2.7×; `hf2-extract-jpg-4k` (60 frames of 4K) passes at 0.93×.

## 2. VP9/VP8 alpha decoding

As in FFmpeg's libvpx wrappers, alpha is decoded only with `-c:v libvpx-vp9` or `libvpx` before `-i`, on a Matroska track with AlphaMode 1. Without `-c:v`, alpha is ignored, as FFmpeg's native decoders do.

**How it works:**
- The Matroska reader keeps each frame's BlockAdditional (id 1).
- A second libvpx decodes it, and its luma becomes the alpha. This runs on the CPU only.
- Frames carry alpha as RGBA inside Retina, which FFmpeg holds as yuva420p.
- rawvideo/NUT with no `-pix_fmt` writes yuva420p, the probe HyperFrames uses; the NUT reader knows the fourcc `Y4 0x0B 0x08`.
- PNG writes RGBA, and the new filter `alphaextract` gives the alpha as gray.

**Preserving alpha and PNG size in the HyperFrames command:**
1. **`tpad` converted every frame to yuv420p.** The alpha was lost in HyperFrames' chain, and it also broke the premise of hoisting: a map moved ahead of tpad could be converted back. Frames now keep their pixel format; only colour padding is made, in that format.
2. **PNG with `-compression_level 1` came out 2.3× bigger than FFmpeg's** (fdeflate with the Sub filter: 878 MB against 346 MB for 240 RGBA frames). An A/B render showed HyperFrames' Chrome capture 2.5–3 s slower decoding them (14.8–15.3 s against 11.9–12.8 s). Retina now writes as FFmpeg does: Paeth-filtered rows (the first as Sub) and one zlib stream at that level. That gives 390 MB, with the pixels unchanged.
3. **Key frames are placed per stream by libvpx.** A GOP-parallel decode starting on a colour key frame whose alpha frame is inter would have lost that range's alpha. Decoding now starts only where both streams have a key frame.

**Results:**
- Alpha against FFmpeg: identical (PSNR ∞ / 138 dB) on decode, through HyperFrames' chain, and in PNG extraction.
- RGB against FFmpeg: 46–56 dB, the usual YUV→RGB conversion difference.
- HyperFrames' other probe, `-frames:v 3 -vf scale=8:8 -pix_fmt rgba -f rawvideo`, gives alpha within 4 levels: Retina scales in RGBA.

## 3. cropdetect

The measured behaviour of FFmpeg 8's `cropdetect` in black mode:
- `checkline` per row and column, means with integer division;
- the crop box only grows from frame to frame (`reset_count` aside);
- `skip`, `round`, `limit` (`lrint`), `max_outliers`;
- log lines `x1:.. x2:.. y1:.. y2:.. w:.. h:.. x:.. y:.. pts:.. t:.. limit:.. crop=w:h:x:y` and the `lavfi.cropdetect.*` metadata.

`mode=mvedges` needs the decoder's motion vectors and is refused.

On a letterboxed clip the lines are identical to FFmpeg's (default options, and `limit=0.2:round=2:reset=10`). The compat rows `hf2-cropdetect` are SLOW at 1.4–1.8× on tiny 640×480 two-second inputs.

## 4. Re-timing the HyperFrames renders

**Method:**
- HyperFrames CLI 0.10.40.
- Each run puts either the real FFmpeg 8 or the Retina shim first on PATH (logging every argv), with a fresh `HYPERFRAMES_EXTRACT_CACHE_DIR` per render.
- 3 reps; the arms alternate first and second.
- The 1-minute load is recorded before and after each render.

**The host was shared.** Another job was running CPU benchmarks, so there are two passes:
- First pass: load 12–38;
- Second pass: load 9–19, reported below.

| Composition | FFmpeg median (runs) | Retina median (runs) | Ratio | Stages (median, ff / rt) | Load |
|---|---|---|---|---|---|
| warm-grain example → MP4 | 5.49 s (5.41, 5.49, 5.52) | 5.43 s (4.98, 5.43, 6.05) | 0.99 | capture 3.4 / 3.4 | ~10 |
| 4K VP9 + music + title + captions → MP4 | 18.49 s (15.0, 18.5, 19.3) | 12.61 s (12.6, 12.6, 16.7) | **0.68** | extract 4.8 / 2.9, capture 9.3 / 6.8 | ~11 |
| same with a 4K **H.264** source → MP4 (new) | 12.71 s (10.9, 12.7, 14.5) | 12.65 s (12.5, 12.7, 13.1) | 1.00 | extract 2.5 / 3.3, capture 6.9 / 6.3 | ~14 |
| 4K VP9 + **transparent WebM overlay** → MP4 (new) | 20.35 s (19.9, 20.4, 22.5) | 20.69 s (18.0, 20.7, 21.8) | 1.02 | extract 5.9 / 6.1, capture 10.0 / 10.4 | ~15 |
| example → transparent WebM | 36.77 s (35.5, 36.8, 38.2) | 39.50 s (39.1, 39.5, 39.7) | 1.07 | encode 23.7 / 27.0 | ~18 |
| 4K VP9 footage → GIF | 89.82 s (78.0, 89.8, 93.3) | 62.47 s (60.5, 62.5, 63.9) | **0.70** | | ~14 |

**Outputs** (rep 1, FFmpeg arm against Retina arm):
- warm-grain MP4: 54.1 dB, SSIM 0.997.
- VP9 footage MP4: 43.2 dB, 0.989. H.264 footage: 43.3 dB, 0.990. Overlay: 42.0 dB, 0.979.
- Transparent WebM: alpha planes 48.0 dB.
- Durations are identical everywhere.

**Against HyperFrames' lossless reference frames:**
- VP9 footage MP4: FFmpeg 45.8 dB, Retina 44.1 dB. The gap is the x264 encoder (GPL) rather than OpenH264.
- GIF: FFmpeg 29.5 dB, Retina 30.0 dB.

The overlay render was checked by eye: the same frame from both arms shows the transparency composited over the footage. Every render exited 0, and HyperFrames refused no argv.

**Under load 12–38** (the first pass), Retina was slower on the motion-graphics MP4 (1.52×) and the H.264 MP4 (1.13×), both in the capture stage.
- On its own, Retina's encoder on the same MJPEG stream is faster than libx264: 1.4–2.4 s against 2.3–3.0 s, 7.5 CPU-s against 12.7.
- The quieter pass is at parity.
- So contention with Chrome is the likely factor. This is plausible, not proven.

**HyperFrames' video-layer passthrough** (H.264 background straight into the final encode) is off by default (`HF_VIDEO_LAYER_PASSTHROUGH`). With it set, it still did not engage on the test composition, so that argv path is untested.

## Compatibility cases (`tests/compat/corpus.toml`)

| Row | What it checks | Result |
|---|---|---|
| `hf2-extract-jpg-4k` | HyperFrames' exact 4K extraction argv | PASS, 0.93× |
| `hf2-jpeg-qscale` | the `-q:v` quantiser | PASS, SLOW 1.37× on 3 frames |
| `hf2-alpha-decode-alpha` | the alpha plane, via alphaextract | PASS, ∞ dB |
| `hf2-alpha-decode-rgba-png` | HyperFrames' PNG extraction of an alpha source | PASS |
| `hf2-alpha-through-tpad` | alpha through the retiming chain | PASS |
| `hf2-alpha-probe-nut-yuva` | the NUT probe frame | DEVIATION: pix_fmt and alpha are FFmpeg's; the colour of the 8×8 probe is scaled in RGB |
| `hf2-alpha-probe-pixfmt-yuva` | ffprobe of a yuva420p NUT | PASS |
| `hf2-alpha-opaque-vp9` | `-c:v libvpx-vp9` on VP9 without alpha stays yuv420p | PASS |
| `hf2-cropdetect`, `-opts`, `-verbatim` | log lines and metadata | PASS / SLOW |

`hf-webm-alpha-decode` now runs (exit code check).

compat fast, all families, 341 cases:

| Status | Count |
|---|---|
| PASS | 292 |
| DEVIATION | 25 |
| SLOW | 23 |
| HARNESS_ERROR | 1 |

The HARNESS_ERROR was `reg-fuzz-a777-68`: duplicate IDs in the measured corpus caused a race under `--jobs`.

Unit tests cover:
  - `mulsh8` matches the i64 product;
  - the AVX2 builds give the same bytes as the plain ones;
  - the area tap trim;
  - FFmpeg's DQT;
  - PNG Paeth round trip;
  - NUT yuva fourcc;
  - VP8/VP9 key-frame bits.

## Gaps and notes

- H.264 4K extraction stage: 3.3 s against 2.5 s (see 1). Short clips pay 0.1–0.4 s of start-up.
- VP9+alpha WebM encoding: 1.07× (27.0 s against 23.7 s encode).
- **NUT output** holds video only: FFmpeg also writes audio when there is no `-an`. HyperFrames reads only `v:0`.
- **Alpha decoding** runs on the CPU only, and a rotated or resized alpha stream drops its alpha.
- **`cropdetect mode=mvedges`** is refused.
- **x264-grade quality** would need x264 (GPL): not added.
