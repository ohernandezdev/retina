# Retina on macOS (Apple Silicon): ARM speed and VideoToolbox

Measured builds: `a63271b` and `b4fd94d`.
Mac: MacBook Pro **M2 Pro** (12 cores: 8P + 4E), 32 GB, macOS 15.8.3,
rustc 1.100.1. The Mac was in use during the work (coreduetd, WindowServer and a VM took about
two cores; 1-minute load 4 to 11), so every timing is an interleaved median of 3 after an
untimed warm-up, and CPU seconds (user + sys from `wait4`) are the steadier figure.

## Verdict

- **Opus alignment.** The Opus failure was the test, not the encoder: FFmpeg decodes
  Retina's aarch64 Opus file at 44.4 dB. The test lined up one channel of a pure tone, where
  lag 109 (one 440 Hz period) and lag 0 differ by less than the codec's noise; lag 109 puts the
  660 Hz channel half a period out, hence exactly -3.0 dB. It now lines up both channels.
- **ARM CPU speed measured, and the build-related gaps narrowed** (all
  bit-exact): libavc/libhevc now run their NEON assembly on macOS (translated to Apple's
  syntax and ABI), rav1d its AArch64 assembly (the crates.io package lacks a header), and the
  scaler a NEON horizontal pass. 4K H.264 decode went 1.59 -> **0.90** of FFmpeg 8, HEVC
  1.92 -> 1.31, AV1 **6.55 -> 1.35**, H.264 scans 2.2 -> **1.0**, VP8 scans 1.6 -> 1.1.
- **VideoToolbox works**: `-hwaccel videotoolbox` and `auto` on macOS for H.264, HEVC and VP9
  (AV1 where the Mac has it; the M2 does not), **bit-exact with the CPU decoders** on every
  clip tried, and **up to 9 times faster than `ffmpeg -hwaccel videotoolbox`** on the same rows
  (H.264 4K decode 0.39 s vs 1.97 s, HEVC 0.36 s vs 1.61 s, VP9 1.06 s vs 1.87 s). Silent CPU
  fallback (with a note) for codecs, formats or Macs the engine cannot take.

## 1. Measuring Opus quality (`encoded_outputs_decode_back`)

Evidence (Mac, Retina at a63271b): a 2 s stereo WAV (440 Hz left, 660 Hz right) encoded by
Retina to `a.opus`:

| decoder of Retina's file | channel 0 | channel 1 |
|---|---|---|
| FFmpeg 9.1 (libopus) | 44.4 dB at lag 109 (= 1 period of 440 Hz, i.e. lag 0) | 45.1 dB at lag 2400 (= 33 periods) |
| Retina | 44.4 dB | 44.1 dB |

So the encode, the pre-skip and the decode are right on aarch64. The test searched the lag on
channel 0 only (`samples[(24000 + i) * 2]`). A pure tone repeats every 109.09 samples, so lag
109 and lag 0 differ by a 0.09-sample phase error (about -46 dB), below Opus's noise (-44 dB):
whichever wins depends on the codec's rounding, and aarch64's libopus picked 109. Applied to
both channels, 109 samples is 1.5 periods of 660 Hz: an inverted channel, error 4x the signal on
one channel and 0 on the other, SNR exactly 10 log10(1/2) = -3.0 dB. Fix (34279af): the lag search sums
both channels (440 and 660 Hz together repeat every 218.18 samples, never on a whole sample).

## 2. ARM CPU speed

Same quick baselines as on Linux: 6 s 4K excerpts (H.264 x264 182 f, HEVC x265 182 f, VP9 144 f,
AV1 10-bit 360 f, VP8 `skiing18_6s` 180 f), `-threads 8` on both sides, full decode
(`-vf setpts=PTS -f null`), the agents' sheet recipe, `scale=480:-2,scdet=threshold=10`,
`scale=320:-2,blackdetect=d=0:pix_th=0.1`. FFmpeg: **8.0.1 static arm64** from martin-riedl.de
(the same version as the PC's oracle; SHA-256 checked against the site's file; unpacked in
a separate directory). Homebrew's FFmpeg 9.1 was already on the Mac: it is
within 2-9% of 8.0.1 on every row it can run (it has no `drawtext`, so no sheet row).

