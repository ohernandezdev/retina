# Agent benchmark, CPU only: Retina without hardware decoding against FFmpeg, 45 questions × 2

Run on 2026-12-14, 09:25–09:49 CET: 90 Retina runs and 10 interleaved FFmpeg calibration runs. The Retina binary was
built from **`ff49968`** without the `hwdec` cargo feature, so it has no hardware decoding at all. The
FFmpeg arm is the frozen 2026-12-12 run. "GPU r2" is the 2026-12-13 run with NVDEC
(`e6b224a`) on the same harness.

## Verdict

On a machine with no GPU, Retina still beats FFmpeg for the agent on tokens and cost. There is no clear difference in accuracy. Retina has
no timeouts. Wall time is better on the point estimate, but the calibrated 95 % interval still includes FFmpeg's.

| Acceptance check | Result | Met? |
|---|---|---|
| Retina tokens ≤ FFmpeg | total **5.14 M vs 6.93 M**; ratio **0.74** [0.62, 0.85]; median per run 53.4 k vs 64.7 k | **Yes** (the CI excludes 1) |
| Calibrated median wall ≤ FFmpeg | median per run **53.6 s calibrated** (50.0 s raw) vs 59.7 s; ratio of sums 0.87 [0.71, 1.06] | **Yes on the point estimate. Not proven:** with the calibration's own uncertainty the ratio is 0.87 [0.64, 1.24] (P ≤ 1 = 78 %) |
| Accuracy ≥ FFmpeg | **95.6 % vs 95.6 %** (corrected labels), difference 0.0 pp [−4.4, +5.6]; frozen labels 85.6 % vs 83.3 % | **Yes** (tie) |
| 0 timeouts | **0 / 90** (FFmpeg 0 / 90) | **Yes** |

Most of the GPU run's wall-time win came from the GPU. That run was at 0.32 of FFmpeg's calibrated wall time; this
one is at 0.87. The CPU-only agent is 2.7× slower than the GPU agent ([2.2, 3.3], each run divided by its own
calibration factor). In other words, **about 80 % of r2's wall-time gain over FFmpeg was NVDEC**.

The rest holds without a GPU:
- Model time per run is the same in all three arms (median 9–12 s).
- Retina's CPU commands are faster than FFmpeg's in the per-command A/B (§6).
- The agent uses fewer tokens and calls with Retina.

| All 45 questions (90 runs per arm) | Retina CPU | GPU r2 | FFmpeg (frozen) | CPU − FFmpeg (95 % CI) |
|---|---|---|---|---|
| Accuracy, corrected labels | **95.6 %** [90.0, 100] | 97.8 % | 95.6 % [88.9, 100] | **0.0 pp** [−4.4, +5.6] |
| Accuracy, frozen labels (raw scorer) | 85.6 % | 91.1 % | 83.3 % | +2.2 pp [−3.3, +8.9] |
| Tokens, total | **5.14 M** | 4.75 M | 6.93 M | ratio **0.74** [0.62, 0.85] |
| Tokens, median per run | 53.4 k | 50.9 k | 64.7 k | |
| Wall time, median per run (raw) | 50.0 s | 16.0 s | 59.7 s | |
| Wall time, median per run (calibrated) | **53.6 s** | 18.8 s | 59.7 s | median ratio 0.90 [0.61, 1.26] (joint) |
| Wall, ratio of sums, calibrated | **0.87** [0.71, 1.06] (questions only); [0.64, 1.24] joint with calibration | 0.32 [0.27, 0.40] | 1 | |
| Timeouts | 0 / 90 | 0 / 90 | 0 / 90 | |
| Turns, median (total) | 5 (544) | 5 (525) | 5 (572) | |
| Tool calls, median (total) | 4.5 (447) | 4 (418) | 4 (495) | |
| Cost at list price | **$3.42** | $3.25 | $4.69 | 0.73× |
| Tool time, total (median per run) | 5,576 s (37.0 s) | 1,251 s (6.9 s) | 6,826 s (47.1 s) | |
| Model + overhead time, total (median) | 1,206 s (10.8 s) | 1,031 s (9.4 s) | 1,567 s (11.7 s) | |

How the intervals are computed (same as r2):
- Bootstrap over questions, 10,000 resamples, on per-question means of 2 reps.
- Token ratio: Σ CPU / Σ FFmpeg over the resampled questions.
- Wall ratio: the same, divided by this run's calibration factor (0.93).
- "Joint": the 10 calibration runs are also resampled in each draw, so the calibration factor's own uncertainty
  (its median has a 95 % CI of 0.68–1.17) enters the interval.
- Tool time: the union of the tool-call intervals in each transcript (from `tool_use` to `tool_result` timestamps);
  model time is the rest of the run's wall time.

**Preview 11 vs the other 34** (the SKILL recipes were written after seeing the preview questions):

| | n | Acc. corrected CPU / FFmpeg | CPU − FFmpeg | Token ratio | Cal. wall ratio |
|---|---|---|---|---|---|
| Preview 11 | 11 | 95.5 % / 100 % | −4.5 pp [−13.6, 0] | 0.61 [0.38, 0.96] | 0.91 [0.56, 1.38] |
| Other 34 (less tuned) | 34 | **95.6 % / 94.1 %** | +1.5 pp [−4.4, +8.8] | **0.80** [0.74, 0.86] | **0.85** [0.69, 1.06] |
| All but `surf25_count_shots` | 44 | 95.5 % / 95.5 % | 0.0 pp [−4.5, +5.7] | 0.75 [0.62, 0.86] | 0.89 [0.73, 1.09] |

## 1. Setup

### Binary: no hardware decoding
- Built from `ff499685a26e` with
  `cargo build --release --no-default-features -p retina`. The crate's only default feature is `hwdec`
  (`default = ["hwdec"]`), so this is the full default set without hwdec.
- Binary sha256 `59add571…cebfca`, 29.1 MB.
- It links only libc, libm and libgcc_s. It contains no `libnvcuvid`/`libva-drm` strings.
- **Decoder check** on a 3840×2160 VP9 clip (4k-coast13), inside
  the Retina arm's sandbox with `-v verbose`:
  ```
  retina -v verbose -hwaccel auto -i video.webm -t 3 -vf setpts=PTS -f null -
  [hwaccel] nvdec: this build has no hardware decoding (cargo feature hwdec)
  [hwaccel] vaapi: this build has no hardware decoding (cargo feature hwdec)
  retina -v verbose -hwaccel cuda -ss 30 -i video.webm -frames:v 1 -y f.png
  [hwaccel] nvdec: this build has no hardware decoding (cargo feature hwdec)
  [hwaccel] -hwaccel cuda: vp9 decoded on the CPU
  ```
  `retina -hwaccels` is not a standalone command in Retina ("Option hwaccels needs a value"), so the proof is these
  notes.
