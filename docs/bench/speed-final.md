# Speed, memory and framemd5 against FFmpeg 8 (`11ce425`)

Measured on 2026-12-14, 14:48 to 17:00 CET. [Unrounded medians](../benchmark/speed-medians.csv)
for the 8- and 16-thread runs. For output comparisons see [compat-fast.md](compat-fast.md).

## Setup

- **Host:** Ryzen 7 9800X3D (8 cores, 16 threads), 64 GB, RTX 5080, Ubuntu. No other Retina
  job ran. Before every timed run the 1-minute load had to be under 4; the recorded loads
  are 3.4 to 4.0.
- **Retina:** built from `11ce425` with `cargo build --release --locked`.
  Arm `none`: `-hwaccel none`, `RETINA_THREADS=N`. Arm `auto`: the default (`-hwaccel auto`),
  `RETINA_THREADS=N`.
- **FFmpeg:** `/usr/bin/ffmpeg` 8.0.1-3ubuntu2+esm5 (the compat oracle), CPU decoding, run as
  `ffmpeg -threads N -filter_threads N`.
- **Method:** `scripts/speed.py`-style rows, the same arguments for both tools, runs interleaved,
  median of 5 wall times (min–max given). Ratio = Retina / FFmpeg; below 1 is faster.
- **Clips (4K):** H.264 and HEVC: 60 s of `aerial-alps2` encoded with x264 medium CRF 23 and
  x265 fast CRF 26; VP8: first 30 s of `drone-spain18`, stream copy; VP9: first 30 s of
  `4k-coast13`, stream copy; AV1: `traffic42` (22 s, 10-bit). `scripts/speed_clips.sh` makes
  them. `aerial-alps2` and `drone-spain18` come from the held-out set. The decoder speed work
  was timed on them, so they are not held out for speed; no agent run and no compatibility
  case has used them.
- **Rows:** full decode `-map 0:v:0 -vf setpts=PTS -f null -`; sheet
  `select='isnan(prev_selected_t)+gte(t-prev_selected_t\,0.5)',scale=400:-2,drawtext=…,tile=4x4`
  to one PNG; `scdet` `-vf scale=480:-2,scdet=threshold=10 -f null -`; `blackdetect`
  `-vf scale=320:-2,blackdetect=d=0:pix_th=0.1 -f null -`.

## Speed: 8 threads