Ratio = Retina wall / FFmpeg 8.0.1 wall (CPU only, `-hwaccel none`).
[Unrounded final medians](../benchmark/apple-medians.csv).

| clip | row | FFmpeg 8 | Retina at a63271b | ratio before | Retina now (b4fd94d) | **ratio now** | CPU s now (FFmpeg) |
|---|---|---|---|---|---|---|---|
| H.264 | decode | 0.57 s | 0.90 s | 1.59 | 0.52 s | **0.90** | 3.1 (3.2) |
| H.264 | sheet | 0.74 | 0.68 | 0.93 | 0.40 | **0.55** | 2.7 (3.5) |
| H.264 | scdet | 0.58 | 1.26 | 2.18 | 0.60 | **1.04** | 3.9 (4.1) |
| H.264 | blackdetect | 0.58 | 1.26 | 2.16 | 0.58 | **1.00** | 3.7 (4.2) |
| HEVC | decode | 0.74 | 1.43 | 1.92 | 0.97 | **1.31** | 5.6 (3.4) |
| HEVC | sheet | 0.91 | 1.05 | 1.15 | 0.59 | **0.64** | 3.0 (3.7) |
| HEVC | scdet | 0.76 | 1.57 | 2.06 | 1.01 | **1.33** | 6.9 (4.3) |
| HEVC | blackdetect | 0.76 | 1.56 | 2.04 | 1.01 | **1.34** | 6.6 (4.3) |
| VP9 | decode | 1.13 | 0.52 | 0.45 | 0.52 | **0.46** | 3.5 (2.9) |
| VP9 | sheet | 1.27 | 0.52 | 0.41 | 0.51 | **0.40** | 3.6 (3.1) |
| VP9 | scdet | 1.13 | 0.82 | 0.72 | 0.76 | **0.68** | 6.1 (3.5) |
| VP9 | blackdetect | 1.13 | 0.81 | 0.72 | 0.74 | **0.66** | 5.9 (3.5) |
| AV1 10-bit | decode | 2.52 | 16.39 | 6.55 | 3.40 | **1.35** | 16.0 (16.0) |
| AV1 10-bit | sheet | 2.68 | 8.47 | 3.15 | 2.23 | **0.83** | 11.3 (16.2) |
| AV1 10-bit | scdet | 2.57 | 16.47 | 6.39 | 4.03 | **1.57** | 22.4 (19.5) |
| AV1 10-bit | blackdetect | 2.56 | 16.45 | 6.44 | 3.96 | **1.55** | 21.8 (19.2) |
| VP8 | decode | 0.53 | 0.51 | 0.98 | 0.48 | **0.92** | 3.3 (3.7) |
| VP8 | sheet | 0.75 | 0.53 | 0.71 | 0.48 | **0.65** | 3.3 (4.1) |
| VP8 | scdet | 0.54 | 0.86 | 1.58 | 0.59 | **1.10** | 4.2 (4.9) |
| VP8 | blackdetect | 0.54 | 0.89 | 1.66 | 0.57 | **1.05** | 3.6 (4.9) |

Base column: load 7-11; final: load 6-11. Several changes contribute to the final column.

### Contribution of each optimisation

The scaler file and test names below refer to the measured build. The current
[scaler tests](../../crates/retina/src/ff/scaler_cr/tests.rs) also compare SIMD
with scalar output. The decoder comparison used a separate set of H.264 and HEVC
clips, described under Exactness, not the downloadable footage.