- **Second guard, the sandbox:**
  - The Retina arm no longer gets the GPU device nodes. bwrap's `--dev` gives a minimal /dev with no
    `/dev/nvidia*` or `/dev/dri`.
  - It sets `CUDA_VISIBLE_DEVICES=` and `LIBVA_DRIVER_NAME=none`.
- **Third check, during the run:** the harness samples each run's `retina` processes for open GPU device files.
  It found no NVDEC or VA-API in any of the 90 runs: 84 runs show CPU decode, and in 6 short audio runs no
  `retina` process lasted long enough to sample.

### CPU budget
- The harness already limits CPUs. Each run is pinned with `taskset` to 8 logical CPUs: `0-3,8-11` or
  `4-7,12-15`, which is 4 cores plus their SMT siblings.
- Six runs go in parallel, so three agents share each 8-CPU set.
- That is exactly how the frozen FFmpeg arm ran (recorded CPU assignments: 48 runs on `0-3,8-11`, 42 on
  `4-7,12-15`). No separate calibration subset was needed for the CPU budget.
- `nproc` inside the sandbox prints 8.

### Harness

The same sandbox, scorer, edits check, questions and corrections as r2 were used.
- Retina arm:
  - `skills/retina/SKILL.md` from `ff49968` (4,470 bytes, sha `21828e00…`), mounted as
    `GUIDE.md` in the sandbox's work folder;
  - the CPU-only binary in `bin-retina/`;
  - python3 + Pillow on PATH;
  - ffmpeg/ffprobe masked.
