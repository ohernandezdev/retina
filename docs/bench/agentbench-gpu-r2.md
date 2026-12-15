# Agent benchmark r2: Retina with a GPU, 45 questions × 2, against CPU-only FFmpeg

Run 2026-12-13, 04:51–05:04 CET: 90 Retina runs and 10 interleaved FFmpeg calibration runs, on
`e6b224a`. The FFmpeg arm is the frozen 2026-12-12 run. "prev" is the earlier full
run on 2026-12-13 (guide `ec71561`, binary `b72cc5d`).

## Verdict

The corrected labels show **no clear difference in accuracy** (Retina 97.8 %, FFmpeg 95.6 %).
The point estimate favours Retina, but the confidence interval of the difference includes 0.

Retina also uses **31 % fewer tokens** than FFmpeg and has a median wall time of 16 s against 60 s.

| All 45 questions | r2 | prev | FFmpeg (frozen) | r2 − FFmpeg (95 % CI) |
|---|---|---|---|---|
| Accuracy, corrected labels | **97.8 %** [94.4, 100] | 92.2 % [85.6, 97.8] | 95.6 % [88.9, 100] | **+2.2 pp** [−2.2, +7.8] |
| Accuracy, frozen labels (raw scorer) | 91.1 % | 86.7 % | 83.3 % | +7.8 pp [+2.2, +15.6] |
| Tokens, total | **4.75 M** | 5.75 M | 6.93 M | ratio **0.685** [0.58, 0.77] (prev 0.83) |
| Tokens, median per run | 50.9 k | 50.5 k | 64.7 k | |
| Wall time, median per run | **16.0 s** | 17.1 s | 59.7 s | calibrated ratio **0.32** [0.27, 0.40] (prev 0.44) |
| Timeouts | 0 / 90 | 0 / 90 | 0 / 90 | |
| Turns, median (total) | 5 (525) | 5 (613) | 5 | |
| Tool calls, median (total) | 4 (418) | 4 (517) | 4 | |
| Cost at list price | $3.25 | $3.60 | $4.69 | |

**Failed runs.** Of the 90 r2 runs, 2 fail on corrected labels:
- `duck_when_strand` r1. FFmpeg fails this question 0/2.
- `surf25_count_shots` r1, which answered 7 shots. The frames support a count of 7 (§5).

If `surf25_count_shots` is excluded as an unreliable label, the 44 remaining questions give 98.9 % against 95.5 %
(+3.4 pp [0, +9.1]).

**The 11 preview questions against the other 34.** The recipes were written after seeing the preview questions,
so the other 34 are the less-tuned subset. They hold the gain:

| | n | Acc. corrected r2 / prev / FFmpeg | r2 − FFmpeg (95 % CI) | Acc. frozen r2 / FFmpeg | Token ratio r2 (prev) | Median tokens r2 / FFmpeg | Cal. wall ratio r2 (prev) |
|---|---|---|---|---|---|---|---|
| Preview 11 | 11 | 95.5 % / 100 % / 100 % | −4.5 pp [−13.6, 0] | 81.8 % / 72.7 % | 0.58 [0.38, 0.84] (0.82) | 54.3 k / 66.0 k | 0.32 [0.20, 0.56] (0.41) |
| **Other 34 (less tuned)** | 34 | **98.5 % [95.6, 100] / 89.7 % / 94.1 %** | **+4.4 pp** [0, +11.8] | 94.1 % / 86.8 % | **0.73** [0.68, 0.78] (0.84) | 45.1 k / 64.7 k | **0.32** [0.27, 0.40] (0.46) |

The preview subset's only loss is the `surf25_count_shots` run that answered 7 (§5).

How the intervals are computed:
- Bootstrap over questions, 10,000 resamples, on per-question means of 2 reps.
- The token ratio is Σ r2 / Σ FFmpeg over the resampled questions.
- The wall ratio is the same, divided by this run's calibration factor (§2). The previous run's ratios use its own
  factor, 0.61.