| change | effect (Mac, same session, A/B) | exactness |
|---|---|---|
| **libavc/libhevc NEON on macOS** (3f29d28, fd767bb). Upstream keeps the generic C on macOS (`DARWIN`) because the assembly is GNU/ELF. build.rs now translates every `.s` to Apple's assembler (leading `_` on symbols, `sym@GOTPAGE`/`@GOTPAGEOFF` for the GOT loads, ELF-only directives and the `#if` BTI/PAC/Linux-note blocks dropped, the macro file inlined; it asserts that no file uses x18, which Apple reserves). Apple's arm64 ABI packs stack arguments at their natural size where AAPCS64 gives each 8 bytes: for the 18 functions whose layout differs (a sub-8-byte argument followed by another; H.264 weighted bi-prediction, HEVC chroma deblocking, SAO, weighted prediction, format conversion) the assembly is renamed `*_aapcs` and `third_party/retina_arm_apple.c` calls it with the stack arguments widened to 64 bits, which Apple lays out exactly as AAPCS64. The list is computed from the libraries' prototypes; functions whose stack arguments sit at the same offsets (pointers only, or one trailing 32-bit value, e.g. the HEVC inverse transforms) are called directly. | H.264 decode 1.59 -> 0.94, sheet 0.92 -> 0.59; HEVC decode 1.95 -> 1.28, sheet 1.12 -> 0.65 (generic C vs NEON in the same binary, `RETINA_ITTIAM_ARCH=0`) | framemd5 equal to FFmpeg on 31 of 32 H.264/HEVC clips at 1/4/8/16 threads, and equal to the generic C on all 32 (the 32nd is `hevc_ctu16`, see below); plus explicit weighted bi-prediction (x265 `weightb`, 8 and 10-bit) and weighted fades |
| **rav1d's AArch64 assembly** (ef5cec4). The crates.io rav1d 1.1.0 lacks `src/arm/asm-offsets.h`, so its `asm` feature could not build on ARM. The workspace now patches rav1d to its own repository at the v1.1.0 tag's commit (same code, file present) and turns on `asm`, `asm_arm64_dotprod`, `asm_arm64_i8mm` on aarch64. (The built-in dav1d is Linux x86-64 only, so macOS still uses rav1d.) | AV1 4K 10-bit decode 16.4 s -> **3.6 s**, CPU 65.6 -> 17.0 s (FFmpeg 16.9) | framemd5 equal at 1/8/16 threads on `av1_6s` and `traffic42_6s` |
| **NEON horizontal pass in the scaler** (swscale.rs `hscale_neon`, 124dba9): `smlal` on the zero-padded filters, the same integer sums as the scalar pass and the AVX2 kernel. The scan rows spent ~2.9 CPU-s in `swscale::run_plane` (profiled with `sample`), where FFmpeg spent ~0.9. | H.264 scdet 1.55 -> 0.99, blackdetect 1.52 -> 1.02, VP8 scdet 1.58 -> 1.05, HEVC scdet 1.41 -> 1.29 | the existing `simd_horizontal_pass_matches_the_scalar_one` test (8 sizes x 5 filters, 8- and 10-bit) passes on the Mac; scaled output on the Mac is byte-identical to Retina on Linux and to FFmpeg x86-64 |

Still behind FFmpeg on ARM: HEVC decode (1.31; 5.6 CPU-s against 3.4: libhevc's own per-frame
work, not a missing NEON path), AV1 scans (1.55: rav1d is 1.35 on decode and the 10-bit
pictures are scaled from 16-bit samples). Neither has a build-level cause left.

## 3. VideoToolbox hardware decoding

`crates/retina/src/media/hwdec/videotoolbox.rs` (own code; FFmpeg's videotoolbox.c read as a reference for
which atoms and pixel formats Apple expects, nothing copied):

- Frameworks linked (CoreFoundation, CoreMedia, CoreVideo, VideoToolbox). The two functions
  newer than the Intel build's minimum macOS (10.12) are looked up with `dlsym`:
  `VTIsHardwareDecodeSupported` (10.13) and `VTRegisterSupplementalVideoDecoderIfAvailable`
  (VP9, 11.0).
- The format description carries the container's `avcC` / `hvcC` / `vpcC` / `av1C` record as
  its sample-description extension atom, plus the full-range flag; samples go in as stored
  (length-prefixed NAL units). VP9 superframes are split and each frame submitted, only the
  shown one handed out (hidden ARFs and `show_existing_frame` packets work: 59 of them in a test
  clip). The session **requires** the hardware decoder (`RequireHardwareAcceleratedVideoDecoder`).