- FFmpeg calibration arm: FFmpeg/ffprobe 8.0.1 + python3 + Pillow, with `FFMPEG_GUIDE.md` (sha `20edff8e…`).
- Both arms had the same supporting commands (no `grep`; see §8).
- **Unchanged:**
  - the question set (sha `8e1b6d61…`), the FFmpeg guide, the scorer (`claude-opus-5-5` blind grader,
    file checks for edits), the label corrections;
  - the model `claude-sonnet-5-5`, the system prompt, the 600 s limit;
  - the job order (seed 20261212), the 10-question calibration subset (the same as r2's), one calibration run
    after every 9th Retina run.
- **Claude Code: 2.1.341**, the pinned binary the frozen run and r2 used. The installed CLI is now 2.1.346; the
  harness calls the 2.1.341 binary by path, so the version did not change. The 10 FFmpeg reruns used a median 1.01×
  the frozen tokens (range 0.78–1.45), which supports that.
- **Reps:** **2** per question, as in the frozen arm and r2.

## 2. Calibration and load

| question | FFmpeg wall now (s) | frozen FFmpeg mean (s) | ratio | load (1 min) at start | correct |
|---|---|---|---|---|---|
| coast_edit_last | 264.9 | 282.5 | 0.94 | 70.8 | yes |
| d1_describe | 166.5 | 66.1 | 2.52 | 32.9 | yes |
| fl_describe | 26.0 | 21.0 | 1.24 | 69.0 | yes |
| food24_audio_tail | 11.4 | 12.3 | 0.93 | 70.1 | yes |
| o95_when_last | 296.8 | 267.2 | 1.11 | 69.8 | yes |
| seg_white | 69.9 | 91.1 | 0.77 | 39.1 | yes |
| ski_count_cuts | 124.1 | 113.2 | 1.10 | 71.4 | yes |
| surf15_read_music | 94.3 | 157.6 | 0.60 | 28.5 | yes |
| t42_read_sign | 21.8 | 29.7 | 0.73 | 13.7 | yes |
| tr_when_loco | 34.2 | 57.5 | 0.59 | 28.9 | yes |

- **Calibration factor: 0.93** (the median). Its bootstrap 95 % CI is 0.68–1.17. r2's factor was 0.85.
- **Load during the run:**
  - 1-minute load average 10–75, median 41, sampled at the start and end of each of the 100 runs.
  - It rose from about 10 at 09:25 to 60–75 from 09:34 while another Retina job ran on the same host.
  - The frozen FFmpeg run saw 17–95; r2 saw 19–53 (median 40).
- **Within-run spread:** the calibration ratios run from 0.59 to 2.52 for the same agent and tool. That is why
  the wall verdict is a point estimate with a wide interval (Verdict). It is also why the per-command A/B (§6) is
  the better evidence on tool speed.
- **Calibration accuracy:** 10/10. It does not enter any accuracy figure.

**API stalls.** In one run per set of 90, the first model response arrives after about 135 s and the transcript
has a rate-limit event:
- CPU: `food24_read_card` r1, 135 s, which makes it 155 s instead of about 20 s;
- r2: `t42_count_shots` r2, 140 s;
- frozen FFmpeg: `surf15_read_end` and `t42_edit_field`, about 137 s each.

These are API-side stalls, not tool time.

## 3. How much of the wall-time win was the GPU

| | Retina CPU | GPU r2 | FFmpeg (frozen) |
|---|---|---|---|
| Calibrated wall ratio vs FFmpeg | 0.87 [0.71, 1.06] | 0.32 [0.27, 0.40] | 1 |
| Tool time, sum over 90 runs | 5,576 s | 1,251 s | 6,826 s |
| Model + overhead time, sum | 1,206 s | 1,031 s | 1,567 s |
| CPU / GPU, paired by question | wall **2.72×** [2.19, 3.26] calibrated (2.97× raw); tokens 1.08× [1.02, 1.15] | | |

- r2's wall-time gain over FFmpeg was 1 − 0.32 = 0.68. Without the GPU it is 1 − 0.87 = 0.13.
- So about **(0.68 − 0.13) / 0.68 ≈ 80 % of the gain came from NVDEC**.
- The remaining gain comes from three places:
  - shorter command lines: fewer calls, fewer turns, less output to read;
  - `select`/`trim`/`-frames:v` plans that skip work FFmpeg does (step sheets, §6);
  - slightly faster CPU decoding.
- **Model time is the same with or without the GPU.** The GPU only shrinks tool time: 4.5× less tool time than
  this run, 5.5× less than FFmpeg.
- **Tokens are 8 % higher than r2** ([2, 15] %). Two possible causes, which this run cannot separate:
  - the CPU guide (4,470 B) differs from the r2 guide (4,082 B), and the GUIDE is read in every
    transcript;
  - run-to-run noise, since the per-question differences go both ways (see §5).
  - A slower tool does not add tokens by itself. It does add turns when Claude Code moves a call that exceeds 120 s
    to the background: then the agent spends a turn waiting for the file. This happened in `o95_read_place` r1 and
    `seg_when_cathedral` r1/r2 (§7).

## 4. Per type (corrected labels; frozen-label accuracy in brackets)

Ratios are sums over the type's questions (per-question means over reps). Calibrated wall = raw / this run's factor (0.93); GPU r2 uses its own factor (0.85).

| type | n | acc CPU [frozen] | acc GPU r2 | acc FFmpeg [frozen] | tokens CPU/F | tokens GPU/F | wall CPU/F (cal.) | wall GPU/F (cal.) | wall CPU/GPU (cal.) |
|---|---|---|---|---|---|---|---|---|---|
| audio | 5 | 1.00 [1.00] | 1.00 | 0.80 [0.80] | 0.78 | 0.72 | 1.12 | 0.99 | 1.12 |
| count | 5 | 1.00 [0.80] | 0.90 | 1.00 [0.80] | 0.78 | 0.78 | 0.65 | 0.56 | 1.16 |
| describe | 9 | 0.94 [0.89] | 1.00 | 1.00 [0.89] | 0.79 | 0.78 | 0.80 | 0.33 | 2.46 |
| edit | 6 | 1.00 [1.00] | 1.00 | 1.00 [1.00] | 0.84 | 0.68 | 0.70 | 0.25 | 2.78 |
| glitch | 4 | 1.00 [1.00] | 1.00 | 1.00 [1.00] | 0.89 | 0.86 | 1.50 | 0.35 | 4.24 |
| read | 8 | 0.94 [0.69] | 1.00 | 1.00 [0.62] | 0.58 | 0.54 | 0.91 | 0.23 | 3.98 |
| when | 8 | 0.88 [0.75] | 0.94 | 0.88 [0.81] | 0.75 | 0.69 | 0.84 | 0.29 | 2.91 |

## 5. Per question

`*` = one of the 11 preview questions. Accuracy = mean over 2 reps, corrected labels. Ratios are CPU / frozen FFmpeg; calibrated wall ratio = raw / 0.93. **Bold** marks where FFmpeg is ahead (accuracy lower, token ratio > 1, or calibrated wall ratio > 1).

| question | type | acc CPU | acc GPU r2 | acc FFmpeg | tokens CPU | tokens GPU | tokens FFmpeg | tok ratio | wall CPU s | wall GPU s | wall FFmpeg s | wall ratio raw | wall ratio cal. | turns CPU/F | calls CPU/F |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| fl_audio | audio | 1.0 | 1.0 | 1.0 | 50k | 51k | 63k | 0.79 | 9 | 9 | 8 | 1.09 | **1.17** | 5.0/5.0 | 4.0/4.0 |
| food24_audio_tail | audio | 1.0 | 1.0 | 1.0 | 35k | 29k | 62k | 0.56 | 7 | 5 | 12 | 0.54 | 0.58 | 3.5/5.0 | 2.5/4.0 |
| ice_audio | audio | 1.0 | 1.0 | 1.0 | 30k | 30k | 50k | 0.60 | 6 | 6 | 9 | 0.66 | 0.71 | 3.0/4.0 | 2.0/3.0 |
| surf15_audio | audio | 1.0 | 1.0 | 0.0 | 56k | 44k | 44k | **1.27** | 18 | 12 | 10 | 1.87 | **2.00** | 5.0/3.0 | 4.0/2.0 |
| t42_audio_stop | audio | 1.0 | 1.0 | 1.0 | 40k | 40k | 50k | 0.81 | 8 | 6 | 7 | 1.19 | **1.28** | 4.0/4.0 | 3.0/3.0 |
| fl_count | count | 1.0 | 1.0 | 1.0 | 33k | 31k | 49k | 0.67 | 11 | 8 | 13 | 0.84 | 0.90 | 5.0/4.0 | 3.0/3.0 |
| food24_count_ingredients | count | 1.0 | 1.0 | 1.0 | 44k | 64k | 53k | 0.83 | 47 | 29 | 48 | 0.99 | **1.06** | 4.5/5.0 | 3.0/4.0 |
| ski_count_cuts | count | 1.0 | 1.0 | 1.0 | 64k | 52k | 91k | 0.70 | 51 | 30 | 113 | 0.45 | 0.49 | 6.5/8.0 | 5.5/7.0 |
| surf25_count_shots* | count | 1.0 | 0.5 | 1.0 | 41k | 53k | 72k | 0.56 | 92 | 52 | 207 | 0.45 | 0.48 | 4.0/6.0 | 3.0/5.0 |
| t42_count_shots* | count | 1.0 | 1.0 | 1.0 | 64k | 45k | 50k | **1.30** | 69 | 94 | 66 | 1.05 | **1.12** | 6.5/4.0 | 5.5/3.0 |
| coast_describe | describe | 1.0 | 1.0 | 1.0 | 37k | 43k | 59k | 0.63 | 62 | 14 | 85 | 0.73 | 0.78 | 4.0/5.0 | 3.0/4.0 |
| d1_describe* | describe | 1.0 | 1.0 | 1.0 | 43k | 42k | 46k | 0.94 | 63 | 19 | 66 | 0.95 | **1.02** | 5.0/4.0 | 4.0/3.0 |
| fl_describe | describe | 1.0 | 1.0 | 1.0 | 43k | 42k | 45k | 0.95 | 23 | 12 | 21 | 1.07 | **1.15** | 4.5/4.0 | 3.5/3.0 |
| ice_describe | describe | 1.0 | 1.0 | 1.0 | 48k | 48k | 52k | 0.93 | 33 | 12 | 23 | 1.47 | **1.58** | 5.5/5.0 | 4.5/4.0 |
| kang_describe | describe | 1.0 | 1.0 | 1.0 | 52k | 42k | 70k | 0.74 | 35 | 14 | 42 | 0.85 | 0.91 | 6.0/6.5 | 5.0/5.5 |
| seg_describe | describe | **0.5** | 1.0 | 1.0 | 43k | 42k | 53k | 0.81 | 32 | 15 | 90 | 0.36 | 0.38 | 4.5/5.0 | 3.5/4.0 |
| ski_describe | describe | 1.0 | 1.0 | 1.0 | 43k | 37k | 60k | 0.72 | 23 | 14 | 42 | 0.54 | 0.58 | 5.0/5.5 | 4.0/4.5 |
| surf25_describe | describe | 1.0 | 1.0 | 1.0 | 43k | 37k | 53k | 0.81 | 30 | 15 | 51 | 0.59 | 0.63 | 4.0/5.0 | 3.0/4.0 |
| tr_describe | describe | 1.0 | 1.0 | 1.0 | 43k | 57k | 62k | 0.69 | 66 | 20 | 70 | 0.95 | **1.02** | 5.0/6.0 | 4.0/5.0 |
| coast_edit_last | edit | 1.0 | 1.0 | 1.0 | 103k | 69k | 92k | **1.11** | 174 | 56 | 283 | 0.62 | 0.66 | 10.0/9.0 | 9.0/8.0 |
| duck_edit | edit | 1.0 | 1.0 | 1.0 | 53k | 41k | 65k | 0.82 | 36 | 18 | 54 | 0.67 | 0.71 | 5.0/5.0 | 4.0/4.0 |
| food24_edit_sugar | edit | 1.0 | 1.0 | 1.0 | 72k | 82k | 116k | 0.62 | 113 | 47 | 94 | 1.21 | **1.30** | 7.5/11.0 | 6.5/10.0 |
| ice_edit | edit | 1.0 | 1.0 | 1.0 | 58k | 40k | 78k | 0.74 | 27 | 14 | 49 | 0.55 | 0.59 | 5.5/6.0 | 4.5/5.0 |
| surf15_edit_sun | edit | 1.0 | 1.0 | 1.0 | 84k | 64k | 97k | 0.86 | 242 | 42 | 326 | 0.74 | 0.80 | 8.0/8.5 | 7.0/7.5 |
| t42_edit_field | edit | 1.0 | 1.0 | 1.0 | 75k | 60k | 78k | 0.96 | 58 | 37 | 192 | 0.30 | 0.32 | 7.0/7.0 | 6.0/6.0 |
| coast_black | glitch | 1.0 | 1.0 | 1.0 | 40k | 40k | 50k | 0.81 | 88 | 29 | 110 | 0.80 | 0.86 | 4.0/4.0 | 3.0/3.0 |
| d1_fade* | glitch | 1.0 | 1.0 | 1.0 | 50k | 48k | 61k | 0.82 | 185 | 31 | 177 | 1.05 | **1.12** | 2.5/2.5 | 3.0/3.0 |
| kang_glitch | glitch | 1.0 | 1.0 | 1.0 | 69k | 64k | 66k | **1.04** | 219 | 50 | 59 | 3.75 | **4.02** | 7.0/5.0 | 6.0/4.0 |
| seg_white* | glitch | 1.0 | 1.0 | 1.0 | 30k | 30k | 35k | 0.85 | 119 | 22 | 91 | 1.30 | **1.40** | 3.0/3.0 | 2.0/2.0 |
| food24_read_card | read | 1.0 | 1.0 | 1.0 | 77k | 78k | 106k | 0.73 | 87 | 15 | 27 | 3.20 | **3.43** | 9.5/10.0 | 7.5/9.0 |
| o95_read_handle* | read | 1.0 | 1.0 | 1.0 | 69k | 76k | 361k | 0.19 | 49 | 20 | 211 | 0.23 | 0.25 | 10.0/25.0 | 7.0/21.5 |
| o95_read_place* | read | 1.0 | 1.0 | 1.0 | 94k | 65k | 77k | **1.22** | 252 | 38 | 135 | 1.88 | **2.01** | 6.0/7.0 | 9.0/6.0 |
| pr_read_credit* | read | 1.0 | 1.0 | 1.0 | 42k | 42k | 49k | 0.85 | 69 | 11 | 20 | 3.48 | **3.73** | 4.5/4.0 | 3.5/3.0 |
| seg_read_title | read | 1.0 | 1.0 | 1.0 | 72k | 54k | 54k | **1.34** | 26 | 11 | 12 | 2.14 | **2.29** | 10.5/6.5 | 8.0/5.0 |
| surf15_read_end | read | 1.0 | 1.0 | 1.0 | 42k | 44k | 51k | 0.82 | 11 | 6 | 78 | 0.15 | 0.16 | 5.0/4.0 | 3.5/3.0 |
| surf15_read_music* | read | **0.5** | 1.0 | 1.0 | 64k | 57k | 110k | 0.58 | 58 | 17 | 158 | 0.37 | 0.40 | 9.0/9.0 | 6.5/8.0 |
| t42_read_sign* | read | 1.0 | 1.0 | 1.0 | 56k | 66k | 77k | 0.73 | 16 | 13 | 30 | 0.52 | 0.56 | 7.0/6.5 | 5.0/5.5 |
| d1_when_loco | when | 1.0 | 1.0 | 1.0 | 49k | 43k | 91k | 0.54 | 134 | 58 | 246 | 0.55 | 0.58 | 4.5/8.0 | 3.5/7.0 |
| duck_when_strand | when | 0.0 | 0.5 | 0.0 | 77k | 86k | 117k | 0.66 | 56 | 24 | 76 | 0.74 | 0.79 | 9.0/10.5 | 8.0/9.5 |
| food24_when_title | when | 1.0 | 1.0 | 1.0 | 51k | 45k | 66k | 0.77 | 23 | 10 | 19 | 1.19 | **1.28** | 7.0/7.0 | 6.0/6.0 |
| o95_when_last | when | 1.0 | 1.0 | 1.0 | 84k | 70k | 107k | 0.78 | 190 | 56 | 267 | 0.71 | 0.76 | 8.5/1.0 | 7.5/8.0 |
| pr_when_credit | when | 1.0 | 1.0 | 1.0 | 58k | 58k | 96k | 0.60 | 67 | 16 | 72 | 0.94 | **1.01** | 6.0/9.0 | 5.0/8.0 |
| seg_when_cathedral | when | 1.0 | 1.0 | 1.0 | 132k | 100k | 142k | 0.93 | 314 | 80 | 315 | 1.00 | **1.07** | 10.5/11.0 | 9.5/10.0 |
| tr_when_gone | when | 1.0 | 1.0 | 1.0 | 65k | 66k | 71k | 0.92 | 34 | 15 | 58 | 0.59 | 0.63 | 8.0/6.5 | 7.0/5.5 |
| tr_when_loco* | when | 1.0 | 1.0 | 1.0 | 57k | 55k | 70k | 0.82 | 57 | 17 | 57 | 0.99 | **1.06** | 7.0/6.0 | 6.0/5.0 |

FFmpeg ahead: fl_audio (wall), surf15_audio (tok wall), t42_audio_stop (wall), food24_count_ingredients (wall), t42_count_shots (tok wall), d1_describe (wall), fl_describe (wall), ice_describe (wall), seg_describe (acc), tr_describe (wall), coast_edit_last (tok), food24_edit_sugar (wall), d1_fade (wall), kang_glitch (tok wall), seg_white (wall), food24_read_card (wall), o95_read_place (tok wall), pr_read_credit (wall), seg_read_title (tok wall), surf15_read_music (acc), food24_when_title (wall), pr_when_credit (wall), seg_when_cathedral (wall), tr_when_loco (wall)

## 6. Tool speed without a GPU: the same commands, Retina CPU vs FFmpeg

**Method.**
- For every CPU run of the 22 questions where FFmpeg is ahead on wall time (plus `coast_edit_last`),
  the slowest Bash call was repeated unchanged on the same clip with both tools:
  - Retina is the CPU-only binary, with `CUDA_VISIBLE_DEVICES=` and `LIBVA_DRIVER_NAME=none`;
  - FFmpeg is 8.0.1, with only `retina` → `ffmpeg` and `retina probe` → `ffprobe` rewritten.
- Both ran on the same 8 CPUs (`taskset -c 0-3,8-11`), interleaved R F R F, taking the minimum of N.
- Load during the A/B was 15–38, from another job.
- A first pass with invalid output paths and an incomplete working directory was discarded.

| | |
|---|---|
| Calls that take ≥ 1 s on FFmpeg | 39 |
| Σ Retina CPU / Σ FFmpeg | **731 s / 986 s = 0.74** (geometric mean 0.73) |
| Retina faster by > 10 % | 21 |
| Retina slower by > 10 % | 8 |

By command kind (min of N; ratio = Retina / FFmpeg):

| Kind | Calls | Ratio range | Note |
|---|---|---|---|
| Step `select` sheet (`gte(t-prev_selected_t,STEP)`) | 18 | **0.15–1.01** | Retina skips the work for unselected frames; FFmpeg does not. Long clips gain most (o95, 283 s: 45 s against 127 s). |
| `scdet`/`blackdetect` scans at 480 px | 4 | 0.59–0.98 | |
| Full `signalstats` YAVG scans (every 4K frame) | 5 | 0.66–1.09 | Decode-bound: parity. |
| Scene `select` sheet (`gt(scene,…)`) | 7 | 0.94–**1.89** | The one consistent loss (below). |
| `fps` sheets (seek, scale and drawtext on every frame) | 4 | 0.96–1.42 | 1.42 was a load spike (below); the 1.10–1.14 cases are 1 s calls. |
| Audio | 6 | 0.31–1.45 | All under 1.5 s; 1.45 is 0.68 s against 0.47 s. |

**Where the scene sheets lose.** Each stage timed separately: decode only, decode plus the scene score, and the
full sheet (minimum of 2):

| clip | Retina decode | Retina + scene | FFmpeg decode | FFmpeg + scene |
|---|---|---|---|---|
| food24 (VP9 4K, 86.6 s) | 5.2 s | 9.1 s (**+3.9**) | 5.9 s | 7.2 s (+1.3) |
| traffic42 (AV1 4K, 21.7 s) | 5.9 s | 8.8 s (**+2.8**) | 6.9 s | 7.2 s (+0.3) |

- Retina decodes these clips as fast as FFmpeg or faster. Its **scene score costs 3–9× FFmpeg's**.
- On the 203 s Segovia clip, the full per-shot sheet is at parity: 33.5 s against 32.0 s.

**Tested and rejected as an alternative recipe:** putting `scale=320:-2` before `select` makes the scene score about 100×
cheaper. On Segovia it cut Retina's sheet from 33.5 s to 23.3 s, but it lost 3 of the 36 shots (1:15.7, 2:08.9,
2:34.2). The 4K score keeps all three shots.

