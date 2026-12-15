# Long videos: coverage, speed and memory (2026-12-13)

Comparison of `fb5099d` and `ff49968`.

## Result

| | `fb5099d` | `ff49968` |
|---|---|---|
| `analyze` default, 49 min 720p AV1 | **146 s, 19,605 of 73,832 frames decoded** (silently); 4 sheets of the first 13 min | **2.6 s**, key frames only, 4 sheets of 16 tiles over the whole video, 8,961 of 12,000 tokens |
| same, every frame (`--scan full` here) | (with the AV1 fix below) 417 s, **1 of 4 sheets fit**, manifest 9,269 tokens (276-shot list) | 272 s, **4 of 4 sheets**, shot list in `shots.json`, manifest 1,461 tokens |
| `analyze --budget-tokens 1500 / 3000`, 284 s 720p clip | **0 of 4 sheets**, one keyframe | one reduced sheet (4 / 16 tiles) + note `--budget-tokens 9400 shows them all` (verified) |
| `info --json`, 49 min | 21.6 KB: 524 silences + 525 active spans inline | summary: counts, `silent_pct`, `longest_silence_s`, the 8 longest of each; `--audio-lists` for all |
| 33 min 4K VP9 (a dev clip x7) | (not run: minutes) | 5.8 s, 64 tiles |

Times: `RETINA_THREADS=4 RETINA_HWDEC=none`, host load 13-25 from other jobs (so wall times are
indicative; the frame counts are not).

## 2026-12-15: key-frame scans, CPU or GPU

The times above are with the GPU off. With the default `-hwaccel auto` the same `analyze` took
6.6 s, because `auto` sent AV1 to NVDEC, which spends 12 to 25 ms on each key frame whatever its
size. `auto` now keeps scans of key frames on the CPU, except HEVC above 1080p with fewer than
6 threads. Measured interleaved, 3 runs each, medians, on the same PC (RTX 5080, load 6 to 10).
The 16 min files are 30 s of a development clip encoded with NVENC (a key frame every 2.5 s)
and joined 32 times.

| `analyze` of | CPU, 4 threads | CPU, 16 threads | NVDEC | `auto` before | `auto` now (16 threads) |
|---|---|---|---|---|---|
| 49 min 720p AV1 | 2.7 s | 2.8 s | 6.7 s | 6.7 s | 2.7 s |
| 16 min 720p AV1 | 1.0 s | 0.6 s | 7.6 s | 7.6 s | 0.6 s |
| 16 min 720p H.264 | 2.2 s | 0.8 s | 5.8 s | 5.8 s | 0.8 s |
| 16 min 720p HEVC | 1.2 s | 0.9 s | 6.0 s | 6.0 s | 0.9 s |
| 16 min 4K AV1 | 10.7 s | 11.2 s | 12.1 s | 12.1 s | 11.2 s |
| 16 min 4K H.264 | 10.4 s | 10.7 s | 10.3 s | 10.3 s | 10.7 s |
| 16 min 4K HEVC | 19.4 s | 8.8 s | 10.5 s | 10.3 s | 8.8 s |
| 33 min 4K VP9 | 4.3 s | 3.1 s | not run | 3.0 s | 3.0 s |

The overview recipe (`select`, `scale`, `tile=4x4`) on the 49 min file: 0.8 s.

## FFmpeg commands on the same file

The native commands (`analyze`, `info`, `sheet`, `inspect`, `audio`, `qa`) and the
FFmpeg command line share the binary. The [skill](../../skills/retina/SKILL.md) uses the latter:

- The SKILL overview recipe (`select='isnan(prev_selected_t)+gte(t-prev_selected_t,STEP)'...tile=4x4`)
  takes **1.0 s** on the 49 min file: `select` skips unused frames.
- `silencedetect` prints FFmpeg's lines: 1,048 lines, 77 KB on the 49 min file. That is the FFmpeg
  contract; the skill has a one-line recipe that prints the count
  and the 5 longest silences (checked: 524 silences, longest 3.69 s at 1344.7 s, same as `info`).

