# Compatibility suite against FFmpeg 8.0.1 (fast set, 2026-12-15)

Measured on a shared Ryzen 7 9800X3D with an RTX 5080. The two jobs shared a budget of
10 CPU threads and 8 GiB at idle priority. These wall times include contention; they
are not idle-host performance estimates. See also the [earlier measurement](compat-previous.md).

```sh
scripts/compat.sh --fast --jobs 2 --cpus-per-job 4 --json ./run.json
python3 tests/compat/report.py run.json --timings docs/benchmark/compat-times.csv
```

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
the faster of the two. Unexplained differences trigger additional comparisons
to check for inconsistent reference output. For output tests a case with nothing
to compare is an error.

- **PASS:** the output is within the case's tolerance of FFmpeg's, and the wall time is within
  the case's limit (1.0× FFmpeg by default, checked when FFmpeg takes more than 0.05 s).
- **SLOW:** the output matches, but the wall time is over the limit. The timing column
  also counts documented differences that exceeded the limit. Slow cases fail the
  run only with `--timing-gate`.
- **DEVIATION:** a known difference, with its measured cause and the bound it must keep written in
  the case.
- **REFUSED:** FFmpeg runs the command but Retina deliberately rejects it with exit
  status 69, the expected explanation and no file. This is not a match.
- **MISMATCH, ERROR, UNSUPPORTED:** none in this run.
- **Speed ratio:** Retina wall time / FFmpeg wall time, median over the matching cases of
  the task. **Token proxy:** what an agent reads from Retina (console text / 4, plus images at
  width × height / 750) divided by the same for FFmpeg, summed over the task. 0.00 means that
  Retina printed nothing where FFmpeg printed its banner and progress lines.

## Result: 415 cases, 379 same output as FFmpeg, 28 documented differences, 8 refused, 0 not matched

| # | Task | Cases | Same as FFmpeg | Documented difference | Refused, exit 69 | Not matched | Median speed ratio | Slower than limit | Token proxy |
|---|---|---|---|---|---|---|---|---|---|
| 1 | Understand a video | 24 | 24 | 0 | 0 | 0 | 0.12 | 0 | 0.90 |
| 2 | Find events | 10 | 10 | 0 | 0 | 0 | 0.82 | 3 | 0.80 |
| 3 | Build LLM context | 31 | 28 | 3 | 0 | 0 | 0.60 | 3 | 1.00 |
| 4 | Audio for speech-to-text | 21 | 20 | 0 | 1 | 0 | 0.28 | 0 | 0.15 |
| 5 | Measure audio | 20 | 20 | 0 | 0 | 0 | 0.26 | 0 | 0.84 |
| 6 | Edit | 35 | 33 | 0 | 2 | 0 | 0.15 | 0 | 0.98 |
| 7 | Change the aspect | 17 | 17 | 0 | 0 | 0 | 0.53 | 0 | 1.00 |
| 8 | Overlay | 22 | 21 | 0 | 1 | 0 | 0.22 | 2 | 1.04 |
| 9 | Encode a render | 41 | 37 | 3 | 1 | 0 | 0.52 | 2 | 0.96 |
| 10 | Compose | 17 | 17 | 0 | 0 | 0 | 0.61 | 1 | 0.96 |
| 11 | Transitions | 26 | 26 | 0 | 0 | 0 | 0.55 | 6 | 0.00 |
| 12 | Normalise and mix | 36 | 36 | 0 | 0 | 0 | 0.31 | 0 | 0.49 |
| 13 | Export | 44 | 34 | 8 | 2 | 0 | 0.80 | 7 | 0.98 |
| 14 | QA a render | 18 | 17 | 0 | 1 | 0 | 0.71 | 5 | 0.85 |
| – | Fuzz regressions | 53 | 39 | 14 | 0 | 0 | 0.55 | 6 | 0.41 |
| | **All** | 415 | 379 | 28 | 8 | 0 | 0.40 | 35 | 0.82 |

Geometric mean of the speed ratio over the matching cases: 0.35.

## Matching cases where FFmpeg was faster

All 36 matching cases that took longer are listed, including short commands below the timing threshold. Of the 35 cases over their time limit, 34 matched and 1 had a documented difference.