**The `pr_read_credit` r1 outlier (1.42).** It came from a load spike during the A/B. Re-run alone:
- the whole command took **Retina 11.5 s against FFmpeg 16.5 s**;
- each stage was faster in Retina: decode 7.5 s against 12–15 s, decode + scale + drawtext 10–12 s against 15 s;
- Visual comparison showed the same 16 frames and times on both sheets. Only the `drawtext` font differed.

The per-command table is in §6.1.

### 6.1 Per command (slowest call of each CPU run; min of N; **bold** = Retina > 10 % slower)

| run:rep | clip (codec) | slowest call: what it does | in agent s | Retina CPU s | FFmpeg s | ratio | N | valid |
|---|---|---|---|---|---|---|---|---|
| fl_audio:1 | flamingos (VP9) | audio | 0.1 | 0.04 | 0.13 | 0.31 | 3 | yes |
| fl_audio:2 | flamingos (VP9) | audio | 0.1 | 0.04 | 0.12 | 0.33 | 3 | yes |
| surf15_audio:1 | surf-2015 (VP9) | audio | 2.7 | 0.81 | 1.50 | 0.54 | 3 | yes |
| surf15_audio:2 | surf-2015 (VP9) | audio | 1.4 | 0.68 | 0.47 | 1.45 | 3 | yes |
| t42_audio_stop:1 | traffic42 (AV1) | audio | 0.0 | 0.02 | 0.04 | 0.50 | 3 | yes |
| t42_audio_stop:2 | traffic42 (AV1) | audio | 0.1 | 0.03 | 0.04 | 0.75 | 3 | yes |
| food24_count_ingredients:1 | food24 (VP9) | scene select | 27.0 | 4.49 | 2.75 | **1.63** | 3 | yes |
| food24_count_ingredients:2 | food24 (VP9) | scene select | 46.2 | 5.02 | 4.59 | 1.09 | 3 | yes |
| t42_count_shots:1 | traffic42 (AV1) | scdet | 12.3 | 7.54 | 8.75 | 0.86 | 3 | yes |
| t42_count_shots:2 | traffic42 (AV1) | scene select | 32.9 | 10.68 | 8.10 | **1.32** | 3 | yes |
| d1_describe:1 | drone1 (VP9) | step select | 73.8 | 8.18 | 35.27 | 0.23 | 3 | yes |
| d1_describe:2 | drone1 (VP9) | step select | 27.0 | 10.23 | 37.54 | 0.27 | 3 | yes |
| fl_describe:1 | flamingos (VP9) | step select | 8.9 | 2.75 | 3.60 | 0.76 | 3 | yes |
| fl_describe:2 | flamingos (VP9) | step select | 11.7 | 2.20 | 3.26 | 0.67 | 3 | yes |
| ice_describe:1 | iceland (VP9) | step select | 19.4 | 6.16 | 6.34 | 0.97 | 3 | yes |
| ice_describe:2 | iceland (VP9) | step select, audio | 25.7 | 3.32 | 3.55 | 0.94 | 3 | yes |
| tr_describe:1 | train12 (VP9) | step select | 47.7 | 9.22 | 14.28 | 0.65 | 3 | yes |
| tr_describe:2 | train12 (VP9) | step select | 54.1 | 9.22 | 16.34 | 0.56 | 3 | yes |
| food24_edit_sugar:1 | food24 (VP9) | scene select | 53.3 | 12.26 | 9.44 | **1.30** | 3 | yes |
| food24_edit_sugar:2 | food24 (VP9) | scene select, seek | 40.5 | 9.88 | 5.22 | **1.89** | 3 | yes |
| d1_fade:1 | drone1 (VP9) | signalstats | 83.8 | 82.73 | 75.62 | 1.09 | 3 | yes |
| d1_fade:2 | drone1 (VP9) | signalstats | 120.2 | 47.97 | 55.10 | 0.87 | 2 | yes |
| kang_glitch:1 | wildlife21 (VP9) | scdet, blackdetect | 71.4 | 17.58 | 17.87 | 0.98 | 2 | yes |
| kang_glitch:2 | wildlife21 (VP9) | signalstats | 68.6 | 12.21 | 18.48 | 0.66 | 2 | yes |
| seg_white:1 | Xx-5LK-nin8 (VP9) | signalstats | 103.5 | 58.23 | 61.69 | 0.94 | 2 | yes |
| seg_white:2 | Xx-5LK-nin8 (VP9) | signalstats | 117.1 | 71.52 | 65.80 | 1.09 | 2 | yes |
| food24_read_card:1 | food24 (VP9) | step select | 4.3 | 2.05 | 13.73 | 0.15 | 2 | yes |
| food24_read_card:2 | food24 (VP9) | step select | 6.7 | 4.75 | 12.49 | 0.38 | 2 | yes |
| o95_read_place:1 | o95i0rBLUsI (VP9) | step select | 120.2 | 45.14 | 127.33 | 0.35 | 2 | yes |
| o95_read_place:2 | o95i0rBLUsI (VP9) | step select, seek, fps sheet | 98.8 | 110.53 | 173.53 | 0.64 | 2 | yes |
| pr_read_credit:1 | wU0SakpKJDk (VP9) | seek, fps sheet | 98.1 | 33.71 | 23.68 | **1.42** | 2 | yes |
| pr_read_credit:2 | wU0SakpKJDk (VP9) | seek, fps sheet | 21.8 | 4.52 | 4.73 | 0.96 | 2 | yes |
| seg_read_title:1 | Xx-5LK-nin8 (VP9) | fps sheet | 5.0 | 1.20 | 1.09 | **1.10** | 2 | yes |
| seg_read_title:2 | Xx-5LK-nin8 (VP9) | step select | 10.3 | 4.58 | 4.52 | 1.01 | 2 | yes |
| food24_when_title:1 | food24 (VP9) | fps sheet | 6.1 | 1.36 | 1.19 | **1.14** | 2 | yes |
| food24_when_title:2 | food24 (VP9) | step select | 12.4 | 1.44 | 1.94 | 0.74 | 2 | yes |
| pr_when_credit:1 | wU0SakpKJDk (VP9) | step select, seek | 42.4 | 11.64 | 17.43 | 0.67 | 2 | yes |
| pr_when_credit:2 | wU0SakpKJDk (VP9) | step select, seek | 53.1 | 7.03 | 18.46 | 0.38 | 2 | yes |
| seg_when_cathedral:1 | Xx-5LK-nin8 (VP9) | scene select | 120.2 | 46.04 | 35.24 | **1.31** | 2 | yes |
| seg_when_cathedral:2 | Xx-5LK-nin8 (VP9) | scene select | 120.2 | 27.81 | 29.45 | 0.94 | 2 | yes |
| tr_when_loco:1 | train12 (VP9) | step select | 44.0 | 5.39 | 12.44 | 0.43 | 2 | yes |
| tr_when_loco:2 | train12 (VP9) | step select | 31.1 | 3.01 | 9.33 | 0.32 | 2 | yes |
| coast_edit_last:1 | 4k-coast13 (VP9) | scdet, blackdetect | 54.6 | 15.53 | 22.87 | 0.68 | 2 | yes |
| coast_edit_last:2 | 4k-coast13 (VP9) | scdet, blackdetect | 100.0 | 12.69 | 21.34 | 0.59 | 2 | yes |

