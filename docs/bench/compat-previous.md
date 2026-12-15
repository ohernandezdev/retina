# Compatibility suite against FFmpeg 8.0.1 (fast set, 2026-12-15)

Earlier 0.8.0 measurement, at a 1-minute load of about 8. See the [current results](compat-fast.md).
The tables were made with `compat.py --json run.json` and `tests/compat/report.py run.json`
using the cases and report format of that build.

## Method

`python3 tests/compat/compat.py` (what `scripts/compat.sh` runs after the build: two cases at a
time, four CPUs each). Each case is an FFmpeg or ffprobe command as agents and video tools write
it. The harness runs it with FFmpeg 8.0.1 (`8.0.1-3ubuntu2+esm5`) and with Retina, each run in an
empty directory of its own, and compares the outputs: pictures frame by frame (PSNR floor per case,
for each YUV plane, **not timestamps**), sound
as samples (error floor per case), probe output field by field, detector log lines by value.
The fast set uses 6 s excerpts of the development clips and short test clips, one clip per case,
plus the fuzz regressions (random filter chains that once failed). A command that takes less than
2 s runs twice with each tool, and every Retina run is compared with every FFmpeg run; the time is
the faster of the two. A case in which nothing was compared is an error.

- **PASS:** the output is within the case's tolerance of FFmpeg's, and the wall time is within
  the case's limit (1.0× FFmpeg by default, checked when FFmpeg takes more than 0.05 s).
- **SLOW:** the output matches, but the wall time is over the limit. It is listed, and fails the run
  only with `--timing-gate`.
- **DEVIATION:** a known difference, with its measured cause and the bound it must keep written in
  the case.
- **MISMATCH, ERROR, UNSUPPORTED:** none in this run.
- **Speed ratio:** Retina wall time / FFmpeg wall time, median over the matching cases of
  the task. **Token proxy:** what an agent reads from Retina (console text / 4, plus images at
  width × height / 750) divided by the same for FFmpeg, summed over the task. 0.00 means that
  Retina printed nothing where FFmpeg printed its banner and progress lines.

## Result: 379 cases, 352 same output as FFmpeg, 27 documented differences, 0 not matched

| # | Task | Cases | Same as FFmpeg | Documented difference | Not matched | Median speed ratio | Slower than limit | Token proxy |
|---|---|---|---|---|---|---|---|---|
| 1 | Understand a video | 22 | 22 | 0 | 0 | 0.11 | 0 | 0.82 |
| 2 | Find events | 10 | 10 | 0 | 0 | 0.84 | 3 | 0.81 |
| 3 | Build LLM context | 30 | 27 | 3 | 0 | 0.47 | 0 | 1.00 |
| 4 | Audio for speech-to-text | 18 | 18 | 0 | 0 | 0.29 | 0 | 0.00 |
| 5 | Measure audio | 19 | 19 | 0 | 0 | 0.26 | 0 | 0.84 |
| 6 | Edit | 30 | 30 | 0 | 0 | 0.26 | 0 | 0.98 |
| 7 | Change the aspect | 15 | 15 | 0 | 0 | 0.51 | 0 | 1.00 |
| 8 | Overlay | 18 | 18 | 0 | 0 | 0.38 | 0 | 0.00 |
| 9 | Encode a render | 37 | 34 | 3 | 0 | 0.44 | 3 | 0.96 |
| 10 | Compose | 15 | 15 | 0 | 0 | 0.54 | 0 | 0.97 |
| 11 | Transitions | 26 | 26 | 0 | 0 | 0.49 | 3 | 0.00 |
| 12 | Normalise and mix | 33 | 33 | 0 | 0 | 0.29 | 0 | 0.49 |
| 13 | Export | 36 | 29 | 7 | 0 | 0.71 | 4 | 1.00 |
| 14 | QA a render | 17 | 17 | 0 | 0 | 0.77 | 4 | 0.87 |
| – | Fuzz regressions | 53 | 39 | 14 | 0 | 0.56 | 4 | 0.41 |
| | **All** | **379** | **352** | **27** | **0** | **0.40** | **21** | **0.82** |