| Clip | Row | FFmpeg s (min–max) | Retina `none` s (min–max) | Retina `auto` s (min–max) | `none` / FFmpeg | `auto` / FFmpeg | Load |
|---|---|---|---|---|---|---|---|
| H.264 | full decode | 4.87 (4.82–4.89) | 4.79 (4.74–4.87) | 3.55 (3.55–3.55) | 0.98 | 0.73 | 3.76–3.98 |
| H.264 | sheet | 0.89 (0.88–0.93) | 0.52 (0.49–0.55) | 0.36 (0.36–0.36) | 0.58 | 0.40 | 3.35–3.72 |
| H.264 | `scdet` | 5.23 (5.18–5.36) | 4.94 (4.89–5.04) | 2.70 (2.70–2.72) | 0.94 | 0.52 | 3.63–3.93 |
| H.264 | `blackdetect` | 5.24 (5.23–5.47) | 4.94 (4.85–5.14) | 2.71 (2.70–2.76) | 0.94 | 0.52 | 3.78–3.97 |
| HEVC | full decode | 5.98 (5.88–6.43) | 5.90 (5.75–5.91) | 3.13 (3.11–3.13) | 0.99 | 0.52 | 3.65–3.99 |
| HEVC | sheet | 1.05 (1.04–1.05) | 0.53 (0.53–0.55) | 0.29 (0.29–0.30) | 0.51 | 0.28 | 3.61–3.80 |
| HEVC | `scdet` | 6.36 (6.35–6.38) | 5.40 (5.37–5.49) | 2.41 (2.39–2.44) | 0.85 | 0.38 | 3.58–3.98 |
| HEVC | `blackdetect` | 6.33 (6.28–6.34) | 5.41 (5.38–5.52) | 2.39 (2.37–2.42) | 0.85 | 0.38 | 3.58–3.90 |
| VP8 | full decode | 1.43 (1.41–1.43) | 1.35 (1.33–1.40) | 1.37 (1.36–1.38) | 0.95 | 0.96 | 3.79–3.98 |
| VP8 | sheet | 0.44 (0.44–0.46) | 0.33 (0.33–0.34) | 0.33 (0.32–0.34) | 0.75 | 0.74 | 3.79–3.88 |
| VP8 | `scdet` | 1.66 (1.63–1.69) | 1.60 (1.55–1.61) | 1.58 (1.56–1.59) | 0.97 | 0.95 | 3.79–3.97 |
| VP8 | `blackdetect` | 1.65 (1.62–1.67) | 1.54 (1.50–1.57) | 1.56 (1.53–1.57) | 0.93 | 0.94 | 3.76–3.95 |
| VP9 | full decode | 4.39 (4.33–4.45) | 1.68 (1.67–1.70) | 1.70 (1.67–1.71) | 0.38 | 0.39 | 3.64–3.87 |
| VP9 | sheet | 1.45 (1.44–1.47) | 0.50 (0.50–0.51) | 0.50 (0.50–0.52) | 0.34 | 0.35 | 3.77–3.94 |
| VP9 | `scdet` | 4.54 (4.50–4.55) | 2.00 (1.99–2.02) | 2.01 (2.00–2.04) | 0.44 | 0.44 | 3.78–3.96 |
| VP9 | `blackdetect` | 4.52 (4.51–4.54) | 1.96 (1.95–2.03) | 1.94 (1.93–1.96) | 0.43 | 0.43 | 3.77–3.99 |
| AV1 10-bit | full decode | 4.69 (4.57–4.78) | 4.44 (4.36–4.57) | 4.47 (4.36–4.71) | 0.95 | 0.95 | 3.79–3.99 |
| AV1 10-bit | sheet | 3.10 (3.07–3.19) | 2.07 (2.02–2.18) | 0.83 (0.82–0.83) | 0.67 | 0.27 | 3.74–3.98 |
| AV1 10-bit | `scdet` | 5.05 (4.99–5.92) | 4.92 (4.80–5.61) | 3.48 (3.39–3.70) | 0.97 | 0.69 | 3.77–3.98 |
| AV1 10-bit | `blackdetect` | 5.25 (4.98–5.52) | 5.00 (4.84–5.01) | 3.42 (3.40–3.62) | 0.95 | 0.65 | 3.65–3.97 |

## Speed: 16 threads (decode and `scdet`)

| Clip | Row | FFmpeg s (min–max) | Retina `none` s (min–max) | Retina `auto` s (min–max) | `none` / FFmpeg | `auto` / FFmpeg | Load |
|---|---|---|---|---|---|---|---|
| H.264 | full decode | 3.39 (3.33–3.67) | 3.43 (3.34–3.73) | 3.35 (3.33–3.44) | 1.01 | 0.99 | 3.76–3.98 |
| H.264 | `scdet` | 4.47 (4.42–4.49) | 3.54 (3.48–3.65) | 2.71 (2.70–2.72) | 0.79 | 0.61 | 3.67–3.96 |
| HEVC | full decode | 3.89 (3.85–3.90) | 4.57 (4.54–4.58) | 3.09 (3.09–3.09) | 1.18 | 0.80 | 3.64–3.99 |
| HEVC | `scdet` | 4.98 (4.95–5.32) | 4.57 (4.22–4.83) | 2.42 (2.41–2.54) | 0.92 | 0.49 | 3.68–3.95 |
| VP8 | full decode | 1.01 (0.98–1.04) | 1.06 (1.02–1.11) | 1.02 (1.00–1.09) | 1.05 | 1.01 | 3.87–3.94 |
| VP8 | `scdet` | 1.74 (1.72–1.76) | 1.23 (1.21–1.25) | 1.23 (1.22–1.25) | 0.70 | 0.71 | 3.82–3.99 |
| VP9 | full decode | 4.49 (4.42–4.51) | 1.64 (1.62–1.66) | 1.65 (1.63–1.65) | 0.37 | 0.37 | 3.69–3.99 |
| VP9 | `scdet` | 4.68 (4.66–4.72) | 1.99 (1.98–2.01) | 1.99 (1.94–2.01) | 0.43 | 0.42 | 3.62–3.95 |
| AV1 10-bit | full decode | 4.66 (4.60–5.06) | 4.14 (3.94–5.34) | 4.06 (3.92–4.32) | 0.89 | 0.87 | 3.75–3.98 |
| AV1 10-bit | `scdet` | 5.36 (5.25–5.41) | 4.70 (4.54–4.72) | 3.43 (3.42–3.82) | 0.88 | 0.64 | 3.66–3.96 |