## 1. What changed since the previous run

### Code compared with `88716fe`

1. **The file's `start_time` is FFmpeg's** (`ff/probe.rs` `file_start_s`, used by `ff/input.rs`).
   - What FFmpeg does: it takes the earliest track start. A Matroska Opus track starts its pre-skip before its first
     block (FFmpeg subtracts CodecDelay, rounded to the millisecond).
   - What Retina did: it took the first presented audio sample, at +13.5 ms.
   - Effect: on every YouTube-style WebM with Opus, Retina's timestamps were 7–14 ms off FFmpeg's. With an input
     `-ss` that lands just after a frame's start, Retina picked the next frame.
   - Measured on food24: the first video pts is now 0.014 and the first audio pts 0.007, both equal to FFmpeg.
2. **Input `-t`/`-to` count from the first frame kept.** FFmpeg's input trim uses a duration; Retina had used
   `from + t` on the file's timeline.
3. **Output `-ss`/`-t`/`-to` follow FFmpeg's pipeline:**
   - a trim with `start` and a duration from the first frame kept;
   - then the encoder's recording-time check (`check_recording_time`) on its 1/rate ticks.
   Retina used to apply the check only to `-t`, and only for MP4.
4. **The frame sync subtracts output `-ss` at fine resolution,** not rounded to whole ticks.
5. **Numbered image sequences use FFmpeg's CFR frame sync.** With `-copyts` they use VSCFR, which does not repeat
   frames to fill the gap before the first frame. Single images (grabs, sheets, `-update`) skip the frame sync. They
   keep the decode plan, so a 4K grab stays at 0.5 s; a first version without this exception took 0.85 s.
6. **`metadata` and `ametadata` with `file=-` write to standard output.** They used to write nothing.

**Comparison with FFmpeg:**
- **Seek matrix.** The comparison runs FFmpeg and Retina on lossless synthetic clips where frame n is grey 4n,
  and identifies every output frame.
  - It covers 10 seek paths (input `-ss -t`, input `-ss -to`, output `-ss -t`, output `-ss -to`, input `-ss` with
    output `-t`, input `-to`, output `-to`, `-copyts` both ways, `-noaccurate_seek`) and 3 outputs (MP4, MKV, PNG
    sequence).
  - Each path runs at 9 sub-frame offsets on 3 clips: video only starting at 7 ms; Opus starting 7 ms before the
    video; a 12-frame GOP.
  - **Before: 95 / 109 / 95 mismatching cells.** After: 27 per clip, all `-noaccurate_seek` (below).
- **Ten compatibility cases:** `seek-*` ×8, `metadata-print-stdout`, `ametadata-print-stdout`.
  - 9 of 10 fail on 88716fe. `seek-copyts-in-ss-to-png` already passed and guards the VSCFR change.
  - All 10 pass on e6b224a.
  - The setup builds the clips with FFmpeg in both arms. A frame off by one is about 35 dB, against a tolerance of
    60 dB (45 dB for PNG).
- **Known difference: `-noaccurate_seek`.** Retina keeps seeking accurately. FFmpeg starts at the
  previous key frame and then drops the frames with negative timestamps. No agent used it in 270 transcripts.

**Limits of the build.** The fast suite on this build had 306 cases (252 PASS, 23 DEVIATION,
28 SLOW, 2 MISMATCH, 1 UNSUPPORTED; geometric-mean speed ratio 0.34, load 20–50).
`edit-replace-audio-shortest` (`-shortest`) and `export-size-limit` (`-fs`) also failed on
`88716fe`, as did the `-fs` PNG sequence test. The slow cases were also slow on that
build. The later build `d774171` addressed those errors but subtracted output `-ss`
twice: `retina -i X -ss 1 -t 2 out.mp4` gave 25 frames rather than FFmpeg's 48. Build
`052a2c9` removed the second subtraction and matched the seek matrix of `e6b224a`.
The seek and frame comparisons, `edit-output-ss-t`, `edit-replace-audio-shortest`
and `edit-ss-to-copy` passed. The r2 measurements do not include these later changes.