Calls ≥ 1 s on FFmpeg (39): Σ Retina 731 s, Σ FFmpeg 986 s, ratio 0.74; geometric mean 0.73; Retina slower by >10 %: 8, faster by >10 %: 21.

## 7. Where FFmpeg is ahead

The per-question table (§5) flags **24 questions**:
- **2 on accuracy;**
- **6 on tokens** (five of them also on wall time);
- **16 on wall time only.**

The possible explanations and alternatives below describe the measured builds, not retimed results.

To tell a slow tool from a slow model, compare three numbers:
- **tool / model**: the seconds per rep spent in tool calls and in the model, from the transcripts;
- **A/B**: the same slowest command, run alone with both tools (§6).

The wall ratio of a single question carries the load of the minute it ran in. Load reached 60–75 here; three
agents share each 8-CPU set. The calibration only corrects the median (§2). So a wall flag with a favourable A/B is
contention, not Retina.

### 7.1 Accuracy

| question | what happened | fix |
|---|---|---|
| `seg_describe` (CPU 1/2, FFmpeg 2/2, GPU 2/2) | r2 used only the 16-tile overview, one tile every 12.7 s. It never saw the street-level aqueduct shot at about 8–17 s, so it answered Alcázar → cathedral → aqueduct. Its tool time was 13 s. r1 ran the same recipe and was right. This is judgement on a sparse sheet, not a tool difference. | **Alternative recipe:** for "describe in order" or "which places, in what order", use the per-shot sheet (`select='eq(n\,0)+gt(scene\,0.1)'`), not the fixed-step overview. A step of D/16 misses shots shorter than the step. The per-shot sheet can be slower than FFmpeg on a CPU. |
| `surf15_read_music` (CPU 1/2) | r1 read "Ali" in a 3× crop, then replaced it from memory: *"In the enlarged crop the word 'All' looks a bit like 'Ali', but the track by The Hours is called 'All In The Jungle'"*. r2 kept what it read and was right. The tool output was correct both times. | **SKILL**, Small text: "Copy the text exactly as it appears, even if it looks like a typo; never correct a name from memory." |