At 8 threads every row is at or below 1.0 in both modes. At 16 threads three CPU-only full
decodes are not faster than FFmpeg: HEVC 1.18, VP8 1.05 and H.264 1.01. FFmpeg gains more from
16 threads on those decodes than Retina does (FFmpeg HEVC 5.98 s to 3.89 s, Retina 5.90 s to
4.57 s). The run did not profile the cause.

## Speed: 6 s excerpts (8 threads, median of 7)

These timings use 6 s 4K excerpts (H.264, HEVC, VP8, AV1 10-bit) at the load
described above, `-threads 8 -filter_threads 8` for FFmpeg and `-threads 8`
with `RETINA_THREADS=8` for Retina.

| Clip | Row | FFmpeg s | Retina `none` s | Retina `auto` s | `none` / FFmpeg | `auto` / FFmpeg |
|---|---|---|---|---|---|---|
| H.264 | full decode | 0.593 | 0.544 | 0.491 | 0.92 | 0.83 |
| H.264 | `scdet` | 0.677 | 0.581 | 0.516 | 0.86 | 0.76 |
| H.264 | `blackdetect` | 0.639 | 0.542 | 0.500 | 0.85 | 0.78 |
| HEVC | full decode | 0.714 | 0.707 | 0.449 | 0.99 | 0.63 |
| HEVC | `scdet` | 0.751 | 0.741 | 0.462 | 0.99 | 0.62 |
| HEVC | `blackdetect` | 0.762 | 0.732 | 0.456 | 0.96 | 0.60 |
| VP8 | full decode | 0.248 | 0.228 | 0.225 | 0.92 | 0.91 |
| VP8 | `scdet` | 0.335 | 0.281 | 0.273 | 0.84 | 0.81 |
| VP8 | `blackdetect` | 0.335 | 0.267 | 0.265 | 0.80 | 0.79 |
| AV1 10-bit | full decode | 2.295 | 2.039 | 2.036 | 0.89 | 0.89 |
| AV1 10-bit | `scdet` | 2.379 | 2.154 | 1.545 | 0.91 | 0.65 |
| AV1 10-bit | `blackdetect` | 2.457 | 2.173 | 1.553 | 0.88 | 0.63 |

## The agent scene sheet on the development clips (14 of 15 clips timed)