### SKILL.md (4,082 bytes, sha `006c72ac…`)

| Recipe | Runs in r2 that used it |
|---|---|
| A per-shot sheet (`select='eq(n\,0)+gt(scene\,0.1)'`) for "which or the first shot shows X" | 15 / 90 |
| Exact cut times from `scdet` with `-copyts` and `metadata=print:key=lavfi.scd.time:file=-` | 18 / 90 |
| Fine sheets with `drawtext` before `fps`, and "if the last tile still shows the old state, move later" | 20 / 90 |
| Text crops in fractions of the frame (`crop=iw*0.4:…`) | 13 / 90 (prev 4) |
| `-y` on every command that writes a file | "Overwrite?" failures: 0 / 90 (prev 10) |

The recipes are general: they contain no clip names, times or answers. The YAVG recipe now pipes `file=-` into
awk.

## 2. Calibration

| question | FFmpeg wall now (s) | frozen FFmpeg mean (s) | ratio | correct |
|---|---|---|---|---|
| coast_edit_last | 302.6 | 282.5 | 1.07 | **no** (a wrong cut) |
| food24_audio_tail | 10.5 | 12.3 | 0.85 | yes |
| o95_when_last | 350.4 | 267.2 | 1.31 | yes |
| tr_when_loco | 39.5 | 57.5 | 0.69 | yes |
| fl_describe | 17.6 | 21.0 | 0.84 | yes |
| ski_count_cuts | 96.7 | 113.2 | 0.85 | yes |
| surf15_read_music | 89.3 | 157.6 | 0.57 | yes |
| t42_read_sign | 18.3 | 29.7 | 0.62 | yes |
| d1_describe | 94.7 | 66.1 | 1.43 | yes |
| seg_white | 177.8 | 91.1 | 1.95 | yes |

- The **calibration factor is 0.85**, against 0.61 in the previous run.
- Load average during r2 was 19–53, median 40, including concurrent builds and other jobs.
- The interleaved FFmpeg runs carry that load, and every calibrated ratio is divided by 0.85.
- The raw r2/FFmpeg wall ratio is 0.27. The calibrated 0.32 is therefore conservative.
- The calibration accuracy (9/10) does not enter any accuracy figure.

## 3. Per type

| type | n | r2 acc [frozen labels] | prev acc | FFmpeg acc [frozen labels] | tokens r2/F | tokens prev/F | wall r2/F (cal.) | wall prev/F (cal.) |
|---|---|---|---|---|---|---|---|---|
| audio | 5 | 1.00 [1.00] | 1.00 | 0.80 [0.80] | 0.72 | 0.74 | 0.99 | 1.32 |
| count | 5 | 0.90 [0.80] | 1.00 | 1.00 [0.80] | 0.78 | 0.75 | 0.56 | 0.43 |
| describe | 9 | 1.00 [0.89] | 0.94 | 1.00 [0.89] | 0.78 | 0.75 | 0.33 | 0.68 |
| edit | 6 | 1.00 [1.00] | 0.83 | 1.00 [1.00] | 0.68 | 0.87 | 0.25 | 0.35 |
| glitch | 4 | 1.00 [1.00] | 1.00 | 1.00 [1.00] | 0.86 | 0.95 | 0.35 | 0.42 |
| read | 8 | 1.00 [0.81] | 1.00 | 1.00 [0.62] | 0.54 | 0.95 | 0.23 | 0.69 |
| when | 8 | 0.94 [0.94] | 0.75 | 0.88 [0.81] | 0.69 | 0.75 | 0.29 | 0.24 |

## 4. Per question

`*` = one of the 11 preview questions. Accuracy is the mean over 2 reps on corrected labels; prev = the previous Retina run (2026-12-13, guide ec71561). Ratios are Retina / frozen FFmpeg; the calibrated wall ratio is the raw one divided by the r2 calibration factor (0.85); in the per-type table the previous run wall ratio uses its own factor (0.61). Decode = what each rep's `retina` processes used (`-` = no `retina` process ran long enough to sample). **Bold** marks where FFmpeg is ahead.