- Asynchronous decompression, 4 frames in flight (`RETINA_VT_DEPTH`): the output callback only
  retains the `CVPixelBuffer` with a submission id; `decode`/`flush` copy finished pictures out
  on the caller's thread (NV12 -> I420, P010 -> 8-bit with the CPU decoders' rounding), in
  decode order, and the pipeline reorders by tag as for NVDEC. Two sessions run at once
  (`RETINA_HWDEC_JOBS`; 1-4 sessions x 2-8 in flight measured: the defaults are within 3% of
  the best).
- Fallback, silent with a note (`-v verbose` `[hwaccel]` lines, `-retina_json` `hwaccel.notes`):
  VP8 (no VideoToolbox decoder), AV1 on Macs without the engine (M1/M2), 4:2:2/4:4:4,
  depths other than 8/10, a session the engine refuses (e.g. H.264 High 10), any decode error
  mid-range (the range is decoded again on the CPU from its entry point).
- `auto` on macOS (`hwdec::min_pixels`), from the crossover measured on this Mac (CPU vs VT,
  median of 5, 0.25 s to 6 s cuts at 720p, 1080p, 4K): a session costs 0.07-0.1 s; 4K H.264
  wins from ~3 s (threshold 800 Mpx), 4K HEVC from 0.5 s (150 Mpx); **VP9 never wins** on the M2
  Pro (engine 140 frames/s at 4K, libvpx with threads 250), so `auto` keeps VP9 on the CPU there;
  AV1 keeps the 30 Mpx threshold of the other platforms.
- prescaling (`RETINA_HWDEC_PRESCALE`) is not offered: the engine hands back full pictures.

### Exactness (framemd5 vs FFmpeg 8.0.1 and vs Retina's CPU decoders, on the Mac)

| set | result |
|---|---|
| Decoder tests (21 H.264 incl. CAVLC, slices, weighted P, B-pyramid, odd size, 4K; 11 HEVC incl. 10-bit 4K, CTU 16/32, slices, odd size) | 31/32 equal to FFmpeg, 32/32 equal to the CPU decoder (`hevc_ctu16` below) |
| VP9: 14 YouTube 4K clips (superframes, hidden frames), 2-pass ARF with 59 `show_existing_frame`, profile 2 10-bit, 853x481, error-resilient realtime, VP9 in MKV | all equal |
| H.264 MKV, full range, two-resolution concat; HEVC `hvc1`; weighted bi-prediction 8/10-bit | all equal |
| scaled outputs (scale to 320/480/1280, 5 clips) | VT == CPU on all |
| the Intel build (x86_64-apple-darwin, under Rosetta 2) with VT and on the CPU | equal to the arm64 CPU decoder on H.264, HEVC, VP9 and AV1 |

### Speed (4K 6 s, interleaved median of 3)

| clip | row | `ffmpeg -hwaccel videotoolbox` | Retina VT | **Retina/FFmpeg VT** | Retina `auto` | auto / FFmpeg CPU | CPU s: Retina VT (CPU decode) |
|---|---|---|---|---|---|---|---|
| H.264 | decode | 1.97 s | 0.39 s | **0.20** | 0.36 s | 0.62 | 0.66 (3.1) |
| H.264 | sheet | 2.07 | 0.28 | **0.14** | 0.28 | 0.37 | 0.55 (2.7) |
| H.264 | scdet | 2.14 | 0.62 | **0.29** | 0.58 | 1.00 | 3.7 (3.9) |
| H.264 | blackdetect | 1.94 | 0.58 | **0.30** | 0.54 | 0.93 | 3.3 (3.7) |
| HEVC | decode | 1.61 | 0.36 | **0.22** | 0.33 | 0.44 | 0.68 (5.6) |
| HEVC | sheet | 1.77 | 0.19 | **0.11** | 0.19 | 0.20 | 0.52 (3.0) |
| HEVC | scdet | 1.69 | 0.57 | **0.34** | 0.54 | 0.71 | 3.7 (6.9) |
| HEVC | blackdetect | 1.74 | 0.52 | **0.30** | 0.48 | 0.63 | 3.3 (6.6) |
| VP9 | decode | 1.87 | 1.06 | **0.57** | 0.57 (CPU) | 0.51 | 1.1 (3.5) |
| VP9 | sheet | 2.02 | 0.95 | **0.47** | 0.55 (CPU) | 0.43 | 0.6 (3.6) |
| VP9 | scdet | 1.79 | 0.97 | **0.54** | 0.77 (CPU) | 0.68 | 3.3 (6.1) |
| VP9 | blackdetect | 1.77 | 0.97 | **0.55** | 0.77 (CPU) | 0.68 | 3.9 (5.9) |