### 7.2 Tokens

| question | ratio | diagnosis | fix |
|---|---|---|---|
| `surf15_audio` | tok 1.27, wall 2.00 | r1 printed `astats` once per audio frame: 114 KB, which Claude Code saved to a file. It then needed 2 more `awk` calls to read it (68 k tokens). r2 did the same job in 3 calls (43 k). Tool time was 2–4 s per rep; the gap is model time (16 s against 9 s). FFmpeg answered in 2 calls. A/B: 0.54 and 1.45 on calls under 1.5 s. | **Alternative recipe:** add "Level over time, one line per second: `-af asetnsamples=n=48000,astats=metadata=1:reset=1,ametadata=print:key=lavfi.astats.Overall.RMS_level:file=-`". This is the command r2 found by itself. |
| `t42_count_shots` | tok 1.30, wall 1.12 | Both reps ran the "Cuts and black" one-liner, which prints the banner, mapping and per-cut log (`tail -30`). They then re-ran it filtered (`awk`, or `metadata=print`). r2 also built a per-shot sheet, which is the scene `select` on AV1: A/B **1.32**. `scdet` itself: 0.86. FFmpeg's arm took 3 calls. | **Alternative recipe:** make the cuts recipe print only the times (`-v error … scdet=threshold=10,metadata=print:key=lavfi.scd.time:file=-`, as the "Exact time of a cut" recipe already does). |
| `o95_read_place` | tok 1.22, wall 2.01 | Both reps built large sheets over the whole 283 s, 50 fps 4K clip: an 8×8 sheet at a 5 s step, then a 4 s step. Each exceeded Claude Code's 120 s foreground limit and was moved to the background, so the agent spent turns working around it. A/B: Retina **45–111 s** against FFmpeg 127–174 s (0.35–0.64), so Retina is faster but still over 120 s at the run's load. The clip has a key frame every 5.9 s (49 in all). | **Alternative recipe:** "Long clips (over 2 min): take the overview from key frames, `-skip_frame nokey -i in.mp4`". It takes 49 decoded frames instead of 14,180 and the tile times stay exact. `analyze` already does this for long videos. **Retina:** none needed for the tool; it already wins this command. |
| `seg_read_title` | tok 1.34, wall 2.29 | Tool time 8–17 s against 4 s. r2 took 9 calls and 4 images: two crops guessed from a 1.5 s-step sheet missed the text, and it answered from the sheet. r1 answered "Segovia" (the opening logo, accepted by the correction). A/B: 1.01–1.10 on 1–5 s calls, so this is model iteration. | **SKILL**, Small text: "crop generously first (half the frame around the text), then tighten". |
| `coast_edit_last` | tok 1.11 (wall 0.66) | r2 cut `-ss 96.04 -to 101.80` and checked it. It got 139 frames, including the next shot's first frame, then re-cut with `-frames:v 138` (125 k tokens; r1 used 81 k). **FFmpeg writes the same 139 frames** (checked), so the extra iteration is the model's. But see the compatibility finding in the next column. | **Alternative recipe:** "cut one shot: `-ss <cut in> -frames:v N`, with N = (cut out − cut in) × fps, rounded down". **Compatibility bug found (ff49968):** with *output* `-ss` (`-i X -ss 96.04 -t 2 out.mp4`), Retina's MP4 starts at **96.054 s**; FFmpeg's starts at 0. With input `-ss`, both start at 0. Fix: with output `-ss` and no `-copyts`, rebase output timestamps to 0. |
| `kang_glitch` | tok 1.04, wall 4.02 | Tokens are about level (69 k against 66 k; 6 calls against 4). On wall time, its full-clip scans took 53–71 s inside the agent, at load 69–73. The same commands alone take **Retina 12–18 s against FFmpeg 18–18.5 s** (0.66–0.98), so the wall gap is contention. The agent ran 2–3 full 4K decodes: YAVG, then the detectors twice. | **Alternative recipe:** "one pass for several detectors: `scdet,blackdetect,freezedetect` and `signalstats` in one filtergraph, `metadata=print:file=-`". |