| question | type | acc r2 | acc prev | acc FFmpeg | tokens r2 | tokens prev | tokens FFmpeg | tok ratio r2 | wall r2 s | wall prev s | wall FFmpeg s | wall ratio raw | wall ratio (cal.) | turns r2/FFmpeg | decode |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| fl_audio | audio | 1.0 | 1.0 | 1.0 | 51k | 51k | 63k | 0.81 | 9 | 8 | 8 | 1.17 | **1.37** | 5/5 | -/- |
| food24_audio_tail | audio | 1.0 | 1.0 | 1.0 | 29k | 29k | 62k | 0.47 | 5 | 5 | 12 | 0.43 | 0.51 | 3/5 | -/- |
| ice_audio | audio | 1.0 | 1.0 | 1.0 | 30k | 30k | 50k | 0.60 | 6 | 7 | 9 | 0.67 | 0.79 | 3/4 | cpu/cpu |
| surf15_audio | audio | 1.0 | 1.0 | 0.0 | 44k | 49k | 44k | **1.01** | 12 | 10 | 10 | 1.21 | **1.42** | 4/3 | cpu/cpu |
| t42_audio_stop | audio | 1.0 | 1.0 | 1.0 | 40k | 40k | 50k | 0.80 | 6 | 7 | 7 | 0.93 | **1.09** | 4/4 | -/- |
| fl_count | count | 1.0 | 1.0 | 1.0 | 31k | 45k | 49k | 0.62 | 8 | 10 | 13 | 0.58 | 0.68 | 4/4 | -/- |
| food24_count_ingredients | count | 1.0 | 1.0 | 1.0 | 64k | 41k | 53k | **1.22** | 29 | 11 | 48 | 0.61 | 0.72 | 7/5 | nvdec/nvdec |
| ski_count_cuts | count | 1.0 | 1.0 | 1.0 | 52k | 52k | 91k | 0.57 | 30 | 22 | 113 | 0.27 | 0.31 | 6/8 | nvdec/nvdec |
| surf25_count_shots* | count | **0.5** | 1.0 | 1.0 | 53k | 53k | 72k | 0.74 | 52 | 52 | 207 | 0.25 | 0.30 | 6/6 | nvdec/nvdec |
| t42_count_shots* | count | 1.0 | 1.0 | 1.0 | 45k | 46k | 50k | 0.90 | 94 | 23 | 66 | 1.42 | **1.67** | 4/4 | nvdec/nvdec |
| coast_describe | describe | 1.0 | 1.0 | 1.0 | 43k | 43k | 59k | 0.72 | 14 | 14 | 85 | 0.17 | 0.19 | 4/5 | nvdec/nvdec |
| d1_describe* | describe | 1.0 | 1.0 | 1.0 | 42k | 42k | 46k | 0.93 | 19 | 17 | 66 | 0.29 | 0.34 | 5/4 | nvdec/nvdec |
| fl_describe | describe | 1.0 | 1.0 | 1.0 | 42k | 37k | 45k | 0.94 | 12 | 12 | 21 | 0.58 | 0.68 | 4/4 | nvdec/nvdec |
| ice_describe | describe | 1.0 | 1.0 | 1.0 | 48k | 49k | 52k | 0.92 | 12 | 13 | 23 | 0.53 | 0.63 | 6/5 | nvdec/nvdec |
| kang_describe | describe | 1.0 | 0.5 | 1.0 | 42k | 43k | 70k | 0.61 | 14 | 14 | 42 | 0.33 | 0.39 | 4/6 | nvdec/nvdec |
| seg_describe | describe | 1.0 | 1.0 | 1.0 | 42k | 42k | 53k | 0.80 | 15 | 88 | 90 | 0.17 | 0.20 | 5/5 | nvdec/nvdec |
| ski_describe | describe | 1.0 | 1.0 | 1.0 | 37k | 42k | 60k | 0.62 | 14 | 15 | 42 | 0.34 | 0.40 | 4/6 | nvdec/nvdec |
| surf25_describe | describe | 1.0 | 1.0 | 1.0 | 37k | 32k | 53k | 0.71 | 15 | 12 | 51 | 0.30 | 0.35 | 4/5 | nvdec/nvdec |
| tr_describe | describe | 1.0 | 1.0 | 1.0 | 57k | 43k | 62k | 0.92 | 20 | 18 | 70 | 0.29 | 0.34 | 6/6 | nvdec/nvdec |
| coast_edit_last | edit | 1.0 | 1.0 | 1.0 | 69k | 131k | 92k | 0.75 | 56 | 79 | 283 | 0.20 | 0.23 | 8/9 | nvdec/nvdec |
| duck_edit | edit | 1.0 | 1.0 | 1.0 | 41k | 35k | 65k | 0.63 | 18 | 12 | 54 | 0.33 | 0.38 | 4/5 | nvdec/nvdec |
| food24_edit_sugar | edit | 1.0 | 0.5 | 1.0 | 82k | 87k | 116k | 0.71 | 47 | 28 | 94 | 0.50 | 0.59 | 8/11 | nvdec/nvdec |
| ice_edit | edit | 1.0 | 1.0 | 1.0 | 40k | 29k | 78k | 0.52 | 14 | 10 | 49 | 0.29 | 0.34 | 4/6 | nvdec/nvdec |
| surf15_edit_sun | edit | 1.0 | 0.5 | 1.0 | 64k | 101k | 97k | 0.66 | 42 | 48 | 326 | 0.13 | 0.15 | 6/8 | nvdec/nvdec |
| t42_edit_field | edit | 1.0 | 1.0 | 1.0 | 60k | 76k | 78k | 0.77 | 37 | 38 | 192 | 0.19 | 0.23 | 6/7 | nvdec/nvdec |
| coast_black | glitch | 1.0 | 1.0 | 1.0 | 40k | 40k | 50k | 0.80 | 29 | 21 | 110 | 0.26 | 0.31 | 4/4 | nvdec/nvdec |
| d1_fade* | glitch | 1.0 | 1.0 | 1.0 | 48k | 54k | 61k | 0.79 | 31 | 25 | 177 | 0.18 | 0.21 | 4/2 | nvdec/nvdec |
| kang_glitch | glitch | 1.0 | 1.0 | 1.0 | 64k | 72k | 66k | 0.96 | 50 | 44 | 59 | 0.86 | **1.01** | 6/5 | nvdec/nvdec |
| seg_white* | glitch | 1.0 | 1.0 | 1.0 | 30k | 36k | 35k | 0.84 | 22 | 23 | 91 | 0.24 | 0.28 | 3/3 | nvdec/nvdec |
| food24_read_card | read | 1.0 | 1.0 | 1.0 | 78k | 102k | 106k | 0.74 | 15 | 19 | 27 | 0.57 | 0.67 | 10/10 | nvdec/nvdec |
| o95_read_handle* | read | 1.0 | 1.0 | 1.0 | 76k | 260k | 361k | 0.21 | 20 | 68 | 211 | 0.10 | 0.11 | 10/25 | nvdec/nvdec |
| o95_read_place* | read | 1.0 | 1.0 | 1.0 | 65k | 56k | 77k | 0.84 | 38 | 35 | 135 | 0.28 | 0.33 | 8/7 | nvdec/nvdec |
| pr_read_credit* | read | 1.0 | 1.0 | 1.0 | 42k | 66k | 49k | 0.85 | 11 | 16 | 20 | 0.53 | 0.62 | 4/4 | nvdec/nvdec |
| seg_read_title | read | 1.0 | 1.0 | 1.0 | 54k | 162k | 54k | **1.01** | 11 | 41 | 12 | 0.95 | **1.11** | 7/6 | nvdec/nvdec |
| surf15_read_end | read | 1.0 | 1.0 | 1.0 | 44k | 41k | 51k | 0.87 | 6 | 74 | 78 | 0.08 | 0.09 | 5/4 | cpu/cpu |
| surf15_read_music* | read | 1.0 | 1.0 | 1.0 | 57k | 65k | 110k | 0.52 | 17 | 15 | 158 | 0.10 | 0.12 | 9/9 | nvdec/nvdec |
| t42_read_sign* | read | 1.0 | 1.0 | 1.0 | 66k | 87k | 77k | 0.85 | 13 | 15 | 30 | 0.43 | 0.50 | 8/6 | nvdec/nvdec |
| d1_when_loco | when | 1.0 | 1.0 | 1.0 | 43k | 103k | 91k | 0.47 | 58 | 25 | 246 | 0.24 | 0.28 | 4/8 | nvdec/nvdec |
| duck_when_strand | when | 0.5 | 0.5 | 0.0 | 86k | 108k | 117k | 0.73 | 24 | 30 | 76 | 0.31 | 0.37 | 10/10 | nvdec/nvdec |
| food24_when_title | when | 1.0 | 1.0 | 1.0 | 45k | 51k | 66k | 0.68 | 10 | 11 | 19 | 0.52 | 0.62 | 7/7 | nvdec/nvdec |
| o95_when_last | when | 1.0 | 0.0 | 1.0 | 70k | 79k | 107k | 0.65 | 56 | 29 | 267 | 0.21 | 0.24 | 8/1 | nvdec/nvdec |
| pr_when_credit | when | 1.0 | 1.0 | 1.0 | 58k | 66k | 96k | 0.60 | 16 | 19 | 72 | 0.22 | 0.25 | 7/9 | nvdec/nvdec |
| seg_when_cathedral | when | 1.0 | 0.5 | 1.0 | 100k | 51k | 142k | 0.70 | 80 | 20 | 315 | 0.26 | 0.30 | 10/11 | nvdec/nvdec |
| tr_when_gone | when | 1.0 | 1.0 | 1.0 | 66k | 52k | 71k | 0.93 | 15 | 13 | 58 | 0.26 | 0.30 | 8/6 | nvdec/nvdec |
| tr_when_loco* | when | 1.0 | 1.0 | 1.0 | 55k | 58k | 70k | 0.79 | 17 | 16 | 57 | 0.29 | 0.34 | 6/6 | nvdec/nvdec |

