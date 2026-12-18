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

`python3 scripts/motion_rm05_eval.py --retina BUILD --work DIR` generates the set, indexes every scene twice (the second run must reuse the index), runs each query below twice as new processes, and counts the images and bytes each one left on disk. Wall time, CPU time and peak RSS are those of each process (`wait4`). The run below used the development build of `b808eea` on Linux x86-64 (16 threads), under a cap of 10 threads and 8 GiB, at load average 12 to 16 from other work. The times are therefore indicative only, not publishable timings. The frame counts, sizes and coverage do not depend on the load.

### Building and reusing the index

| Scene | Frames | Build: wall s, CPU s, peak RSS MiB | Decoded frames (3 passes) | Index bytes | Reuse: wall s, CPU s |
| --- | --- | --- | --- | --- | --- |
| `portfolio-run-02` | 600 (640x360) | 10.2, 62.6, 228 | 1,800 | 56,791 | 0.003, 0.003 |
| `long-run-720p` | 1,800 (1280x720) | 33.8, 198.1, 516 | 5,400 | 174,107 | 0.005, 0.006 |
| `repeat-overlap` | 150 | 1.5, 8.4, 164 | 450 | 26,592 | 0.003, 0.003 |
| `quiet-gaps` | 180 | 1.4, 8.0, 177 | 540 | 18,253 | 0.002, 0.002 |
| `anchors-contradictory` | 60 | 0.5, 3.5, 96 | 180 | 7,192 | 0.002, 0.002 |
| `anchors-one` | 60 | 0.6, 3.5, 96 | 180 | 7,254 | 0.002, 0.002 |
| `bare-vfr-reorder` | 90 | 0.4, 1.9, 119 | 270 | 14,069 | 0.002, 0.002 |

`motion track` is most of the build (for `long-run-720p`, 198 of its CPU seconds). One decode of every frame alone (`motion cadence`, for scale) took 0.18 CPU seconds on `portfolio-run-02` and 4.0 on `long-run-720p`.

### Queries

Each query ran twice, each time as a new process, with identical results. Decoded samples are those the decoder's plan reads for the frames shown, from the key picture before each. Frames, alerts and transitions are counted as shown against those in each moment's window, as `coverage` reports them.