| Case | Task | Clip | Retina / FFmpeg | FFmpeg, s | Output check |
|---|---|---|---|---|---|
| `hf-extract-jpg` | Encode a render | `food24` | 2.3013 | 0.877 | frame_00001.jpg: 1 frames, min PSNR 49.5 dB, chroma 48.6 dB |
| `qa-blackdetect-astats` | QA a render | `coast_black_tail` | 2.0651 | 1.652 | blackdetect: 0 lines match |
| `pace-xfade-circleopen` | Transitions | `Xx-5LK-nin8` | 2.0393 | 1.874 | xco.mp4: 90 frames, min PSNR 35.3 dB, chroma 44.3 dB |
| `overlay-palette-png` | Overlay | `h264_1080` | 1.9953 | 0.092 | out.png: 1 frames, min PSNR 41.2 dB, chroma 46.7 dB |
| `overlay-yuva420p` | Overlay | `h264_1080` | 1.7879 | 0.100 | out.png: 1 frames, min PSNR 40.9 dB, chroma 46.7 dB |
| `pace-setpts-slow` | Transitions | `traffic42` | 1.7015 | 1.517 | slow.mp4: 60 frames, min PSNR 38.2 dB, chroma 46.5 dB |
| `hw-scdet-auto` | Find events | `food24` | 1.6180 | 0.813 | scdet: 5 lines match |
| `export-gif-palette-diff-bayer` | Export | `surf-2015` | 1.4812 | 4.377 | o.gif: 20 frames, min PSNR 30.9 dB, chroma 34.8 dB |
| `export-webm-vp9-crf` | Export | `wildlife21` | 1.4346 | 3.864 | out.webm: 48 frames, min PSNR inf dB, chroma inf dB |
| `reg-fuzz-7-6` | Fuzz regressions | `surf-2015` | 1.4320 | 0.750 | Parsed_showinfo_3: 60 lines match (FFmpeg's line 39 was split by another thread's log) |
| `hw-cuda-pipeline` | Build LLM context | `food24` | 1.3998 | 0.686 | s.png: 1 frames, min PSNR 32.4 dB, chroma 42.4 dB |
| `scene-scores-every-frame` | Find events | `food24` | 1.3507 | 1.314 | stdout: identical |
| `hw-sheet-auto` | Build LLM context | `food24` | 1.3428 | 0.775 | sheet.png: 1 frames, min PSNR 41.5 dB, chroma 43.8 dB |
| `qa-freezedetect` | QA a render | `freeze_h264` | 1.3306 | 0.305 | freezedetect: 1 lines match |
| `reg-fuzz-7-4` | Fuzz regressions | `hevc_1080` | 1.3266 | 0.171 | Parsed_showinfo_2: 116 lines match |
| `export-thumbnail-filter` | Export | `phone_rot90` | 1.2866 | 0.258 | thumb.png: 1 frames, min PSNR 41.7 dB, chroma 45.8 dB |
| `reg-fuzzd-7-267` | Fuzz regressions | `skiing18` | 1.2609 | 0.084 | out.png: 1 frames, min PSNR 48.5 dB, chroma 51.8 dB |
| `qa-framemd5-pix-nv12` | QA a render | `skiing18` | 1.2555 | 0.352 | md5.txt: 21 lines match |
| `export-720p-faststart` | Export | `food24` | 1.2315 | 2.322 | web.mp4: 72 frames, min PSNR 37.3 dB, chroma 43.4 dB |
| `scene-sheet-4k` | Build LLM context | `food24` | 1.2181 | 1.334 | s.png: 1 frames, min PSNR 45.6 dB, chroma 48.2 dB |
| `reg-fuzzd-7-268` | Fuzz regressions | `traffic42` | 1.1740 | 1.044 | out.mp4: 40 frames, min PSNR 37.1 dB, chroma 42.0 dB |
| `hf2-extract-jpg-4k` | Encode a render | `4k-coast13` | 1.1590 | 0.898 | frame_00001.jpg: 1 frames, min PSNR 49.2 dB, chroma 49.4 dB |
| `reg-fuzz-7-16` | Fuzz regressions | `hevc_1080` | 1.1580 | 0.748 | Parsed_showinfo_1: 618 lines match |
| `glitch-trio` | Find events | `freeze_h264` | 1.1265 | 0.178 | scdet: 0 lines match |
| `pace-fps-15` | Transitions | `wU0SakpKJDk` | 1.1247 | 3.491 | f15.mp4: 90 frames, min PSNR 35.6 dB, chroma 44.1 dB |
| `reg-fuzzd-7-56` | Fuzz regressions | `traffic42` | 1.1190 | 0.561 | out.mp4: 40 frames, min PSNR 36.5 dB, chroma 43.9 dB |
| `pace-xfade-dissolve` | Transitions | `skiing18` | 1.1078 | 2.574 | xds.mp4: 90 frames, min PSNR 33.4 dB, chroma 42.1 dB |
| `reg-fuzzC-4242-27` | Export | `h264_1080` | 1.1008 | 0.200 | out.mp4: 2 frames, min PSNR 37.5 dB, chroma 40.4 dB |
| `pace-output-r` | Transitions | `food24` | 1.0817 | 2.067 | r10.mp4: 86 frames, min PSNR 39.1 dB, chroma 41.8 dB |
| `pace-setpts-fast` | Transitions | `o95i0rBLUsI` | 1.0439 | 3.668 | fast.mp4: 152 frames, min PSNR 37.7 dB, chroma 48.5 dB |
| `qa-psnr-stats` | QA a render | `h264_1080` | 1.0391 | 0.759 | psnr.txt: identical |
| `reg-fuzz-a4242-112` | Fuzz regressions | `audio_f32` | 1.0337 | 0.032 | out.wav: 430903 samples/ch, envelope within 0.05 dB |
| `reg-fuzzC-4242-203` | Export | `traffic42` | 1.0257 | 0.889 | out.mkv: 59 frames, min PSNR 32.3 dB, chroma 44.8 dB |
| `qa-raw-pix-yuv444p` | QA a render | `h264_1080` | 1.0226 | 0.180 | o.yuv: 37324800 bytes, max diff 1, 0.9621% differ, PSNR 68.3 dB |
| `extract-flac-24bit-source` | Audio for speech-to-text | `audio_f32` | 1.0135 | 0.031 | out.flac: 192000 samples/ch, max error 1.19e-07 |
| `compose-concat-av` | Compose | `food24` | 1.0010 | 4.879 | cav.mp4: 404 frames, min PSNR 37.7 dB, chroma 41.6 dB |

