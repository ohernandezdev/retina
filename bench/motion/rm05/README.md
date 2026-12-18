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