Geometric mean of the speed ratio over the matching cases: 0.35.

## The 21 cases slower than their limit (output matches)

| Case | Task | Clip | Retina / FFmpeg | FFmpeg, s | Output check |
|---|---|---|---|---|---|
| `pace-xfade-circleopen` | Transitions | `Xx-5LK-nin8` | 1.82 | 1.27 | xco.mp4: 90 frames, min PSNR 35.3 dB, chroma 44.3 dB |
| `qa-psnr-stats` | QA a render | `h264_1080` | 1.69 | 0.40 | psnr.txt: identical |
| `export-thumbnail-filter` | Export | `phone_rot90` | 1.48 | 0.16 | thumb.png: 1 frames, min PSNR 41.7 dB, chroma 45.8 dB |
| `glitch-trio` | Find events | `freeze_h264` | 1.36 | 0.13 | scdet: 0 lines match |
| `qa-freezedetect` | QA a render | `freeze_h264` | 1.33 | 0.13 | freezedetect: 1 lines match |
| `reg-fuzzC-4242-27` | Export | `h264_1080` | 1.32 | 0.16 | out.mp4: 2 frames, min PSNR 37.5 dB, chroma 40.4 dB |
| `qa-framemd5` | QA a render | `h264_1080` | 1.30 | 0.72 | md5.txt: 211 lines match |
| `hf-extract-jpg` | Encode a render | `food24` | 1.30 | 0.55 | frame_00001.jpg: 1 frames, min PSNR 49.5 dB, chroma 48.6 dB |
| `reg-fuzz-7-6` | Fuzz regressions | `surf-2015` | 1.27 | 0.57 | Parsed_showinfo_3: 60 lines match |
| `hw-scdet-auto` | Find events | `food24` | 1.27 | 0.68 | scdet: 5 lines match |
| `reg-fuzz-7-16` | Fuzz regressions | `hevc_1080` | 1.26 | 0.64 | Parsed_showinfo_1: 618 lines match |
| `reg-fuzz-7-4` | Fuzz regressions | `hevc_1080` | 1.26 | 0.13 | Parsed_showinfo_2: 116 lines match |
| `hf2-extract-jpg-4k` | Encode a render | `4k-coast13` | 1.21 | 0.62 | frame_00001.jpg: 1 frames, min PSNR 49.2 dB, chroma 49.4 dB |
| `pace-xfade-slideleft` | Transitions | `4k-coast13` | 1.17 | 1.29 | xsl.mp4: 90 frames, min PSNR 37.0 dB, chroma 45.6 dB |
| `scene-scores-every-frame` | Find events | `food24` | 1.11 | 1.03 | stdout: identical |
| `opt-force-key-times-webm` | Export | `h264_1080` | 1.11 | 0.19 | packet=flags: 48 values match |
| `hf-gif-paletteuse` | Encode a render | `food24` | 1.09 | 0.24 | out.gif: 24 frames, min PSNR 33.6 dB, chroma 31.3 dB |
| `pace-xfade-dissolve` | Transitions | `skiing18` | 1.08 | 1.34 | xds.mp4: 90 frames, min PSNR 33.4 dB, chroma 42.1 dB |
| `export-thumb-jpg` | Export | `h264_1080` | 1.06 | 0.15 | thumb.jpg: 1 frames, min PSNR 50.1 dB, chroma 49.2 dB |
| `reg-fuzz-a4242-10` | Fuzz regressions | `h264_1080` | 1.05 | 0.22 | rms.txt: 796 lines match |
| `qa-framemd5-pix-nv12` | QA a render | `skiing18` | 1.03 | 0.22 | md5.txt: 21 lines match |