`-vf "select='gt(scene\,0.3)',scale=400:-2,drawtext=…,tile=6x6" -frames:v 1` to one PNG, no thread
option (each tool's default), median of 5 after a warm-up run.

| Clip | FFmpeg s | Retina `none` s | Retina `auto` s | `none` / FFmpeg | `auto` / FFmpeg |
|---|---|---|---|---|---|
| `surf25` | 18.57 | 8.69 | 8.64 | 0.47 | 0.47 |
| `surf-2015` | 14.39 | 13.48 | 13.48 | 0.94 | 0.94 |
| `flamingos` | 1.43 | 1.68 | 1.63 | 1.17 | 1.14 |
| `iceland` | 1.52 | 1.88 | 1.87 | 1.23 | 1.23 |
| `food24` | 3.98 | 4.44 | 4.40 | 1.12 | 1.11 |
| `skiing18` | 2.81 | 3.36 | 3.36 | 1.20 | 1.20 |
| `wildlife2` | 6.02 | 5.14 | 5.17 | 0.85 | 0.86 |
| `wildlife21` | 9.05 | 3.53 | 3.51 | 0.39 | 0.39 |
| `train12` | 9.31 | 3.92 | 3.96 | 0.42 | 0.43 |
| `4k-coast13` | 15.76 | 8.07 | 7.09 | 0.51 | 0.45 |
| `traffic42` | 5.25 | 7.12 | 4.83 | 1.36 | 0.92 |
| `drone1` | 25.87 | 12.26 | 12.32 | 0.47 | 0.48 |
| `Xx-5LK-nin8` | 18.18 | 14.30 | 14.24 | 0.79 | 0.78 |
| `wU0SakpKJDk` | 51.88 | 22.90 | 23.07 | 0.44 | 0.44 |

**5 clips are slower than FFmpeg on the CPU:** `flamingos` 1.17, `iceland` 1.23, `food24` 1.12, `skiing18` 1.20, `traffic42` 1.36.
The cause was not profiled in this run.

**The sheets show the same frames as FFmpeg's.** On 6 clips no frame passes the threshold, and
neither tool writes a sheet. On the other 8 the PNG bytes differ from FFmpeg's.
The cause is the `drawtext` label: with no `fontfile`, FFmpeg takes the system font from
fontconfig and Retina its embedded DejaVu Sans Mono. Outside the label boxes the sheets are
38 to 50 dB PSNR from FFmpeg's (scaler rounding); a different frame would be about 20 dB.

## Peak memory (whole process tree, PSS)

Full decode on the speed clips. Peak = whole-tree PSS, polled every 10 ms (AV1 worker
processes and the shared ring counted once). Max of 3 runs. Acceptance: at most 2× FFmpeg.

| Clip | Threads | FFmpeg MiB | Retina `auto` MiB | Retina `none` MiB | `auto` / FFmpeg | `none` / FFmpeg |
|---|---|---|---|---|---|---|
| H.264 | 8 | 363 | 323 | 392 | 0.89 | 1.08 |
| H.264 | unset | 586 | 586 | 585 | 1.00 | 1.00 |
| HEVC | 8 | 379 | 324 | 297 | 0.85 | 0.78 |
| HEVC | unset | 658 | 329 | 557 | 0.50 | 0.85 |
| VP8 | 8 | 197 | 196 | 196 | 0.99 | 0.99 |
| VP8 | unset | 342 | 319 | 319 | 0.93 | 0.93 |
| VP9 | 8 | 429 | 194 | 194 | 0.45 | 0.45 |
| VP9 | unset | 763 | 390 | 401 | 0.51 | 0.53 |
| AV1 10-bit | 8 | 581 | 1027 | 1001 | 1.77 | 1.72 |
| AV1 10-bit | unset | 670 | 1028 | 1027 | 1.53 | 1.53 |

Every row is under 2×. AV1 is the highest: 1.77× FFmpeg at 8 threads. The run's note gives the
cause as the frame delay of the built-in dav1d (8 frames held).

## framemd5 against FFmpeg

`-map 0:v:0 -f framemd5 -` with `-threads N` on both sides, Retina with `-hwaccel none`, one
6 s 4K excerpt per codec. For AV1 10-bit, FFmpeg converts to 8-bit with
`scale=sws_dither=none,format=yuv420p` (Retina's output format). "Equal" means every framemd5
line is identical: timestamps, sizes and hashes.

| Codec | Threads | Frames FFmpeg / Retina | Result |
|---|---|---|---|
| H.264 | 1 | 182 / 182 | equal |
| H.264 | 4 | 182 / 182 | equal |
| H.264 | 8 | 182 / 182 | equal |
| H.264 | 16 | 182 / 182 | equal |
| HEVC | 1 | 182 / 182 | equal |
| HEVC | 4 | 182 / 182 | equal |
| HEVC | 8 | 182 / 182 | equal |
| HEVC | 16 | 182 / 182 | equal |
| VP8 | 1 | 180 / 180 | equal |
| VP8 | 4 | 180 / 180 | equal |
| VP8 | 8 | 180 / 180 | equal |
| VP8 | 16 | 180 / 180 | equal |
| VP9 | 1 | 144 / 144 | equal |
| VP9 | 4 | 144 / 144 | equal |
| VP9 | 8 | 144 / 144 | equal |
| VP9 | 16 | 144 / 144 | equal |
| AV1 10-bit | 1 | 360 / 360 | equal |
| AV1 10-bit | 4 | 360 / 360 | equal |
| AV1 10-bit | 8 | 360 / 360 | equal |
| AV1 10-bit | 16 | 360 / 360 | equal |