| Query | Arguments | CPU s | Peak RSS MiB | Decoded samples | Images | Image bytes | Frames shown | Alerts shown | Transitions shown (without alerts) | Omitted | Next window |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| roadmap request | `--request request.json` | 0.12 | 54 | 40 of 600 | 3 of 3 | 133,254 of 750,000 | 3 of 24 | 1 of 1 | 1 of 1 (0 of 0) | 22 | [450, 456) |
| late window, 720p | `long-run-720p --action reverse-scroll-1 --region title`, 3 images, 750,000 bytes | 0.19 | 114 | 40 of 1800 | 3 of 3 | 135,806 of 750,000 | 3 of 24 | 1 of 1 | 1 of 1 (0 of 0) | 22 | [1650, 1656) |
| late time window, 720p | `long-run-720p --window 57.0..58.0`, 4 images, 2,000,000 bytes | 2.24 | 122 | 49 of 1800 | 3 of 4 | 1,589,651 of 2,000,000 | 2 of 31 | 0 of 0 | 1 of 1 (0 of 0) | 29 | [1712, 1716) |
| late time window | `portfolio-run-02 --window 18.0..18.5`, 4 images | 0.46 | 53 | 16 of 600 | 4 of 4 | 670,937 of 2,000,000 | 3 of 16 | 0 of 0 | 1 of 1 (0 of 0) | 13 | [543, 547) |
| late frames, region | `portfolio-run-02 --frames 560..580 --region title`, 6 images, 400,000 bytes | 0.12 | 55 | 40 of 600 | 6 of 6 | 223,994 of 400,000 | 5 of 20 | 0 of 0 | 1 of 1 (0 of 0) | 15 | [565, 571) |
| run `1` | `repeat-overlap --animation card.open --instance 1`, 4 images | 0.05 | 43 | 28 of 150 | 4 of 4 | 91,855 | 3 of 22 | 0 of 0 | 1 of 1 (1 of 1) | 19 | [12, 16) |
| run `"1"` | `--instance '"1"'`, 4 images | 0.05 | 41 | 48 of 150 | 4 of 4 | 91,802 | 3 of 22 | 0 of 0 | 1 of 1 (1 of 1) | 19 | [62, 66) |
| overlapping runs | `repeat-overlap --animation toast.show`, 6 images | 0.04 | 42 | 50 of 150 | 6 of 6 | 95,903 | 5 of 32 and 2 of 32 | 0 of 0 | 1 of 1 each (1 of 1 each) | 37 | [92, 104) |
| whole recording | `quiet-gaps`, 4 images | 0.13 | 43 | 48 of 180 | 4 of 4 | 132,124 | 4 of 180 | 3 of 3 | 3 of 4 (1 of 2) | 184 | [140, 161) |
| quiet window | `quiet-gaps --window 1.5..3.0`, 3 images | 0.14 | 40 | 33 of 180 | 3 of 3 | 159,678 | 2 of 46 | 0 of 0 | 0 of 0 | 44 | [47, 50) |
| reordered video | `bare-vfr-reorder/clip.mp4 --frames 0..12`, 6 images | 0.03 | 42 | 13 of 90 | 6 of 6 | 95,340 | 6 of 12 | 5 of 5 | 1 of 1 (0 of 0) | 8 | [2, 13) |
| unplaceable action | `anchors-one --action tap-1` | 0.002 | 17 | 0 of 60 | 0 | 0 | unplaced | | | 0 | none |

In every query, the images and bytes counted on disk equal the report and stay within both limits. `tokens.measured` is false everywhere.

What the numbers show, and what they do not:

- A query reads the index (at most 174 KB here) and decodes from the key picture before each frame it shows. For the late window of `long-run-720p`, that was 40 of the 1,800 samples and 0.19 CPU seconds, against 198 CPU seconds to build the index and 4.0 for one decode of every frame. With a key picture every 2 s, the decoded samples stay under one group of pictures plus the window, wherever the window is.
- PNG encoding dominates a query's time when it shows whole 720p pictures (2.2 s for 3 images of about 530 KB in the late time window). A region crop costs far less.
- The alerts shown are the index's. On `bare-vfr-reorder`, the 5 alerts in frames 0 to 12 are timing gaps that `motion track` and `motion cadence` report for intervals of 1/15 s among intervals of 1/30 s. The scene is variable-rate by design and misses no frame. The index keeps those alerts as the earlier stages reported them.
- On `quiet-gaps`, the reserve showed one of the two transitions without an alert (frames 11 to 41). The other (161 to 177) and one alerted transition were left out by the 4-image budget, and `next_window` names the highest-ranked omission.

### Acceptance criteria

`cargo test --release -p retina --test motion_query` checks criteria 1 to 10 in separate processes of the command line, plus the library entry point in the test's own process. Every check passed on `b808eea`: the roadmap request (3 images, 133,254 bytes, frame 454 shown); reuse (40 samples, under 83, the index unchanged byte for byte, query CPU under a fifth of the build's); each invalidation with its reason, and fresh again after `motion index`; the budget grid on two scenes, counted on disk; pixels, order and timestamps of every image against `Case::draw` (mean error at most 4, under half the error against a neighbouring slot); typed and overlapping runs; time queries without a trace, refused action queries, unplaced actions; the reserve and protected critical windows; damaged indexes, traversing requests, an existing output, an input as index, a symbolic link, a held lock and a read-only output directory; and coverage counted against the frames shown. A temporary mutation that shifted every decoded frame by one position made the pixel checks fail, as they should.