The run shared the PC with other work, and these times are the faster of one or two runs, not
medians. 23 slow cases of a run an hour earlier were timed again against the binary of
the preceding build, 5 interleaved runs each: none got slower beyond timing noise (0.93 to 1.03 of its time).

## The 27 documented differences

| Case | Task | Clip | Cause (as written in the case) |
|---|---|---|---|
| `reg-fuzz-a31337-155` | Fuzz regressions | `flamingos` | atempo on an Opus source: the decoders differ by about 1e-4, enough to move a WSOLA splice and the length |
| `reg-fuzz-a31337-231` | Fuzz regressions | `food24` | atempo on an Opus source: the decoders differ by about 1e-4, enough to move a WSOLA splice |
| `reg-fuzz-a31337-247` | Fuzz regressions | `food24` | the Opus clip's damaged packet (FFmpeg's concealment vs libopus) amplified by +6 dB of gain and boost |
| `reg-fuzz-a31337-284` | Fuzz regressions | `flamingos` | atempo on an Opus source: the decoders differ by about 1e-4, enough to move a WSOLA splice |
| `reg-fuzz-a31337-37` | Fuzz regressions | `audio_f32` | lavfi negotiates s16 for the filters before volumedetect (it takes s16 only), so FFmpeg runs the equalizer on truncated s16 samples; Retina stays in float: mean_volume one display step apart |
| `reg-fuzz-a31337-96` | Fuzz regressions | `audio_f32` | lavfi negotiates s16 for highpass before volumedetect (it takes s16 only): FFmpeg filters truncated s16 samples, Retina float samples: mean_volume one display step apart |
| `reg-fuzz-a4242-160` | Fuzz regressions | `audio_wav` | aformat inside a graph: FFmpeg moves the rate conversion upstream of rate-agnostic filters (here before adelay), Retina converts where aformat stands |
| `reg-fuzz-a4242-197` | Fuzz regressions | `food24` | aformat inside a graph: FFmpeg converts upstream of atempo, Retina where aformat stands (frame boundaries differ) |
| `reg-fuzz-a4242-235` | Fuzz regressions | `food24` | aformat inside a graph: FFmpeg converts upstream of volume and atempo, Retina where aformat stands |
| `reg-fuzz-a4242-24` | Fuzz regressions | `flamingos` | aformat inside a graph: FFmpeg converts upstream of asetnsamples, Retina where aformat stands |
| `reg-fuzz-a4242-272` | Fuzz regressions | `food24` | FFmpeg's adelay stamps its leading silence NOPTS when its input starts late (after atrim); Retina keeps the input's time |
| `reg-fuzz-a9001-146` | Fuzz regressions | `audio_f32` | atempo: on float input a near-tie between two correlation peaks (FFmpeg's av_tx FFT vs realfft) can move a WSOLA splice |
| `reg-fuzz-a9001-37` | Fuzz regressions | `h264_1080` | lavfi negotiates s16 for bass (volumedetect takes s16 only) and upmixes before it; Retina keeps float through bass: mean_volume one display step apart |
| `reg-fuzz-a9001-70` | Fuzz regressions | `food24` | atempo: on float input a near-tie between two correlation peaks (FFmpeg's av_tx FFT vs realfft) can move a WSOLA splice, and with it the length |
| `frame-rgb24-raw` | Build LLM context | `wildlife2` | pixel values in RGB: FFmpeg's default yuv->rgb path comes out about 2 levels darker than its own accurate_rnd+full_chroma_int+full_chroma_inp (40 dB apart); Retina rounds exactly and has no bias against that one (40-43 dB) |
| `gray-raw-from-format` | Build LLM context | `h264_1080` | gray from limited-range luma: FFmpeg scales the 4K luma and widens its range in one step, Retina in two |
| `rgb-raw-from-format` | Build LLM context | `h264_1080` | pixel values in RGB, as in frame-rgb24-raw: FFmpeg's default yuv->rgb path is about 2 levels darker than its own accurate one |
| `hf-gif-palettegen` | Encode a render | `food24` | the palette image differs in colour order (FFmpeg sorts its boxes another way); hf-gif-paletteuse compares the GIF made with it |
| `hf-webm-alpha-decode` | Encode a render | `food24` | 8x8 RGBA from 4:2:0 in one step: FFmpeg's default path skips every other chroma sample (34 levels from the mean of the full frame); Retina is within 24 levels of FFmpeg's full_chroma_inp result and keeps the alpha exactly |
| `hf2-alpha-probe-nut-yuva` | Encode a render | `food24` | the pix_fmt (yuva420p) and the alpha are FFmpeg's; Retina holds yuva420p pictures as RGBA, so the 8x8 downscale runs in RGB and the colour of this probe frame differs (HyperFrames reads only its pix_fmt) |
| `export-gif` | Export | `drone1` | Without palettegen, FFmpeg's GIF encoder maps to a fixed 3-3-2 palette (about 21 dB from the source on skiing18); retina picks a palette per frame (about 39 dB), so the two differ where colours are subtle |
| `export-size-limit` | Export | `wildlife21` | FFmpeg overshoots -fs by the frames x264 still holds when the muxer sees the size and by the packet that crossed it (94 frames, 530 kB for 300k here); retina keeps only the packets that fit under the limit, at any CPU count (the file is the limit plus the MP4 index) |
| `reg-fuzzC-4242-184` | Export | `flamingos` | thumbnail after scale: Retina's scaler is not bit-exact with swscale, and thumbnail's argmin over near-equal histograms then picks a neighbouring frame (with the same input frames both pick the same ones, checked on skiing18) |
| `reg-fuzzC-4242-263` | Export | `surf25` | CRF 28: OpenH264 and x264 at the same quality differ frame by frame; against the source retina 31.0 dB / FFmpeg 31.9 dB average, min 30.7 / 29.6 |
| `reg-fuzzC-4242-269` | Export | `traffic42` | 10-bit source (traffic42): FFmpeg keeps 10 bits and writes VP9 profile 2, retina's pipeline is 8-bit |
| `reg-fuzzC-4242-286` | Export | `wU0SakpKJDk` | low bit rate: two lossy encoders at 500k differ by more than 28 dB (x264 ultrafast against x264 veryfast: 30.0 dB min); against the source retina 30.8 dB / FFmpeg 30.6 dB average |
| `reg-fuzzC-777-225` | Export | `traffic42` | 10-bit source (traffic42): FFmpeg converts it to 8 bits for thumbnail with swscale, retina with its own rounding; thumbnail's argmin over near-equal histograms then picks a neighbouring frame |

## Summary by cause

Of the 21 matching cases over their time limit, 10 took less than 0.3 s with
FFmpeg. The worst ratio was 1.82 on a 1.3 s command. The 27 differences were:
  - audio format negotiation: FFmpeg converts samples to 16 bits or converts the rate at
    another point of the graph, where Retina keeps float (7 cases);
  - `atempo`: a near-tie between two correlation peaks, or the 1e-4 difference between two Opus
    decoders, moves a splice (5);
  - pixel values in RGB and gray output: FFmpeg's default conversion is about 2 levels darker than
    its own accurate mode, which Retina follows, and very small RGBA pictures are scaled another
    way (5);
  - lossy encoders: OpenH264 is not x264 (2);
  - GIF: Retina picks a palette per frame where FFmpeg uses a fixed one (1), and `palettegen`
    orders its colours another way (1);
  - 10-bit sources: FFmpeg keeps 10 bits for VP9 output, and converts to 8 bits with swscale
    for `thumbnail` (2);
  - `thumbnail` after `scale` picks a neighbouring frame, because Retina's scaler is not
    bit-exact with swscale (1); `-fs` stops under the limit, where FFmpeg overshoots it (1);
    `adelay` timestamps (1); a damaged Opus packet concealed differently (1).