### 7.3 Wall time only

In 16 of the 24 flagged questions, FFmpeg is ahead only on calibrated wall time. The tables below also list `t42_count_shots` and `surf15_audio` again; they are diagnosed in §7.2.

**The tool is slower: 3 questions involving scene scores.**

| question | cal. wall | tool / model, s per rep (CPU vs FFmpeg) | A/B | diagnosis |
|---|---|---|---|---|
| `food24_count_ingredients` | 1.06 | 28/47 · 8/11 vs 30/50 · 8/8 | **1.09–1.63** | Scene `select` sheet; the scene score is slow. |
| `food24_edit_sugar` | 1.30 | 98/97 · 13/19 vs 119/33 · 16/20 | **1.30–1.89** | Scene `select` sheets, two per rep. |
| `seg_when_cathedral` | 1.07 | 271/323 · 16/18 vs 299/282 · 29/20 | 0.94–**1.31** | A scene sheet over 203 s of 4K went past 120 s into the background, and the agent then sat in wait loops (`until [ -s sheet.png ]`). FFmpeg did the same. |

**Decode-bound: parity with FFmpeg, 2 questions.**

| question | cal. wall | tool / model, s per rep (CPU vs FFmpeg) | A/B | diagnosis |
|---|---|---|---|---|
| `d1_fade` | 1.12 | 157/151 · 11/52 vs 138/184 · 24/9 | 0.87–1.09 | Full YAVG scan of 114 s at 4K 50 fps; r1 ran it twice. Alternative: save the scan once (`… \| tee yavg.txt`) and query the file. Retina: VP9 decode speed. |
| `seg_white` | 1.40 | 104/117 · 7/10 vs 75/86 · 9/11 | 0.94–1.09 | One full YAVG scan of 203 s at 4K. In the frozen run, FFmpeg used a numpy pipe at lower load. Retina: VP9 decode speed. |

**Retina's command is faster in the A/B: contention or model time, 11 questions** (plus the 2 from §7.2).