## The 28 documented differences

| Case | Task | Clip | Cause (as written in the case) | Over time limit? |
|---|---|---|---|---|
| `reg-fuzz-a31337-155` | Fuzz regressions | `flamingos` | atempo on an Opus source: the decoders differ by about 1e-4, enough to move a WSOLA splice and the length | No |
| `reg-fuzz-a31337-231` | Fuzz regressions | `food24` | atempo on an Opus source: the decoders differ by about 1e-4, enough to move a WSOLA splice | No |
| `reg-fuzz-a31337-247` | Fuzz regressions | `food24` | the Opus clip's damaged packet (FFmpeg's concealment vs libopus) amplified by +6 dB of gain and boost | No |
| `reg-fuzz-a31337-284` | Fuzz regressions | `flamingos` | atempo on an Opus source: the decoders differ by about 1e-4, enough to move a WSOLA splice | No |
| `reg-fuzz-a31337-37` | Fuzz regressions | `audio_f32` | lavfi negotiates s16 for the filters before volumedetect (it takes s16 only), so FFmpeg runs the equalizer on truncated s16 samples; Retina stays in float: mean_volume one display step apart | No |
| `reg-fuzz-a31337-96` | Fuzz regressions | `audio_f32` | lavfi negotiates s16 for highpass before volumedetect (it takes s16 only): FFmpeg filters truncated s16 samples, Retina float samples: mean_volume one display step apart | No |
| `reg-fuzz-a4242-160` | Fuzz regressions | `audio_wav` | aformat inside a graph: FFmpeg moves the rate conversion upstream of rate-agnostic filters (here before adelay), Retina converts where aformat stands | No |
| `reg-fuzz-a4242-197` | Fuzz regressions | `food24` | aformat inside a graph: FFmpeg converts upstream of atempo, Retina where aformat stands (atempo then joins the sound at other places) | No |
| `reg-fuzz-a4242-235` | Fuzz regressions | `food24` | aformat inside a graph: FFmpeg converts upstream of volume and atempo, Retina where aformat stands | No |
| `reg-fuzz-a4242-24` | Fuzz regressions | `flamingos` | aformat inside a graph: FFmpeg converts upstream of asetnsamples, Retina where aformat stands | No |
| `reg-fuzz-a4242-272` | Fuzz regressions | `food24` | FFmpeg's adelay stamps its leading silence NOPTS when its input starts late (after atrim); Retina keeps the input's time | No |
| `reg-fuzz-a9001-146` | Fuzz regressions | `audio_f32` | atempo: on float input a near-tie between two correlation peaks (FFmpeg's av_tx FFT vs realfft) can move a WSOLA splice | No |
| `reg-fuzz-a9001-37` | Fuzz regressions | `h264_1080` | lavfi negotiates s16 for bass (volumedetect takes s16 only) and upmixes before it; Retina keeps float through bass: mean_volume one display step apart | No |
| `reg-fuzz-a9001-70` | Fuzz regressions | `food24` | atempo: on float input a near-tie between two correlation peaks (FFmpeg's av_tx FFT vs realfft) can move a WSOLA splice, and with it the length | No |
| `frame-rgb24-raw` | Build LLM context | `wildlife2` | pixel values in RGB: FFmpeg's default yuv->rgb path comes out about 2 levels darker than its own accurate_rnd+full_chroma_int+full_chroma_inp (40 dB apart); Retina rounds exactly and has no bias against that one (40-43 dB) | No |
| `gray-raw-from-format` | Build LLM context | `h264_1080` | gray from limited-range luma: FFmpeg scales the 4K luma and widens its range in one step, Retina in two | No |
| `rgb-raw-from-format` | Build LLM context | `h264_1080` | pixel values in RGB, as in frame-rgb24-raw: FFmpeg's default yuv->rgb path is about 2 levels darker than its own accurate one | No |
| `hf-gif-palettegen` | Encode a render | `food24` | the palette image differs in colour order (FFmpeg sorts its boxes another way); hf-gif-paletteuse compares the GIF made with it | No |
| `hf-webm-alpha-decode` | Encode a render | `food24` | 8x8 RGBA from 4:2:0 in one step: FFmpeg's default path skips every other chroma sample (34 levels from the mean of the full frame); Retina is within 24 levels of FFmpeg's full_chroma_inp result and keeps the alpha exactly | No |
| `hf2-alpha-probe-nut-yuva` | Encode a render | `food24` | the pix_fmt (yuva420p) and the alpha are FFmpeg's; Retina holds yuva420p pictures as RGBA, so the 8x8 downscale runs in RGB and the colour of this probe frame differs (HyperFrames reads only its pix_fmt) | No |
| `export-gif` | Export | `drone1` | Without palettegen, FFmpeg's GIF encoder maps to a fixed 3-3-2 palette (about 21 dB from the source on skiing18); retina picks a palette per frame (about 39 dB), so the two differ where colours are subtle | No |
| `export-size-limit` | Export | `wildlife21` | FFmpeg overshoots -fs by the frames x264 still holds when the muxer sees the size and by the packet that crossed it (94 frames, 530 kB for 300k here); retina keeps only the packets that fit under the limit, at any CPU count (the file is the limit plus the MP4 index) | No |
| `reg-fuzzC-4242-184` | Export | `flamingos` | thumbnail after scale: Retina's scaler is not bit-exact with swscale, and thumbnail's argmin over near-equal histograms then picks a neighbouring frame (with the same input frames both pick the same ones, checked on skiing18) | No |
| `reg-fuzzC-4242-263` | Export | `surf25` | CRF 28: OpenH264 and x264 at the same quality differ frame by frame; against the source retina 31.0 dB / FFmpeg 31.9 dB average, min 30.7 / 29.6 | No |
| `reg-fuzzC-4242-269` | Export | `traffic42` | 10-bit source (traffic42): FFmpeg keeps 10 bits and writes VP9 profile 2, retina's pipeline is 8-bit | No |
| `reg-fuzzC-4242-275` | Export | `surf25` | VP8 at 500k: the same libvpx, different scaled input; against the source retina 30.71 dB 105 kB, FFmpeg 30.68 dB 106 kB | No |
| `reg-fuzzC-4242-286` | Export | `wU0SakpKJDk` | low bit rate: two lossy encoders at 500k differ by more than 28 dB (x264 ultrafast against x264 veryfast: 30.0 dB min); against the source retina 30.8 dB / FFmpeg 30.6 dB average | No |
| `reg-fuzzC-777-225` | Export | `traffic42` | 10-bit source (traffic42): FFmpeg converts it to 8 bits for thumbnail with swscale, retina with its own rounding; thumbnail's argmin over near-equal histograms then picks a neighbouring frame | Yes |

## The 8 expected refusals

| Case | Task | Diagnostic excerpt (exit 69) |
|---|---|---|
| `streams-second-audio` | Audio for speech-to-text | stream #0:2, audio (aac, eng): only the first audio track of a file is read; choose it with -map 0:a:0 |
| `copy-to-mkv` | Edit | stream copy into out.mkv is not supported: Retina copies packets into .mp4, .m4a and .mov; re-encode instead |
| `streams-map-all-copy` | Edit | stream #0:2, audio (aac, spa): only the first audio track of a file is read; choose it with -map 0:a:0 |
| `subtitles-no-glyph` | Overlay | subtitles: cue 1 (from 0.000 s, "你好") has the character 你 (U+4F60), which the font Arial does not have: it would be an empty box; choose a font that has it (drawtext: fontfile= or |
| `encoder-by-name` | Encode a render | video encoder 'libx265' is not available for mp4 output (MP4: libx264, encoded with OpenH264) |
| `streams-cover` | Export | stream #0:1, cover picture (mjpeg): cover pictures are not read; leave it out with -vn (or -map 0:V -map 0:a) |
| `streams-subtitle-mkv` | Export | stream #0:2, subtitle (subrip): subtitle tracks are not written; leave them out with -sn (or -map 0:v -map 0:a) |
| `raw-ten-bits` | QA a render | the pictures are 10-bit 4:2:0, which FFmpeg writes as they are and Retina reads as 8-bit 4:2:0: add -pix_fmt yuv420p |
