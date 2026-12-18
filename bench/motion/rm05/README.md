# RM-05 synthetic controls and acceptance criteria

These scenes belong to [Retina Motion RM-05](../../../docs/retina-motion.md#rm-05--query-a-recording-within-a-budget). Code draws them (`crates/retina/src/motion/rm05.rs`) and Retina's own H.264 encoder writes them. Nothing is recorded from a real application, nothing here is a demonstration, and no result here is a performance claim.

```sh
retina gen --scenario motion-rm05 --seed 1 --out rm05
retina motion index rm05/portfolio-run-02
retina motion query --request rm05/request.json --out evidence --json
```

This file, the scenes, their truth, the matching rules and the acceptance criteria were committed before `motion index` and `motion query` were written. The criteria below are not relaxed after the evaluation.

## What the commands get, and what they never get

Each scene writes:

- `rm05/<scene>/clip.mp4`: H.264 (OpenH264, QP 18, I and P pictures) with explicit timestamps in 1/90000 ticks.
- `rm05/<scene>/session.json` and, for trace scenes, `events.jsonl`: a `motion/0.1` session with neutral region boxes (the drawn box at the first frame) and the trace object a region shows. `bare-vfr-reorder` is a video alone.
- `rm05/request.json`: the evidence request of the roadmap example. It names a session, an action, a region, what to include and a budget; it holds no expected result.
- `rm05/labels/<scene>.json` and `rm05/labels/index.json`: the truth, for evaluation only. No session references them and no command reads them.

The truth of a scene: the stored timestamp of every display slot (`per_frame[k].pts`), the slot each stored picture shows (`stored_slot`), what was drawn (scroll offset, the title's presence, card boxes), the slots whose drawn picture differs from the one before (`changing_runs`) or repeats it (`quiet_runs`), the true media frame of each action, the true frames of each animation run, the defects, holds and timing gaps. `Case::draw(k)` in the renderer redraws any slot for a pixel comparison.

## Scenes

| Scene | Size, frames | Timing | What happens | Truth |
| --- | --- | --- | --- | --- |
| `portfolio-run-02` | 640x360, 600 | 30 fps, key frame every 60 | A textured page scrolls down 4 px a frame from slot 30, reverses at slot 450 and stops at slot 570, under a screen-fixed title bar (`title`, 240x48 at 40,16). The bar is not drawn at slots 454 to 456. The trace (`realtime_device`, a monotonic clock 3.2 s ahead of the media) marks `scroll-start`, `reverse-scroll-1` and `scroll-stop`, a press and release on `page`, and two runs of `page.scroll` (the first interrupted by the reversal). Two anchors. | `reverse-scroll-1` at slot 450 (15.0 s); title missing over [454, 457) |
| `repeat-overlap` | 320x180, 150 | 30 fps fixed step, key frame every 30 | `card.open` runs `1` (number, slots 10 to 30) and `"1"` (string, 60 to 80) move the card; `toast.show` runs `2` and `"2"` overlap (90 to 120 and 100 to 130); `card.close` run 4 is interrupted at 142 by `card.open` run 5, which never ends. Two anchors. | each run's slots and status |
| `bare-vfr-reorder` | 320x180, 90 | spacings of 1/60 to 1/15 s, first picture at 0.25 s, neighbours stored in swapped order within each group | A card moves 3 px a frame. No session. | timestamps, stored order |
| `quiet-gaps` | 320x180, 180 | 30 fps with three frames missing after slot 160 | The card moves (10 to 40), rests (40 to 100), moves down with a six-frame hold (101 to 137), moves right and jumps 30 px at slot 141, rests, then moves after the timing gap. No trace. | changing and quiet runs, the jump at 141, the hold, the gap |
| `anchors-contradictory`, `anchors-one` | 320x180, 60 | 30 fps | A moving card and a marker `tap-1` at the media's 1.0 s; three anchors that contradict each other, or one anchor. | `tap-1` cannot be placed |

## Matching rules

- **Slot.** An evidence image matches display slot `k` when its `pos` is `k`, its `pts` equals `per_frame[k].pts`, and its pixels at the reported crop match `Case::draw(k)` at the same coordinates: mean absolute luma error at most 4 (H.264 at QP 18), and, when slot `k - 1` or `k + 1` draws a different picture there, an error against `k` under half the error against that neighbour. An overview image is compared with `draw(k)` scaled to the overview's size with the same box filter. The image on disk is decoded independently of the report.
- **Shown.** A defect or an interval is shown when at least one matching evidence image has `pos` inside it.
- **Placed.** An action moment is placed correctly when its frames contain the truth's media frame. A run moment matches the truth run with the same animation and the same typed run id (`1` is not `"1"`), and its frames contain the run's slots from start to end (the start alone for a run without an end).
- **Budget.** Counted on disk, independently of the report: the number of image files in the output directory and the sum of their sizes. `evidence.json` is metadata, counted apart.

## Acceptance criteria

1. **Roadmap request.** `retina motion query --request rm05/request.json` exits 0, writes at most 3 images and at most 750,000 bytes of images, and shows the title's missing interval [454, 457).
2. **Reuse.** After `motion index`, a second query from a new process reports the index `fresh`, no detector work (`detector_s` 0), and decodes at most the samples from the key frame before the window to the window's end: for the roadmap request at most 60 + 23 samples, under 25 % of the 600 frames. The index file is unchanged by the query (same bytes).
3. **Invalidation.** Each of these makes the next query refuse the index (exit 4) with its own reason, and `motion index` makes it fresh again: a same-size edit of one byte of the media; an edit of the manifest; an edit, a removal and an addition of the trace; another analysis setting (`--method`, `--max-side`, `--target`); an index whose format or algorithm version differs.
4. **Budgets.** For every scene query in a grid of `max_images` 0, 1, 2, 3, 5 and `max_bytes` 0, 1, the exact size of the first image, the exact sum of the first two, and 10^9: the images on disk never exceed either limit, the report's counts and bytes equal what is on disk, zero writes no image, and an exact budget admits the image that fills it exactly.
5. **Pixels, order and time.** Every evidence image of every query matches its slot (rules above), images of one sequence are in ascending display order, and every listed gap between consecutive images of a sequence is a real gap: frames not shown or a timing gap of the media.
6. **Typed and overlapping runs.** In `repeat-overlap`, `--animation card.open --instance 1` and `--instance '"1"'` give one moment each, with different keys, and each contains its own run's slots and no slot of the other's; the overlapping `toast.show` runs `2` and `"2"` stay two moments.
7. **No trace, no placement.** Time and frame queries work on `bare-vfr-reorder` and `quiet-gaps`. An action query on a session without a trace is refused (exit 2) with the reason. In `anchors-contradictory` and `anchors-one`, `--action tap-1` gives an `unplaced` moment with its reason and no image is attributed to it.
8. **Reserve.** On `quiet-gaps`, a whole-recording query with 4 images includes at least one image from a transition that raised no alert, whenever the index lists such a transition.
9. **Safety.** A truncated, bit-flipped, oversized, wrong-version or internally inconsistent index is refused (exit 4) without a crash or an output; a request whose session path leaves its directory is refused (exit 2); an existing `--out` is refused and left unchanged; an index path that is an input is refused.
10. **Honest coverage.** For every moment, the frames shown are counted against the frames in its window, and equal the distinct `pos` of its evidence images; every candidate image not written is listed with a reason, and `next_window` names a window when anything was omitted.

The development set is seed 1; there is no held-out seed. RM-12 owns the blind comparison.

## Measurement scene

`long-run-720p` (1280x720, 1800 frames at 30 fps, a key frame every 60) repeats the portfolio flow over 60 s, with the reversal at 55 s and the title missing over slots [1654, 1657). It was added after the criteria above, for measuring a late window on a larger recording only. No criterion uses it, and `tests/motion_query.rs` does not generate it.

## Evaluation

`python3 scripts/motion_rm05_eval.py --retina BUILD --work DIR` generates the set, indexes every scene twice (the second run must reuse the index), runs each query below twice as new processes, and counts the images and bytes each one left on disk. Wall time, CPU time and peak RSS are those of each process (`wait4`). The run below used the release build of `c4b105f` on Linux x86-64 (16 threads), under a cap of 10 threads and 8 GiB, at load average 9 to 11 from other work. The times are therefore indicative only, not publishable timings. The frame counts, sizes and coverage do not depend on the load.

### Building and reusing the index

| Scene | Frames | Build: wall s, CPU s, peak RSS MiB | Decoded frames (3 passes) | Index bytes | Reuse: wall s, CPU s |
| --- | --- | --- | --- | --- | --- |
| `portfolio-run-02` | 600 (640x360) | 8.9, 59.8, 243 | 1,800 | 56,791 | 0.003, 0.003 |
| `long-run-720p` | 1,800 (1280x720) | 33.9, 192.9, 515 | 5,400 | 174,107 | 0.005, 0.006 |
| `repeat-overlap` | 150 | 1.2, 8.1, 166 | 450 | 26,592 | 0.002, 0.002 |
| `quiet-gaps` | 180 | 1.2, 8.0, 171 | 540 | 18,253 | 0.002, 0.002 |
| `anchors-contradictory` | 60 | 0.5, 3.5, 96 | 180 | 7,192 | 0.002, 0.003 |
| `anchors-one` | 60 | 0.5, 3.5, 97 | 180 | 7,254 | 0.002, 0.002 |
| `bare-vfr-reorder` | 90 | 0.4, 1.9, 119 | 270 | 14,069 | 0.002, 0.002 |

`motion track` is most of the build (for `long-run-720p`, 32 of its 34 wall seconds). One decode of every frame alone (`motion cadence`, for scale) took 0.19 CPU seconds on `portfolio-run-02` and 4.1 on `long-run-720p`.

### Queries

Each query ran twice, each time as a new process, with identical results. Decoded samples are those the decoder's plan reads for the frames shown, from the key picture before each. Frames, alerts and transitions are counted as shown against those in each moment's window, as `coverage` reports them.

| Query | Arguments | CPU s | Peak RSS MiB | Decoded samples | Images | Image bytes | Frames shown | Alerts shown | Transitions shown (without alerts) | Omitted | Next window |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| roadmap request | `--request request.json` | 0.12 | 55 | 40 of 600 | 3 of 3 | 133,309 of 750,000 | 3 of 24 | 1 of 1 | 1 of 1 (0 of 0) | 22 | [442, 460) |
| late window, 720p | `long-run-720p --action reverse-scroll-1 --region title`, 3 images, 750,000 bytes | 0.18 to 0.21 | 113 to 118 | 40 of 1800 | 3 of 3 | 135,873 of 750,000 | 3 of 24 | 1 of 1 | 1 of 1 (0 of 0) | 22 | [1642, 1660) |
| late time window, 720p | `long-run-720p --window 57.0..58.0`, 4 images, 2,000,000 bytes | 2.22 | 125 | 49 of 1800 | 3 of 4 | 1,589,983 of 2,000,000 | 2 of 31 | 0 of 0 | 1 of 1 (0 of 0) | 29 | [1712, 1728) |
| late time window | `portfolio-run-02 --window 18.0..18.5`, 4 images | 0.46 | 54 | 16 of 600 | 4 of 4 | 671,119 of 2,000,000 | 3 of 16 | 0 of 0 | 1 of 1 (0 of 0) | 13 | [543, 556) |
| late frames, region | `portfolio-run-02 --frames 560..580 --region title`, 6 images, 400,000 bytes | 0.12 | 56 | 40 of 600 | 6 of 6 | 224,105 of 400,000 | 5 of 20 | 0 of 0 | 1 of 1 (0 of 0) | 15 | [565, 580) |
| run `1` | `repeat-overlap --animation card.open --instance 1`, 4 images | 0.05 | 45 | 28 of 150 | 4 of 4 | 91,927 | 3 of 22 | 0 of 0 | 1 of 1 (1 of 1) | 19 | [12, 28) |
| run `"1"` | `--instance '"1"'`, 4 images | 0.05 | 38 to 44 | 48 of 150 | 4 of 4 | 91,874 | 3 of 22 | 0 of 0 | 1 of 1 (1 of 1) | 19 | [62, 78) |
| overlapping runs | `repeat-overlap --animation toast.show`, 6 images | 0.04 | 43 | 50 of 150 | 6 of 6 | 96,013 | 5 of 32 and 2 of 32 | 0 of 0 | 1 of 1 each (1 of 1 each) | 37 | [92, 110) |
| whole recording | `quiet-gaps`, 4 images | 0.13 to 0.14 | 44 | 48 of 180 | 4 of 4 | 132,197 | 4 of 180 | 3 of 3 | 3 of 4 (1 of 2) | 184 | [159, 163) |
| quiet window | `quiet-gaps --window 1.5..3.0`, 3 images | 0.14 to 0.15 | 31 to 38 | 33 of 180 | 3 of 3 | 159,732 | 2 of 46 | 0 of 0 | 0 of 0 | 44 | [47, 63) |
| reordered video | `bare-vfr-reorder/clip.mp4 --frames 0..12`, 6 images | 0.03 | 43 | 13 of 90 | 6 of 6 | 95,451 | 6 of 12 | 5 of 5 | 1 of 1 (0 of 0) | 7 | [0, 11) |
| unplaceable action | `anchors-one --action tap-1` | 0.002 | 17 | 0 of 60 | 0 | 0 | unplaced | | | 0 | none |

In every query, the images and bytes counted on disk equal the report and stay within both limits. `tokens.measured` is false everywhere.

Against the run on `b808eea`, the frames, alerts, transitions and decoded samples are the same. Three things changed, each from a review fix:

- Each image is 55 to 332 bytes larger. PNGs are now written in chunks of 64 KiB so that encoding can stop at the byte limit, and each chunk has its own header and checksum. The pixels are the same.
- `next_window` covers the run of omissions within 8 frames of the top one, so it no longer stops in the middle of a group (for the roadmap request, [442, 460) instead of [450, 456)).
- On `bare-vfr-reorder`, 7 candidates are omitted instead of 8. The frames before and after an alert or transition are taken only when they lie inside the moment's window, and frame 12 lies outside it.

What the numbers show, and what they do not:

- A query reads the index (at most 174 KB here) and decodes from the key picture before each frame it shows. For the late window of `long-run-720p`, that was 40 of the 1,800 samples and about 0.2 CPU seconds, against 193 CPU seconds to build the index and 4.1 for one decode of every frame. With a key picture every 2 s, the decoded samples stay under one group of pictures plus the window, wherever the window is.
- PNG encoding dominates a query's time when it shows whole 720p pictures (2.2 CPU seconds for 3 images of about 530 KB in the late time window). A region crop costs far less.
- The alerts shown are the index's. On `bare-vfr-reorder`, the 5 alerts in frames 0 to 12 are timing gaps that `motion track` and `motion cadence` report for intervals of 1/15 s among intervals of 1/30 s. The scene is variable-rate by design and misses no frame. The index keeps those alerts as the earlier stages reported them.
- On `quiet-gaps`, the reserve showed one of the two transitions without an alert (frames 11 to 41). The other (161 to 177) and one alerted transition were left out by the 4-image budget, and `next_window` covers the omissions around the highest-ranked one.

### Bounds of a query

These controls measure what a query costs when the limits are small or the requests are large. They are not part of the evaluation script. Every input is generated: deterministic noise at 1920x1080 (8 frames) and 3840x2160 (12 frames), encoded by Retina at 100 Mbit/s so that no picture compresses well, and a flat grey 64x64 recording of 20,000 frames at 50 fps. Each command ran once, as a new process under a cap of 6 GiB, with CPU time and peak RSS from `/usr/bin/time -v`. "Before" is `0e65233`, "after" is `c4b105f`. The 4K cases ran only on the new build, because the old one keeps every encoded image in memory.

| Case | Arguments | Before: wall s, CPU s, peak RSS MiB | After: wall s, CPU s, peak RSS MiB | After: images and bytes on disk, bytes kept in memory |
| --- | --- | --- | --- | --- |
| 1080p noise, tiny | `--max-images 64 --max-bytes 1000` | 1.21, 1.69, 146 | 0.31, 0.74, 147 | 0 and 0, 0 kept |
| 1080p noise, zero | `--max-images 0 --max-bytes 0` | 0.03, 0.00, 11 | 0.04, 0.00, 12 | 0 and 0, nothing decoded |
| 1080p noise, exact | `--max-images 1 --max-bytes` the size of the first image | 1.17, 1.67, 149 | 0.22, 0.71, 142 | 1 image of exactly that size |
| 1080p noise, one byte less | the same, minus 1 | 1.23, 1.68, 149 | 0.21, 0.70, 149 | 0 images |
| 1080p noise, whole | `--max-images 64 --max-bytes 1073741824` | 1.30, 1.69, 166 | 1.15, 1.61, 149 | 9 images, 47,823,560 bytes, 47,823,560 kept |
| 4K noise, tiny | `--max-images 64 --max-bytes 1000` | not run | 0.84, 3.78, 610 | 0 and 0, 0 kept |
| 4K noise, exact and one byte less | as for 1080p | not run | 0.96, 3.74, 638 and 0.79, 3.80, 611 | 1 image of 138,456 bytes, then 0 |
| 4K noise, whole | `--max-images 64 --max-bytes 1073741824` | not run | 12.19, 18.01, 1,060 | 13 images, 286,211,138 bytes, 47,731,608 kept (the rest encoded again when written) |
| 20,000 frames, 16 critical windows | `--max-images 2` and `--critical 0..399` 16 times | 0.10, 0.07, 127 | 0.05, 0.01, 35 | 280 of 20,001 candidates listed, 19,950 critical frames counted once |
| 20,000 frames, one critical window | `--max-images 2 --critical 0..399` | 0.04, 0.00, 36 | 0.06, 0.01, 36 | the same counts |

What changed, and what did not:

- Under a tiny byte limit, each PNG is encoded only until it passes the limit, and nothing that cannot fit is kept. For 1080p noise this cut the query's CPU time from 1.69 to 0.74 seconds. The rest is decoding and the colour conversion of the 8 frames.
- The exact budget and the budget one byte smaller behave as before: the first is spent exactly, and the second shows nothing.
- Before, 16 copies of one critical window used 127 MiB against 36 for one copy, and every count stopped at 513 candidates. Now the windows are merged and counted as intervals, so both cost the same and the count is exact (20,001: 19,950 critical frames, the overview and the ordered crops of the rest).
- Peak memory does not shrink with the byte limit. For 4K noise it is about 0.6 GB with nothing written, and the decoder's working set and the pictures in flight account for most of it. Decoded pictures wait in a queue of at most 64 MiB. The "kept" column above is the cache of encoded images in the first pass only. On `c4b105f` the second pass still held every image it encoded again until publication, which the re-review measured (next section).
- Planning lists at most 280 candidates (64 images, 16 spare and 200 listed omissions) and stops after 4,000,000 steps. The total is counted without listing: critical frames and ordered crops as intervals per crop, explicit candidates once each.
- A window past the frames `motion track` analysed is now `not_analysed`. Before, it was reported as `partial` with the cut list's reason only. For the 20,000-frame recording, the tracker analysed frames 0 to 18,000, and the window 390..391 s lies wholly past them.

### Large outputs

The re-review of `8530e55` found that the second pass held every accepted image it encoded again until publication. Now the cached accepted images are written to the private staging directory and released one by one. Each other accepted image is then encoded again straight into its file and checked against its first encoding (length and SHA-256). The input is the re-review's 3840x2160 noise clip of 48 frames at 100 Mbit/s, generated the same way. The peak RSS of the whole process tree was sampled every 5 ms. Each query ran once, under a cap of 6 GiB. "Before" is `8530e55`, "after" is the fix.

| Query (4K noise, 48 frames) | Before: wall s, CPU s, peak RSS MiB | After: wall s, CPU s, peak RSS MiB | Images, bytes (on disk = report) | After: `encoded_bytes_kept` (cache peak, largest image in progress) |
| --- | --- | --- | --- | --- |
| `--max-images 64 --max-bytes 1000` | 1.9, 12.8, 758 | 1.9, 13.0, 741 | 0, 0 | 77 (0, 77) |
| `--max-images 1`, exact size of rank 0 | 0.9, 5.1, 635 | 0.9, 5.1, 640 | 1, 138,456 | 269,629 (138,456, 138,456; a second candidate was in progress beside the cached one) |
| the same, one byte less | 0.9, 5.1, 641 | 0.9, 5.1, 637 | 0, 0 | 138,452 (0, 138,452) |
| `--max-images 3 --max-bytes 1073741824` | 10.1, 14.8, 952 | 9.8, 14.4, 953 | 3, 47,762,329 | 71,613,839 (47,762,329, 23,851,510) |
| `--max-images 64 --max-bytes 1073741824` | 67.8, 73.3, **2,119** | 48.4, 71.1, **1,266** | 46, 1,073,275,463; 44 encoded again | 71,583,250 (47,731,608, 23,851,642) |

After the fix, peak memory no longer follows the bytes accepted. With 6, 12, 24 and 64 images (119 MB, 262 MB, 549 MB and 1,073 MB on disk), the peaks were 911, 1,223, 1,172 and 1,266 MiB. Before, the 64-image run climbed through the second pass from 1,209 to 2,074 MiB, one 23 MB image at a time, and only dropped after publication. Now it stays at 1,256 to 1,266 MiB through the second pass. That level is above the first pass's (992 MiB) by the second decoding session's working set, whatever the number of images. The second pass still encodes 44 images again (23.2 s of CPU besides 24.6 s in the first pass), but writes them as it goes: the separate write stage went from 18.1 s to nothing.

On 1920x1080 noise of 48 frames, two queries that both take a second pass: 24 images (137 MB) and 64 images (287 MB). Before: 442–463 and 595–606 MiB, a difference of 132 to 164 MiB for 149 MB more on disk. After: 462–467 and 484–490 MiB, a difference of 21 to 23 MiB. `tests/motion_query_safety.rs` (`large_outputs_hold_at_most_the_cache_and_one_image`) checks this difference stays under 64 MiB. That test fails on `8530e55` (601,804 against 427,908 KiB).

What a query holds, and the real bounds:

- **Encoded data:** at most 64 MiB of finished images (the cache), plus the one image being encoded. In the first pass that image is up to `--max-bytes`. In the second it is written to its file in chunks of 64 KiB. `cost.encoded_bytes` reports the cache's peak, the largest image in progress and their largest sum (`live_peak`, also `encoded_bytes_kept`) over both passes.
- **Decoded pictures:** a queue of at most 64 MiB, and the decoder's own working set, once per pass.
- **Process RSS** (`max_rss_kib`): all of the above plus the decoder, the allocator and the program. For 4K noise that is 0.6 GB with nothing encoded, about 0.95 GB in the first pass and 1.2 to 1.3 GB in a second pass. These figures come from this machine and this clip; they are not a guarantee.

### Acceptance criteria

`cargo test --release -p retina --test motion_query` checks criteria 1 to 10 in separate processes of the command line, plus the library entry point in the test's own process. Every check passed on `b808eea`, and again on `c4b105f` after the review fixes: the roadmap request (3 images, 133,254 bytes, frame 454 shown); reuse (40 samples, under 83, the index unchanged byte for byte, query CPU under a fifth of the build's); each invalidation with its reason, and fresh again after `motion index`; the budget grid on two scenes, counted on disk; pixels, order and timestamps of every image against `Case::draw` (mean error at most 4, under half the error against a neighbouring slot); typed and overlapping runs; time queries without a trace, refused action queries, unplaced actions; the reserve and protected critical windows; damaged indexes, traversing requests, an existing output, an input as index, a symbolic link, a held lock and a read-only output directory; and coverage counted against the frames shown. A temporary mutation that shifted every decoded frame by one position made the pixel checks fail, as they should.

`cargo test --release -p retina --test motion_query_safety` adds the review's cases: files a writer must not replace, damaged and stale indexes, concurrent writers, destinations that appear or change during a build, media swapped during a query or a build, tiny byte limits on 1080p noise, 16 long critical windows, picture sizes against the decoder (including a rotated video), and windows past the analysed range. On `0e65233`, six of the seven that run without the new library hooks fail. Three fail on behaviour: an unrelated file is replaced, a wrong picture size is accepted, and a window past the analysed range is reported `partial`. The other three fail because the report lacks the new fields. The concurrent-writers test passes on both builds, as it should.

The same file adds the re-review's cases of `8530e55`:

- outputs far above the cache, with pixels against independent decodes and byte-identical images across two budgets;
- a second pass with no cache, which gives the same files as with it;
- a write that fails in the second pass, and the media rewritten in place or renamed over during it: none of these publish anything or leave a staging directory;
- the held manifest and trace read from their start when a duplicated handle parks their shared offset at the end, for normal, empty, missing and malformed inputs, and an index from parked handles equal byte for byte to one from the paths;
- indexes and locks refused anywhere inside a published evidence directory, its `images/` included and under other spellings, with every file and hash kept.

On `8530e55` the large-output test fails on peak memory, and the evidence-directory test fails because an index is written into `images/` (exit 0).