FFmpeg's VideoToolbox path is slower than its own CPU decoders on this Mac (one synchronous
frame at a time, then a copy); Retina's keeps four frames in flight in two sessions. With VT the
scans are bound by the scaler and detector on the CPU (3.3-3.7 CPU-s), not by decoding.

## 4. Decoder comparisons

| Check | Result |
|---|---|
| framemd5 on the Mac vs FFmpeg | CPU (NEON) at 1/4/8/16 threads: 176/184 equal; the 8 others are `hevc_ctu16` (x4) and `vp9_444` (x4), both explained below. VT: 44/46, same two clips. All codecs on the CPU incl. VP8, VP9 10-bit, AV1 10-bit: equal |
| compat fast | **0 MISMATCH / 0 ERROR** (294 PASS, 21 DEVIATION, 31 SLOW: the PC was at load 15-40 from other sessions during the run; SLOW is wall time against FFmpeg) |

## 5. Platform differences

1. **`hevc_ctu16`: Apple’s decoder agrees with libhevc.** `ffmpeg -hwaccel
   videotoolbox` == Retina VT == Retina libhevc (NEON and C), all three differing from FFmpeg's
   software HEVC decoder on the same 14 frames.
2. **Linking the Intel macOS release binary.**
   `rt_avc_simd_init` used `__builtin_cpu_supports`, whose `___cpu_model` lives in compiler-rt,
   which Rust's link (`-nodefaultlibs`) leaves out. Replaced by an own CPUID/XGETBV check
   (334f0de). Verified: `cargo build --target x86_64-apple-darwin` links, runs under Rosetta 2.
3. **AArch64 H.264 padding with NEON** (4+ threads): `pad_rows` pads arbitrary row counts, but the NEON pad
   functions loop 8 (luma) or 4 (chroma) rows at a time until the count is exactly zero.
   Fixed by padding the multiple through the function table and the rest with libavc's C
   (b104672). Linux AArch64 had the same bug (not run there since).

4. On the Mac, FFmpeg's own `scale` differs byte-wise from FFmpeg on x86-64 (its NEON swscale is
   another implementation); Retina gives the x86-64 bytes on both platforms. Compat runs on
   Linux, so nothing changes there; a compat run on the Mac would flag scaled rows.
5. Pre-existing format limits, the same on Linux: H.264 High 10, 4:2:2 and interlaced and HEVC
   4:2:2 are refused at open; 4:4:4 VP9 comes out as 4:2:0. VideoToolbox could decode the first
   three on a Mac; not wired.

## Limits of the measurements

- The ABI shims were checked with explicit-weight clips, NEON against generic C and
  FFmpeg, including the Intel build, early stopping and fallback. The macOS-only
  code was not checked with clippy. Linux memory tests (17 robustness and 2 audio
  tests) require `RLIMIT_AS` and `/proc` and did not run on macOS.
- AV1 through VideoToolbox is implemented but **untested on hardware**: the M2 has no AV1
  engine (M3 and later do). Only its fallback path is verified here.
- Intel Macs: VT verified only under Rosetta on Apple silicon (same frameworks, Apple
  silicon's engine underneath).