## What affects coverage

### 1. AV1: a slow consumer caused silent frame loss

`analyze` of the 49 min AV1 file decoded 19,605 / 19,604 / 19,578 of 73,832 frames in three runs
(note: "The container lists 73832 frames but 19605 were decoded"), with and without mapping threads
(`RETINA_AV1_PAR=0`). A decode-only run (fast consumer) got all 73,832; a 15 min stream-copy cut got all
its frames. Instrumented `decode.rs`: runs 4, 5, 6, 8, 9, 10 ended with *"AV1 decoder failed on
damaged data: the AV1 worker timed out"*. `Av1Worker::read_response` gives the worker 30 s per
packet (`AV1_PACKET_TIMEOUT`), and that clock kept running while the parent itself was blocked
handing a picture on: `decode.rs` holds a run back while the decoded-frame buffer is over budget
and the consumer (the scan) is on an earlier run. A long scan holds later runs back for minutes.
The timeout is turned into a panic, which `decode.rs` treats as a damaged stream: the run ends and
every later frame is dropped by the strictly-ascending rule, with no error.

In `media/codec.rs`, the time spent handling a message (sink, mapping, `ring.enter`) is added
to the deadline, and a timeout while mapping threads still hold ring pictures (`RingDone::busy`)
restarts the wait (the worker waits for those slots; 16 threads give a span of 10 against 8 ring
slots). A worker that sends nothing while the parent holds nothing still fails after 30 s.

Test `codecs::av1_slow_consumer_is_not_a_worker_timeout`: `RETINA_DEV_AV1_TIMEOUT_MS=150`
and `RETINA_DEV_AV1_MAP_DELAY_MS=400` (including the in-thread mapping path), 4 and
16 threads with mapping threads, 4 without. With an unadjusted deadline: 14 / 14 / 8 of 72
frames; adjusted: 72 / 72 / 72, framemd5 identical to 1 thread. With the adjustment the 49 min analyze
decodes all 73,832 frames.

### 2. How shot lists affect the token budget