FFmpeg ahead: fl_audio (wall), surf15_audio (tok wall), t42_audio_stop (wall), food24_count_ingredients (tok), surf25_count_shots (acc), t42_count_shots (wall), kang_glitch (wall), seg_read_title (tok wall)

## 5. Where FFmpeg is still ahead: diagnosis

The per-question table flags 8 questions. One is on accuracy, and it is a label problem. The rest are noise or model
latency, not Retina:

| question | ahead on | diagnosis | alternative |
|---|---|---|---|
| `surf25_count_shots` | accuracy (r2 1/2) | r1 answered **7 shots**: the 5 strong cuts, plus 40.40 and **58.44 s**. The frames show a one-frame jump in framing and zoom at 58.44, the same kind of jump cut as 40.40, which the corrected label counts. A third candidate, 109.48 s, is also a one-frame zoom jump. The label (frozen 5, corrected 6) is therefore not reliable: the same criterion could give 7, or 8. All runs use the same corrected label (6): FFmpeg's two "6" answers count as correct, and r1's "7" counts as wrong. | See the 44-question result without this question in the Verdict. |
| `food24_count_ingredients` | tokens 1.22 (64 k against 53 k) | Both runs used the new per-shot sheet: a 6×6 sheet of 4K frames at 320–400 px, a larger image than the overview. They then read one full frame. Prev used 41 k. | SKILL: per-shot sheet at `scale=320` with `tile=6x6`, or the overview when the question is about one scene. Minor. |
| `t42_count_shots` | wall 1.42 raw | r2 took **168.7 s with 5 turns and 3 commands**. The same `scdet` command, re-run now under load 31, takes 6–7 s (FFmpeg: 12 s). The time is API or model latency in that run. r1 took 19.5 s. | — |
| `seg_read_title` | tokens 1.01, wall 1.11 cal. (0.95 raw) | Level with FFmpeg (54 k each). It was 3.03× in prev: fractional crops and `-y` fixed it. | — |
| `fl_audio`, `t42_audio_stop`, `surf15_audio`, `kang_glitch` | wall 1.01–1.42 cal. (raw 0.86–1.21) | Runs of 6–12 s dominated by model latency; 1–2 s differences under load 40. `surf15_audio` tokens 1.01 (44 k against 44 k). | — |