| question | cal. wall | tool / model, s per rep (CPU vs FFmpeg) | A/B | diagnosis |
|---|---|---|---|---|
| `pr_read_credit` | 3.73 | 99/22 · 9/8 vs 7/11 · 13/9 | 0.70 re-measured (11.5 s against 16.5 s), 0.96 | r1's 40 s `fps` sheet took 98 s inside the agent at load 70. **Filter order:** run `fps`/`select` on timestamps *before* per-frame filters that keep the timestamp (`scale`, `drawtext`, `crop`): `fps` first takes 7.6 s, `scale,drawtext` first 10–12 s. |
| `food24_read_card` | 3.43 | 5/8 · 150/11 vs 10/14 · 12/18 | 0.15–0.38 | r1 waited **135 s for the first API response** (§2). |
| `ice_describe` | 1.58 | 20/26 · 11/10 vs 12/11 · 10/12 | 0.94–0.97 | The 3–7 s commands took 20–26 s inside the agent (load 30–70). |
| `food24_when_title` | 1.28 | 9/19 · 9/9 vs 9/7 · 12/11 | 0.74–1.14 | 1–3 s calls, 18–29 s runs. |
| `fl_describe` | 1.15 | 9/12 · 13/11 vs 13/8 · 12/9 | 0.67–0.76 | Short runs. |
| `tr_when_loco` | 1.06 | 57/40 · 9/8 vs 27/62 · 12/14 | 0.32–0.43 | Load: 63–75. |
| `d1_describe` | 1.02 | 74/27 · 14/10 vs 32/75 · 13/12 | 0.23–0.27 | r1's sheet took 74 s inside the agent, against 8 s alone. |
| `tr_describe` | 1.02 | 48/55 · 11/19 vs 42/65 · 18/15 | 0.56–0.65 | Contention. |
| `pr_when_credit` | 1.01 | 53/63 · 9/10 vs 74/46 · 9/14 | 0.38–0.67 | Contention. |
| `t42_count_shots` | 1.12 | see §7.2 | | |
| `fl_audio` | 1.17 | 0/0 · 6/11 vs 0/1 · 7/8 | 0.31–0.33 | No tool time; 1–2 s of model-latency noise. |
| `t42_audio_stop` | 1.28 | 0/0 · 7/9 vs 0/1 · 6/6 | 0.50–0.75 | Same: no tool time, model-latency noise. |
| `surf15_audio` | 2.00 | see §7.2 | | |

**Sources of extra work in this build:**
- **Scene score speed** (`select … scene`). On 4K it costs Retina 2.8–3.9 s more than plain decoding; it costs
  FFmpeg 0.3–1.3 s.
  - Affects 4 questions (`food24_count_ingredients`, `food24_edit_sugar`, `seg_when_cathedral`,
    `t42_count_shots`), and `seg_describe` if the per-shot recipe above is used.
- **Filter order.** Moving timestamp-only frame dropping (`fps`, and `select` on `t`/`n`) above filters that keep the
  timestamp would avoid scaling or drawing on dropped frames: `scale,drawtext,fps` would cost what
  `fps,scale` costs.
- **Output `-ss` should rebase to 0** (the compatibility bug in §7.2).
- **VP9 4K CPU decode speed.** Full-clip scans are at parity with FFmpeg: 0.87–1.09 on drone1/Segovia. This is
  significant for full scans (`seg_white`, `d1_fade`).

**Alternative recipes not measured in this run:**
- per-shot sheet for order questions;
- copy text as read;
- crop wide, then tighten;
- one-second level recipe;
- cut times only;
- key-frame overview for long clips;
- one pass for several detectors;
- `tee` a full scan;
- `-frames:v N` for an exact shot cut.
- The silence-count recipe fails in both sandboxes because they lack `grep`; `awk` is available.

## 8. Labels and harness notes

**Corrected verdicts.** CPU runs on the six questions with label corrections
were scored against the same corrected answers as in r2:

| run | scorer | corrected | why |
|---|---|---|---|
| seg_read_title r1 | ✗ | ✓ | "Segovia" (the opening logo) is a valid title |
| seg_describe r1 | ✗ | ✓ | Alcázar aerial at 0 s, then aqueduct (~8 s), castle, cathedral: an order starting with the opening aerial is valid |
| seg_describe r2 | ✗ | **✗ (kept)** | Never shows the street-level aqueduct; cathedral before aqueduct |
| o95_read_place r1, r2 | ✗ | ✓ | "Las Flores", the second caption (3.84–5.5 s), as FFmpeg's corrected answers |
| pr_read_credit r2 | ✗ | ✓ | "Edition by Pineapple Surf", the second credit |
| pr_when_credit r1, r2 | ✗ | ✓ | ~202.6 s, the second credit's time, as FFmpeg r2's corrected answer |
| surf25_count_shots r1, r2 | ✗ | ✓ | 6 shots, the corrected answer (both reps found the 40.40 s jump cut) |

**`duck_when_strand`.**
- CPU 0/2: r1 answered 6.8 s and r2 14.4 s; the truth is 4.2–5.0 s.
- FFmpeg 0/2, GPU r2 1/2.
- Model judgement on a sparse overview, as in r2.

**No `grep` in either sandbox.** The agent first tried `grep` in:
- 25 of the 90 CPU runs;
- 21 of r2's runs;
- 43 of the frozen FFmpeg runs.

It costs both arms; FFmpeg's guide uses `grep` 6 times, the CPU guide once.

## 9. Caveats

1. **Wall time is the weak claim.**
   - The calibrated ratio's 95 % interval includes 1 once the calibration uncertainty is resampled: 0.87
     [0.64, 1.24], P(≤ 1) = 78 %.
   - The calibration ratios themselves run from 0.59 to 2.52.
   - The A/B is the stronger evidence on tool speed: Σ 0.74 over 39 calls, measured under the same load. Model
     time is equal in every arm.
   - The point estimate alone does not establish a wall-time gain.
2. **The load was heavy and moved** from 10 to 75 during the run. FFmpeg's interleaved calibration carries the same
   load, but only 10 runs of it.
3. **The CPU guide differs from r2's.** So "CPU vs GPU" mixes two changes: the GPU, and the skill. The wall time
   split is clean: model time is equal and tool time falls 4.5×. The tokens (+8 %) may be the skill or noise.
4. **Hand verdicts.** Of 9 manual verdicts on corrected questions, the corrections followed those applied
   to FFmpeg’s answers, and one ✗ remained. On the raw scorer (frozen labels) the result is 85.6 % against 83.3 %, so
   the accuracy verdict does not depend on them.
5. **The A/B runs commands outside the sandbox**, with the same binaries, clip, CPUs and arguments.
   Without bwrap, nothing else changes.
6. **Reps:** 2 per question.
7. **The 8-thread budget is the harness's.** Each run gets 8 logical CPUs, shared with two other agents, exactly as
   in the frozen run. It is not 8 dedicated threads.
8. **Unchanged:**
   - the question set (`8e1b6d61…`), the FFmpeg guide (`20edff8e…`), the scorer, label corrections;
   - `claude-sonnet-5-5`, Claude Code 2.1.341, the system prompt, the 600 s limit.
   - The 29 held-out clips were never opened.