With every frame decoded, the 49 min file has 276 shots; their list in the manifest is ~8k tokens,
so 1 of 4 sheets fit in 12,000 (the report's talk had 0 of 4). Fit order is now: events without
an image, `units`, crops, audio lists, **a shot list of more than 64 shots goes to `shots.json`**
(`shots_total`, `shots_file` stay; notes point to it), then sheets. 49 min, `--scan full`: 4 of 4
sheets, manifest 1,461 tokens.

### 3. Reduced sheets and minimum budgets

`choose()`: when no sheet fits, one smaller sheet stands in (`reduced_sheet`): 16, 12, 9, 8, 6 or
4 tiles evenly chosen from all sheets, at 320/256/208 px, then 160 px. From 2 minutes on the
sheet takes priority over event images. On a shorter clip the event crop comes first and the
sheet shrinks to fit the remaining budget. Giving the sheet priority on a 3 s clip with a
924-token budget lost the magenta-flash crop in
`cli::gameplay_colour_flashes_and_pop_in_are_found_under_a_moving_camera`. Only when four 160 px tiles do not
fit does the old whole-frame fallback apply; transcript sheets (terminal recordings) are not grids
and keep the old fallback. After fitting, if the overview is cut down
(fewer sheets or tiles than at a 400k budget, or reduced), the smallest budget (to within a
quarter) that shows every tile is searched, with the note in place, and named:
"`--budget-tokens 9400` shows them all; `retina sheet <video> --window a..b` shows any range in
full". Checked: 9400 shows 4 sheets / 49 tiles on that clip.

### 4. Fast path: key frames only (`--scan auto|full|keys`)

`auto` (default) reads only key frames from 15 min on (unless `--motion`, `--profile ui` or
`--profile gameplay`: a screen recording or game capture asked for by name is read for its short
events), every frame below. Keys
mode: the key frames (at most 1500, evenly chosen) plus, where two are more than 2 x max(dur/256,
2 s) apart, a frame every such gap (at most 512), decoded at 64 px grey to compare neighbours
(> 12 grey levels = the picture changed). One tile per scene when there are at most 64 scenes
(more for long ones), otherwise the frame read nearest 64 evenly spaced times; up to 4 sheets of
16 (`kind: keyframes`). No events, exact cuts or stutters; `summary` says what was read
("Read at 312 frames (312 key frames), about one every 9.5 s ..."), a note says what can be
missed and how to zoom (`sheet --window`, `inspect --at`, `--scan full`), and `coverage` counts
scenes without a tile. Sheets checked by eye: sharp tiles, times burned in, the
whole 49 minutes covered.

The 12-grey-level threshold only decides the scene count and the per-scene layout. On the dev
video (moving footage, key frames 9.5 s apart) the neighbour differences are P5 11.2, P50 37.2,
P90 67.9 grey levels (295 of 311 pairs > 12); on the synthetic talk below it counts exactly the 76
slide changes of 77 slides and none of the speaker's sway (asserted in the test).

### 5. Audio lists

`info --json` and the `analyze` manifest list the **8 longest** silences and active spans (in time
order) when there are more, with `silences_total`, `active_segments_total`, `longest_silence_s` and
`silent_pct`; `info --audio-lists` and `retina audio --json` list every span. 49 min: `info --json`
21.6 KB -> ~3 KB.

## Tests

- `crates/retina/tests/long_video.rs` (always runs, ~18 s): a 32 min talk made with Retina
  (320x180, 4 fps, a slide every 25 s, a swaying speaker, a key frame every 5 s; speech 4.2 s on /
  1.7 s off as 8 kHz FLAC). Checks `info --json` < 6 KB with the summary and `--audio-lists` with
  every span; default `analyze` reads ~384 frames, 64 tiles, no two in one slide, no gap over a
  minute, within 12,000 tokens; `--budget-tokens 1500` gives one reduced sheet and a named budget
  that shows all 64 tiles; `--scan full` at 1500/3000/6000 never loses the overview, moves the
  77-shot list to `shots.json` and names a larger budget when tiles are missing.
- `long_dev_footage_is_read_at_key_frames_inside_the_default_budget` (`--ignored`, needs
  `RETINA_FOOTAGE`): dev clip `o95i0rBLUsI` x7 by stream copy (33 min 4K VP9): 64 tiles, within
  budget, < 120 s (14 s here).
- `codecs::av1_slow_consumer_is_not_a_worker_timeout` (above).

## Limits and edge cases

- AV1 deadline: a hung worker still fails after 30 s when the parent holds nothing; time is only
  added for message handling, and the restart while `ring.busy()` needs mapping jobs in flight,
  which end when the consumer progresses or aborts (`decode.rs` sets `abort` on error or stop).
- Key-frame mode on a stream with no sync-sample table: frame 0 plus fillers every max(dur/256, 2 s),
  at most 512, decoded from the start in one run: correct, as slow as a decode without the scan.
- A truncated file: only frames that decoded are tiled (`got`), so rendering never asks for a lost one.
- Short clips: the reduced sheet does not displace event crops below 2 minutes.
  A transcript overview (terminal) is not a grid and keeps the
  old whole-frame fallback, so "never zero sheets" holds for grid overviews only.
- `--scan auto` changes the default for >= 15 min inputs without `--profile ui|gameplay`: events,
  exact cuts and stutters are not reported there unless `--scan full` (the note and summary say so).
- `info --json` field change: `silences`/`active_segments` are the 8 longest when there are more
  (with `_total`); a parser that needs every span uses `--audio-lists` or `retina audio --json`.
- A file with no audio keeps `null` for its audio summary.

## Remaining costs

- Full-scan speed itself (417 s for 49 min at 4 threads on a loaded host) is unchanged; the default
  avoids it from 15 min on.
- The 1.6 GB peak while rendering 64 tiles of a 4K source (native frames fetched for the sheet) is
  still a cost of fetching full frames.