`duck_when_strand` r1 searched from 10.5 s and found a later head-raise at 14.4 s. It missed the first one at 4.5 s.
r2 found 4.5 s. This is model judgement on a sparse overview: it is not a tool difference, and FFmpeg's arm fails
the question 2/2.

**The previous run's failures:**

| question | prev | r2 | what fixed it |
|---|---|---|---|
| `o95_when_last` | 0/2 | 2/2 | Both runs took the time from `scdet … metadata=print:…:file=-` (243.28) and answered 243.3. |
| `seg_when_cathedral` | 1/2 | 2/2 | `scdet` near the estimate, then a fine sheet with `drawtext` before `fps` (77.2). |
| `surf15_edit_sun` | 1/2 | 2/2 | The per-shot sheet showed the 3.4 s sun shot; the cut was frame-exact (1583–1666). |
| `food24_edit_sugar` | 1/2 | 2/2 | r2 reused **the same times as the failing prev run** (`-ss 41.299 -to 44.509`, as output options this time). The `start_time` fix makes them select frames 990–1066, as FFmpeg does. |
| `kang_describe` | 1/2 | 2/2 | Model variance (prev hedged on drone against gimbal). |

## 6. Label handling

r2 runs on the six questions with label corrections were scored against the corrected answers. The changed verdicts
are listed below:

| run | scorer | corrected | why |
|---|---|---|---|
| seg_describe r1, r2 | ✗ | ✓ | Alcázar aerial at 0 s, then the aqueduct and the cathedral: an order starting with the opening aerial is valid. |
| pr_read_credit r1, r2 | ✗ | ✓ | "Edition by Pineapple Surf" is the second credit, accepted by the corrected label. Both runs sampled only the last 8 s. |
| seg_read_title r2 | ✗ | ✓ | "Segovia" (the opening logo) is a valid title. |
| surf25_count_shots r2 | ✗ | ✓ | 6 shots, the corrected answer. |
| surf25_count_shots r1 | ✗ | ✗ | 7 shots: wrong against the corrected label, but see §5. |

## 7. Caveats

- **Two reps per question.** The intervals are over questions.
- **The FFmpeg arm is frozen.** The calibration reruns used a median 1.06× the frozen tokens (range 0.81–1.76, with
  1.76 on the failed coast_edit_last rerun), so the token comparison holds without calibration. The wall comparison
  relies on the 0.85 factor, measured under heavy load.
- **Tuning bias.** All the SKILL recipes so far were written after reading failures in this question set: 11 in
  the preview, 5 more in the previous full run. The 34-question subset is less tuned, but not untouched: two of the
  four new recipes come from failures in it (`surf15_edit_sun`, `seg_when_cathedral`). The code fixes are general
  FFmpeg compatibility, proven on synthetic clips.
- **Held-out clips.** The 29 held-out clips were never opened.
- **Unchanged:** the question set (`8e1b6d61…`), the FFmpeg guide (`20edff8e…`), the scorer, the model
  (`claude-sonnet-5-5`), Claude Code 2.1.341, the system prompt and the 600 s limit.
