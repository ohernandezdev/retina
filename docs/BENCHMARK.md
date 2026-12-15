# The agent benchmark

Does an AI agent answer questions about video better, cheaper or faster with Retina than with
FFmpeg? This page gives the protocol and the results of run r2 (2026-12-13), with the GPU.
Also on this page: [without a GPU](#results-without-a-gpu), [compatibility](#compatibility-with-ffmpeg-801)
and [speed on 4K clips](#speed-on-4k-clips).

Commit IDs in the [measurement reports](bench/) identify builds from before the
public history. They describe what was tested, not necessarily the current binary.

## Protocol

**Questions.** 45 questions about the 15 development clips of the [4K corpus](FOOTAGE.md),
each with a ground truth written before any run. Seven types:

| Type | n | Example (quoted from the question set) |
|---|---|---|
| audio | 5 | "When does the sound stop for the rest of the video?" |
| count | 5 | "How many separate shots does this video contain (count the pieces between cuts)?" |
| describe | 9 | "Which landmarks or places does this video show, in the order they first appear?" |
| edit | 6 | "Cut the shot in which white sugar is poured into the pot." (the file is checked against frame ranges) |
| glitch | 4 | "Does the picture ever go black? If so, from when to when?" |
| read | 8 | "A place name is captioned on screen. What is it?" |
| when | 8 | "When does the final wide shot of the beach with palm trees and buildings begin?" |

The agents never saw the 29 held-out clips. They are kept for the next benchmark.

**Agent.** Claude Code 2.1.341 with the model `claude-sonnet-5-5`, the same system prompt in
both arms, a 600 s limit, and the tools Bash, Read, Write, Edit, Glob and Grep. Each run starts
in a new `bwrap` sandbox with the clip, python3 with Pillow and numpy, and one tool:

- **FFmpeg arm:** FFmpeg 8 and an [FFmpeg guide](benchmark/ffmpeg-guide.md) (10,735 bytes,
  sha256 `20edff8e…`) with tested recipes for sheets, scene scores, crops and audio. No GPU
  access.
- **Retina arm:** Retina, with `ffmpeg` and `ffprobe` masked, and the [Retina guide](benchmark/retina-guide-r2.md)
  (4,082 bytes, sha256 `006c72ac…`), the `skills/retina/SKILL.md` of the commit tested.
  GPU devices are visible, and Retina's default decodes on NVDEC when the job is big enough.

**Runs.** Each question runs twice in each arm. The FFmpeg arm was run once, on 2026-12-12,
and frozen. The Retina r2 jobs ran in a shuffled order (seed 20261212), with `taskset`
pinning to 8 threads and 6 runs in parallel.

**Load correction.** The host was busy during r2 (load average 19 to 53). After every 9 Retina
runs, one FFmpeg run from a fixed list of 10 questions was run again. The median ratio of
those runs to the frozen ones (0.8534) divides every Retina / FFmpeg wall-time ratio. Without
this correction the estimate would be 3.7× faster instead of 3.1× faster.
For the cathedral question, 80.365 s divided by 0.8534 gives 94 s to the nearest second,
against 315 s for FFmpeg (99,596 vs 142,057 tokens, rounded means of two runs).

**Scoring.** A blind scorer compares each answer with the ground truth; edits are
checked on the output file. "Original labels" is the scorer's verdict. "Corrected labels"
applies label corrections found after the frozen run, when the frames showed that the original
truth was wrong (for example, a jump cut that the label missed). Both are reported.

**Statistics.** 95 % bootstrap intervals over questions: 10,000 resamples of the 45
per-question means (2 runs each). The token ratio is Σ Retina / Σ FFmpeg over the resampled
questions; the wall ratio is the same, divided by the load correction.

## Results with a GPU

Retina `e6b224a`, against CPU-only FFmpeg. The median times are unadjusted;
the speed comparison uses **total time corrected for load**, not the medians.
[GPU report and 95% intervals](bench/agentbench-gpu-r2.md).

<!-- table: gpu -->
| All 45 questions | Retina | FFmpeg | Retina vs FFmpeg |
| --- | --- | --- | --- |
| Accuracy, corrected labels | 97.8% | 95.6% | No clear difference |
| Accuracy, original labels | 91.1% | 83.3% | +7.8 pp |
| Tokens, total | 4.75 M | 6.93 M | 31.5% fewer tokens |
| Tokens, median per run | 50.9 k | 64.7 k |  |
| Wall time, median per run | 16.0 s | 59.7 s | 3.1× faster in total |
| Timeouts | 0 / 90 | 0 / 90 |  |
| Turns, median | 5 | 5 |  |
| Cost at list price | $3.25 | $4.69 | 31% cheaper |
<!-- end table -->

By question type, original scores in parentheses. The groups are small and
these are point estimates, not tests of significance.

<!-- table: types -->
| Type (questions) | Retina accuracy | FFmpeg accuracy | Retina tokens | Retina speed |
| --- | --- | --- | --- | --- |
| audio (5) | 100.0% (100.0%) | 80.0% (80.0%) | 28% fewer tokens | about the same |
| count (5) | 90.0% (80.0%) | 100.0% (80.0%) | 22% fewer tokens | 1.8× faster |
| describe (9) | 100.0% (88.9%) | 100.0% (88.9%) | 22% fewer tokens | 3.1× faster |
| edit (6) | 100.0% (100.0%) | 100.0% (100.0%) | 32% fewer tokens | 4.0× faster |
| glitch (4) | 100.0% (100.0%) | 100.0% (100.0%) | 14% fewer tokens | 2.8× faster |
| read (8) | 100.0% (81.2%) | 100.0% (62.5%) | 46% fewer tokens | 4.4× faster |
| when (8) | 93.8% (93.8%) | 87.5% (81.2%) | 31% fewer tokens | 3.4× faster |
<!-- end table -->

[Every question](benchmark/agent-r2-questions.md) · [Full results](benchmark/agent-r2-results.json)

## Results without a GPU

Retina `ff49968`, 2026-12-14, built without hardware decoding, with no GPU
devices in the sandbox. Same FFmpeg runs. Median time is 53.6 s after correction.
[CPU report and 95% intervals](bench/agentbench-cpu.md) · [Data](benchmark/agent-cpu-summary.json)

<!-- table: cpu -->
| All 45 questions | Retina | FFmpeg | Retina vs FFmpeg |
| --- | --- | --- | --- |
| Accuracy, corrected labels | 95.6% | 95.6% | No clear difference |
| Accuracy, original labels | 85.6% | 83.3% | No clear difference |
| Tokens, total | 5.14 M | 6.93 M | 25.8% fewer tokens |
| Tokens, median per run | 53.4 k | 64.7 k |  |
| Wall time, median per run | 50.0 s | 59.7 s | No clear difference |
| Timeouts | 0 / 90 | 0 / 90 |  |
| Turns, median | 5 | 5 |  |
| Cost at list price | $3.42 | $4.69 | 27% cheaper |
<!-- end table -->

**The CPU-only run did not establish a speedup.** Total time was estimated to be
13% shorter, but the 95% interval ranges from 29% shorter to **6% longer**,
or from 36% shorter to **24% longer** including uncertainty in the correction.
Host load ranged from 10 to 75 (median 41). The GPU setup was 2.7× faster than
the CPU setup; the guides and builds also differed. Neither run showed a clear difference in accuracy on corrected
labels. On the 11 preview questions both scored 95.5% against FFmpeg's 100%.

## How to read it

- **No clear difference in accuracy.** The interval of the difference on corrected labels includes 0.
  On original labels Retina is ahead (+7.8 pp [+2.2, +15.6]), but part of that gap is label
  noise that the correction removes.
- **Tokens and wall time are clear gains** in this setup: 31 % fewer tokens (rounded
  down in the headline) and about a third of the time.
- **Where FFmpeg is ahead.** Retina failed 2 of 90 runs on corrected labels. `duck_when_strand`
  r1 found a later head-raise and missed the first one (the FFmpeg arm fails this question
  in both runs). `surf25_count_shots` r1 answered 7 shots against a corrected label of 6; the
  frames show a seventh one-frame jump cut, so this label is not reliable. Without that
  question: 98.9 % against 95.5 % (+3.4 pp [0, +9.1], a tie). On the 11 preview questions Retina
  scores 95.5 % against FFmpeg's 100 % (−4.5 pp [−13.6, 0], a statistical tie), and on `count` questions 90%
  against 100%. Retina used more tokens than FFmpeg on 3 questions (`food24_count_ingredients`,
  `surf15_audio` and `seg_read_title`) and took longer on 6 (load-corrected:
  `t42_count_shots`, `surf15_audio`, `fl_audio`, `seg_read_title`,
  `t42_audio_stop`, `kang_glitch`; [individual measurements](benchmark/agent-r2-questions.md)). The run report puts most of these down to model
  latency in runs of 6 to 12 s; one `t42_count_shots` run took 168.7 s, which the report traces
  to API or model latency (the same `scdet` command takes 6 to 7 s).
- **Tuning bias.** The Retina guide's recipes were written after reading failures on 11 of
  these questions (the "preview" set) and 5 more in an earlier full run. Two of those 5 are
  among the other 34, so the 34 are less tuned, not untouched. On them: 98.5 % [95.6, 100]
  against 94.1 % (+4.4 pp [0, +11.8], a tie), 27% fewer tokens and 3.1× faster
  ([intervals](bench/agentbench-gpu-r2.md)). The FFmpeg guide was written and tested before the frozen run, and was not
  tuned afterwards.
- **The GPU.** The Retina arm decoded on NVDEC in 76 of 90 runs. The FFmpeg arm had no GPU.
  The CPU-only comparison suggests about 80 % of the wall-time gain came from
  NVDEC ([README](../README.md#the-agent-benchmark), [report](bench/agentbench-cpu.md)).
- **Two runs per question.** The intervals are over questions, not over runs.

## What you can reproduce

The footage is public and pinned by SHA-256 ([FOOTAGE.md](FOOTAGE.md)). The guides, the
results and the per-question table are in [`docs/benchmark/`](benchmark/). The two guides are copied
byte for byte from the run, so their sha256 still match. The Retina guide's description says
"no FFmpeg inside": the binary does not link or call FFmpeg. The binary of the run is older than
the reimplementation of some filters ([licensing](LICENSING.md)).

**Not included:** the agent harness, scoring scripts and answer key. The published data
allow the results to be checked, but not the full experiment to be rerun.

## Compatibility with FFmpeg 8.0.1

The recorded run on 2026-12-15 had no unmatched cases. A match means within the case's tolerance: often identical
text, or an error bound on pictures and sound. Picture comparisons check frame
counts and pixels, **not timestamps**. Documented differences have a measured
cause and a separate limit. A refusal means Retina named the unsupported feature,
returned 69 and left no output, not that the output matched.

<!-- table: compat -->
| Task | Cases | Same output as FFmpeg | Speed |
| --- | --- | --- | --- |
| Understand a video | 24 | 24 | 8.5× faster |
| Find events | 10 | 10 | 1.2× faster |
| Build LLM context | 31 | 28 of 31, 3 documented | 1.7× faster |
| Audio for speech-to-text | 21 | 20 of 21, 1 refused | 3.5× faster |
| Measure audio | 20 | 20 | 3.9× faster |
| Edit | 35 | 33 of 35, 2 refused | 6.8× faster |
| Change the aspect | 17 | 17 | 1.9× faster |
| Overlay | 22 | 21 of 22, 1 refused | 4.6× faster |
| Encode a render | 41 | 37 of 41, 3 documented, 1 refused | 1.9× faster |
| Compose | 17 | 17 | 1.6× faster |
| Transitions | 26 | 26 | 1.8× faster |
| Normalise and mix | 36 | 36 | 3.3× faster |
| Export | 44 | 34 of 44, 8 documented, 2 refused | 1.2× faster |
| QA a render | 18 | 17 of 18, 1 refused | 1.4× faster |
| **All tasks** | 362 | 340 of 362, 14 documented, 8 refused | 2.9× faster |

[FFmpeg was faster in 29 matching task cases](bench/compat-fast.md#matching-cases-where-ffmpeg-was-faster).
<!-- end table -->

The [full report](bench/compat-fast.md) also covers 53 separate fuzz regressions;
the task total includes 16 regressions in Export. The [earlier measurement](bench/compat-previous.md)
records all 379 previous cases, including losses. Speed is the median across matching
cases of Retina's time relative to FFmpeg, using the faster run for commands timed
twice, on a shared PC with four CPUs per job ([individual times](benchmark/compat-times.csv)).

The current fast suite pins VP8 realtime speed with `-cpu-used -8` in
`reg-fuzzC-4242-275`. Positive 8 in the recorded run let speed vary with elapsed time,
so even runs of the same tool could differ. The case now checks identical decoded pictures
on two runs of each tool and compares both tools at the full 26 dB floor. The archived
results above retain the original settings.

Separately, `framemd5` timestamps, sizes and hashes agreed on all 20 comparisons:
one 6 s 4K clip each of H.264, HEVC, VP8, VP9 and AV1 at 1, 4, 8 and 16 threads,
converting 10-bit AV1 to 8 bits without dither ([method](bench/speed-final.md#framemd5-against-ffmpeg)).

## Speed on 4K clips

FFmpeg used the CPU throughout. Retina used `-hwaccel none` or the default
`auto` on a Ryzen 7 9800X3D (8 cores, 16 threads) with an RTX 5080. Median of
5 interleaved runs; load 3.4 to 4.0. [Method and ranges](bench/speed-final.md).
H.264 and HEVC: 60 s of `aerial-alps2`; VP8 and VP9: 30 s of `drone-spain18` and
`4k-coast13` respectively; 10-bit AV1: 22 s of `traffic42`. The first two sources
from the held-out set (`aerial-alps2`, `drone-spain18`) are **not held out for
speed**; neither was used for agent or compatibility runs. A sheet has 16 tiles.

<!-- table: linux -->
| Threads | 4K job | Retina CPU vs FFmpeg | Retina default vs FFmpeg |
| --- | --- | --- | --- |
| 8 | H.264 full decode | about the same | 1.4× faster |
| 8 | H.264 sheet | 1.7× faster | 2.5× faster |
| 8 | H.264 `scdet` | 1.1× faster | 1.9× faster |
| 8 | H.264 `blackdetect` | 1.1× faster | 1.9× faster |
| 8 | HEVC full decode | about the same | 1.9× faster |
| 8 | HEVC sheet | 2.0× faster | 3.6× faster |
| 8 | HEVC `scdet` | 1.2× faster | 2.6× faster |
| 8 | HEVC `blackdetect` | 1.2× faster | 2.6× faster |
| 8 | VP8 full decode | 1.1× faster | about the same |
| 8 | VP8 sheet | 1.3× faster | 1.4× faster |
| 8 | VP8 `scdet` | about the same | about the same |
| 8 | VP8 `blackdetect` | 1.1× faster | 1.1× faster |
| 8 | VP9 full decode | 2.6× faster | 2.6× faster |
| 8 | VP9 sheet | 2.9× faster | 2.9× faster |
| 8 | VP9 `scdet` | 2.3× faster | 2.3× faster |
| 8 | VP9 `blackdetect` | 2.3× faster | 2.3× faster |
| 8 | AV1 10-bit full decode | 1.1× faster | about the same |
| 8 | AV1 10-bit sheet | 1.5× faster | 3.8× faster |
| 8 | AV1 10-bit `scdet` | about the same | 1.5× faster |
| 8 | AV1 10-bit `blackdetect` | about the same | 1.5× faster |
| 16 | H.264 full decode | about the same | about the same |
| 16 | H.264 `scdet` | 1.3× faster | 1.6× faster |
| 16 | HEVC full decode | **18% slower** | 1.3× faster |
| 16 | HEVC `scdet` | 1.1× faster | 2.1× faster |
| 16 | VP8 full decode | about the same | about the same |
| 16 | VP8 `scdet` | 1.4× faster | 1.4× faster |
| 16 | VP9 full decode | 2.7× faster | 2.7× faster |
| 16 | VP9 `scdet` | 2.4× faster | 2.4× faster |
| 16 | AV1 10-bit full decode | 1.1× faster | 1.1× faster |
| 16 | AV1 10-bit `scdet` | 1.1× faster | 1.6× faster |
<!-- end table -->

<details><summary>Wall times in seconds</summary>

<!-- table: seconds -->
| Threads | 4K job | FFmpeg | Retina CPU | Retina default |
| --- | --- | --- | --- | --- |
| 8 | H.264 full decode | 4.87 | 4.79 | 3.55 |
| 8 | H.264 sheet | 0.89 | 0.52 | 0.36 |
| 8 | H.264 `scdet` | 5.23 | 4.94 | 2.70 |
| 8 | H.264 `blackdetect` | 5.24 | 4.94 | 2.71 |
| 8 | HEVC full decode | 5.98 | 5.90 | 3.13 |
| 8 | HEVC sheet | 1.05 | 0.53 | 0.29 |
| 8 | HEVC `scdet` | 6.36 | 5.40 | 2.41 |
| 8 | HEVC `blackdetect` | 6.33 | 5.41 | 2.39 |
| 8 | VP8 full decode | 1.43 | 1.35 | 1.37 |
| 8 | VP8 sheet | 0.44 | 0.33 | 0.33 |
| 8 | VP8 `scdet` | 1.66 | 1.60 | 1.58 |
| 8 | VP8 `blackdetect` | 1.65 | 1.54 | 1.56 |
| 8 | VP9 full decode | 4.39 | 1.68 | 1.70 |
| 8 | VP9 sheet | 1.45 | 0.50 | 0.50 |
| 8 | VP9 `scdet` | 4.54 | 2.00 | 2.01 |
| 8 | VP9 `blackdetect` | 4.52 | 1.96 | 1.94 |
| 8 | AV1 10-bit full decode | 4.69 | 4.44 | 4.47 |
| 8 | AV1 10-bit sheet | 3.10 | 2.07 | 0.83 |
| 8 | AV1 10-bit `scdet` | 5.05 | 4.92 | 3.48 |
| 8 | AV1 10-bit `blackdetect` | 5.25 | 5.00 | 3.42 |
| 16 | H.264 full decode | 3.39 | 3.43 | 3.35 |
| 16 | H.264 `scdet` | 4.47 | 3.54 | 2.71 |
| 16 | HEVC full decode | 3.89 | 4.57 | 3.09 |
| 16 | HEVC `scdet` | 4.98 | 4.57 | 2.42 |
| 16 | VP8 full decode | 1.01 | 1.06 | 1.02 |
| 16 | VP8 `scdet` | 1.74 | 1.23 | 1.23 |
| 16 | VP9 full decode | 4.49 | 1.64 | 1.65 |
| 16 | VP9 `scdet` | 4.68 | 1.99 | 1.99 |
| 16 | AV1 10-bit full decode | 4.66 | 4.14 | 4.06 |
| 16 | AV1 10-bit `scdet` | 5.36 | 4.70 | 3.43 |
<!-- end table -->

</details>

At 8 threads Retina took no longer on these rows. At 16, FFmpeg gained more on
HEVC decoding (5.98 to 3.89 s against Retina's 5.90 to 4.57 s). H.264 and VP8
CPU decoding also took 1% and 5% longer, within the 5% band called “about the same”.
Sheets can skip groups of frames; [decoder selection](REFERENCE.md#gpu-decoding)
depends on the codec, job and thread count.

### Apple M2 Pro

CPU only, 6 s 4K excerpts, 8 threads, median of 3 interleaved runs at load
6 to 11. [Mac report](bench/macos-arm.md#2-arm-cpu-speed) ·
[Unrounded medians](benchmark/apple-medians.csv).

<!-- table: apple -->
| M2 Pro CPU | Decode | Sheet | `scdet` | `blackdetect` |
| --- | --- | --- | --- | --- |
| H.264 | 1.1× faster | 1.8× faster | about the same | about the same |
| HEVC | **31% slower** | 1.6× faster | **33% slower** | **34% slower** |
| VP9 | 2.2× faster | 2.5× faster | 1.5× faster | 1.5× faster |
| AV1 10-bit | **35% slower** | 1.2× faster | **57% slower** | **55% slower** |
| VP8 | 1.1× faster | 1.5× faster | **10% slower** | **5% slower** |
<!-- end table -->

FFmpeg also finished the H.264 `scdet` scan slightly sooner (Retina took 4%
longer). VP8 `blackdetect` was just outside the 5% band. HEVC required 5.6 CPU seconds against
3.4; libhevc used NEON but did more work per frame. AV1 uses rav1d here,
not Linux x86-64's dav1d. Its scans scale 10-bit pictures from 16-bit samples.
With VideoToolbox on both sides, 4K decoding took 0.39 s vs 1.97 s (H.264),
0.36 s vs 1.61 s (HEVC) and 1.06 s vs 1.87 s (VP9). Retina matched its CPU
decoders on these tests.

### Other limits and losses

- **Scene sheets.** `select='gt(scene\,0.3)'` on CPU was **12–36% slower** on
  5 of 14 development clips: `flamingos`, `iceland`, `food24`, `skiing18` and
  `traffic42` ([results](bench/speed-final.md#the-agent-scene-sheet-on-the-development-clips-14-of-15-clips-timed)).
- **Memory.** Full AV1 decoding used **77% more memory** at 8 threads and
  **53% more** with threads unset (whole-tree PSS). The built-in dav1d holds
  8 frames. Other codecs ranged from 55% less memory to **8% more**; all stayed
  below twice FFmpeg's memory ([measurements](bench/speed-final.md#peak-memory-whole-process-tree-pss)).
- **Encoding.** OpenH264 scored 44.1 dB vs x264's 45.8 dB at low bit rates.
  `-preset` selects one of three speeds; `-tune` and most `-x264-params` do
  not apply. VP9 with alpha took 27.0 s vs 23.7 s to encode ([HyperFrames](bench/hyperframes.md)).
- **Hardware decoding.** In [earlier tests](bench/hwdec.md#speed-fps-per-codec-and-backend),
  FFmpeg had higher throughput with VA-API for H.264, HEVC and VP9 on the AMD
  iGPU and with CUDA for VP9. NVDEC on Windows and AV1 on Apple hardware
  were not tested. D3D11VA is not implemented.
- **Filters.** 79 of 108 [reference vectors](LICENSING.md) were byte-identical.
  `xfade` chroma differs (FFmpeg uses 4:4:4), `loudnorm` and `sidechaincompress`
  differed by up to 1 LSB, and a fade to white scored 48 dB. RGB differs by
  about two levels from FFmpeg's default conversion, closer to `accurate_rnd`.
- **Formats.** See [stream selection](REFERENCE.md#streams), [copy limits](REFERENCE.md#stream-copy)
  and [text shaping](REFERENCE.md#text-and-fonts). No AV1 or MP3 encoding.
  NUT output is video only. Alpha decoding is CPU only; rotation or resizing
  loses alpha. `cropdetect mode=mvedges` is refused. `-noaccurate_seek` still seeks accurately.

### Long videos

On a 49 min 720p AV1 video made from development clips, the `select` and
`tile=4x4` overview took 0.8 s. `retina analyze` made four 16-tile sheets
from key frames only in 2.7 s. It took 3.0 s for a 33 min 4K VP9 file
(one clip repeated seven times). Medians of three with `auto`, 16 threads,
load 6 to 10. A full decode delivered all 73,832 frames, including with a
slow consumer that previously lost frames after 30 s ([details](bench/long-video.md)).

## Run the examples and comparisons

1. [Fetch the footage](FOOTAGE.md) (SHA-256 pinned). The 15 development clips
   (`selection=dev`) are enough for the examples and the compatibility suite.
2. Build: `cargo build --release --bin retina`.
3. Run the examples: `python3 scripts/doc_commands.py --footage DIR --retina target/release/retina`
   runs the media commands (requires `jq`) of the [README](../README.md) (the `retina ...` lines of its `sh` blocks), of the
   [case studies](CASE_STUDIES.md) and of the [examples](../examples/README.md). It fails if
   a command fails or if an expected line is missing from its output. The installer blocks are
   checked separately by the CI jobs.
4. Compare with FFmpeg 8: `scripts/compat.sh` runs the compatibility suite. It needs Python 3.11
   or newer with NumPy and Pillow (`python3 -m pip install -r tests/compat/requirements.txt`) and
   FFmpeg's own `ffmpeg` and `ffprobe` on `PATH`. If you linked those names to Retina
   ([installation guide](INSTALL.md)), put the real ones first for this command:
   `PATH=/usr/bin:$PATH scripts/compat.sh` (with the directory of your FFmpeg). Both scripts read
   `-version` and stop if the reference is Retina
   (`python3 tests/compat/compat.py --help` for the options). It fails on unexplained output differences;
   slow cases are listed, and fail only with `--timing-gate`. Steps 3 to 5 run every command
   under a memory limit (8 GiB for all that run at once; `RETINA_TEST_MEMORY=4G` changes it) and
   a time limit, on Linux and macOS without systemd or root; Windows has only the time limit.
   A command that reaches a limit is an error, never a pass. Detached children can escape monitoring.
5. Time it: `scripts/speed_clips.sh CORPUS_DIR CLIPS_DIR` makes the speed clips from the
   footage (two of them need `selection=held-out`), then
   `scripts/speed.py --clips-dir CLIPS_DIR --corpus CORPUS_DIR --threads 8 --runs 5` runs the
   speed rows above with both Retina arms (`-hwaccel none` and the default). FFmpeg 8 on `PATH`;
   re-encoded H.264 and HEVC clips differ slightly from the measured ones. It needs no Python
   packages, and the same real FFmpeg as step 4.

Run `python3 scripts/benchmark_tables.py` to regenerate this page's tables and the
README compatibility result. `python3 scripts/test_scripts.py Benchmark` checks
both against the published data.
