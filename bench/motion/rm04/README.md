# RM-04 synthetic controls and evaluation

These scenes belong to [Retina Motion RM-04](../../../docs/retina-motion.md#rm-04--track-regions-and-detect-discontinuities). A fixed-step 2-D compositor in code (`crates/retina/src/motion/rm04.rs`) draws them. Nothing is recorded from a real application, nothing here is a demonstration, and no result here is a performance claim. The scenes exist to test the detector against discontinuities that are known exactly, and against scenes that tempt a detector without holding one.

```sh
retina gen --scenario motion-rm04 --seed 1 --out rm04
retina motion track rm04/gap-1f --target r1 --json
python3 scripts/motion_rm04_eval.py --retina target/release/retina --work rm04-eval
python3 scripts/rm04_score.py rm04-eval/reports/gap-1f.json rm04/labels/gap-1f.json
```

Seed 1 is the development set. Seed 2 is a held-out variant: every texture is drawn again, every layer starts 0.37 px further right and moves 10 % faster. Its event frames are the same. It is run once, at the end, and nothing is tuned on it.

Seed 3 is a separate development set of review regression controls (see [Review regression controls](#review-regression-controls-seed-3)): its own scenes and truth, written after the independent review of `6353b98` to exercise what that review found. It is not held out, it is not part of the acceptance criteria, and its results are reported apart.

This file, the renderer, the scorer and the evaluation script were committed before the detector was written or tuned. The criteria below are not relaxed after the evaluation.

## What the detector gets, and what it never gets

Each scene writes:

- `rm04/<scene>/clip.webm`: lossless VP9 (the decoded luma equals the drawn luma) with the presentation timestamps, 1 ms ticks.
- `rm04/<scene>/session.json`: a `motion/0.1` manifest with the media, its timing (`fixed_offscreen` with the step, or `imported` for irregular timing) and neutral region boxes `r1`, `r2` at the first frame, in media pixels. A region may name the trace object it shows (`target`): that is what an application would declare, never an expected event.
- `rm04/<scene>/events.jsonl` (trace scenes only): what the engine did (animation runs, presses, releases, consumption), and `anchors` in the manifest when the scene is aligned.
- `rm04/labels/<scene>.json` and `rm04/labels/index.json`: the truth, for evaluation only. No session references them and no command reads them.

The command line gets only the session and the region ids (`--target r1 --target r2`, from the index's `cli`). A test changes and deletes every label file between two runs and checks that the reports are identical apart from the timing field.

## Renderer conventions

- Screen space is media pixels: the origin at the top-left corner, x right, y down. Pixel `(i, j)` covers `[i, i+1) x [j, j+1)` and averages 2x2 samples.
- A layer is a textured rectangle placed by its centre and a uniform scale. A world layer moves with the camera; a screen layer does not. Layers are composited in `z` order with their opacity.
- A shot is a background, a camera and layers. A frame shows one shot, a hard cut to the next, or a dissolve (linear weights).
- Frame `k` shows the state at its presentation time. A missing layer, a flash and a content change are given per frame.

Scenes are 320x180, 48 frames at 30 fps, unless noted. Layers are 40x40 (48x48 for scale and release scenes) value-noise textures over a value-noise background.

## Scenes

The category is the false-alarm category of the scene. `positive` scenes hold the events listed.

| Scene | Category | What happens | Truth events |
| --- | --- | --- | --- |
| `clean-still`, `clean-ease`, `rate60-clean` (60 fps, 96 frames) | clean | A still card; a card easing across; the same at 60 fps. | none |
| `camera-pan` | camera | The camera pans 3 px per frame; the card belongs to the world. | none |
| `title-still` | still_title | A 120x28 title on a still background. | none |
| `fade-global`, `overlay-fade-ok` | fade | The picture dims to 50 % over frames 12 to 36 while a card moves. | none |
| `hold-planned` | hold | Moves, holds for 16 frames, moves again. | none |
| `overshoot` | overshoot | Ease-out-back: overshoots about 10 % and settles. | none |
| `reversal-smooth`, `reversal-pause`, `bounce` | reversal | A sinusoidal back-and-forth; right at 4 px per frame, the same place at frame 21 (one sample of pause), then left; a ball bouncing (restitution 0.75). | none |
| `occlusion-partial`, `occlusion-full`, `occlusion-pop` | occlusion | A bar slides over 40 % of a still card; a larger panel slides over it and away; a larger panel appears over it at frame 20 and goes at frame 28. | `occlusion` (from the drawn visibility) |
| `scale-smooth` | smooth_scale | A 48 px card grows smoothly from 1 to 1.3. | none |
| `layer-sync` | layer_sync | A card and its label move together. | none |
| `competing-panel` | composition | A panel covering 60 % of the width slides in while the target moves down. | none |
| `competing-twin` | identity | The card is gone over frames 16 to 29 and returns elsewhere at frame 30, where an identical card is already in view. | `disappearance` 16; `reappearance` 30 marked `abstain` (identity not observable) |
| `title-change` | positive | The title's content changes at frame 24. | `content_change` 24 |
| `reversal-jump` | positive | As `reversal-pause`, but the reversal restarts 28 px further back at frame 21. | `position_jump` 21 |
| `gap-1f`, `gap-2f`, `gap-1f-fade` | positive | A moving card is missing at frame 24 (and 25); the third during the global fade. | `transient_gap` 24 |
| `disappear` | positive | The card is gone from frame 30. | `disappearance` 30 |
| `disappear-reappear`, `reappear-elsewhere` | positive | The card is gone over frames 16 to 29 and returns at frame 30, in place or 100 px to the right. | `disappearance` 16, `reappearance` 30 |
| `flash-region-bright`, `flash-region-dark` | positive | The card alone is 70 luma brighter at frame 24, or 70 darker at frames 24 and 25. | `flash` (region) 24 |
| `flash-global-bright`, `flash-global-dark` | positive | The whole picture is 60 luma brighter, or 0.45 times as bright, at frame 24. | `flash` (global) 24 |
| `pos-jump`, `rate60-jump` (60 fps), `vfr-jump` (irregular) | positive | A steadily moving card jumps 30 px at frame 24 (48 at 60 fps). | `position_jump` |
| `scale-step`, `scale-step-dim`, `scale-step-fade` | positive | A 48 px card steps from scale 1 to 1.3 at frame 24: alone, while the picture dims, while the layer fades to 60 % opacity. | `scale_jump` 24 |
| `layer-delay`, `layer-delay-60` | positive | A label follows its card two frames late (30 and 60 fps). | `layer_lag` r1 to r2, 2 frames |
| `camera-pan-jump` | positive | Under the pan, the world card jumps 24 px at frame 24. | `position_jump` r1 24 |
| `camera-jump` | positive | Under the pan, the whole picture jumps 30 px at frame 24. | `position_jump` global 24 (no region at fault) |
| `vfr-smooth` | timing | Intervals of 20 to 45 ms, constant velocity. | none |
| `timing-gap` | timing | Frames 20 to 23 of a 30 fps clip are missing. | `timing_gap` 20 |
| `cut-hard`, `cut-same-layout` | hard_cut | A hard cut at frame 24 to another scene; in the second, an identical card 60 px away after the cut. | `cut` 24 |
| `dissolve`, `dissolve-moving` | dissolve | A dissolve over frames 18 to 29 to a scene without the card (still, or moving 2 px per frame). | `dissolve` 18 |
| `trace-jump-aligned`, `-unaligned`, `-offset-only` | positive | A run `card.move` interrupted at engine frame 20 by `card.back`, which restarts 28 px further back. Two anchors, none, one. | `position_jump` 21, associated with `card.back#2` only when aligned |
| `trace-overlap` | positive | Two overlapping runs of `card.pulse` on the card when it jumps at frame 24. | `position_jump` 24, association ambiguous |
| `trace-live`, `trace-frozen`, `trace-removed` | trace (removed: positive) | The trace declares `card.move` over engine frames 8 to 26; the card moves (live), does not (frozen), or is removed at frame 12. | claim `visible` (0.6 s), `not_visible`, `unknown`; removed: `disappearance` 12 |
| `release-*` (10 scenes) | release | A 48 px button pressed at engine frame 10 (scale to 0.85), released at 20, back by frame 27. Variants: a second touch on another button at 22 to 30, never returning, cancelled, removed after release, a gesture on an undeclared target, two regions declaring the same target, no trace, a pause on the way back (back by 32), no anchors. | release rows (see below) |

### Review regression controls (seed 3)

`retina gen --scenario motion-rm04 --seed 3 --out DIR`: 41 scenes at 320x180 (three at 1280x720), scored with the same rules (`python3 scripts/motion_rm04_eval.py --seed 3`). Development evidence, not a gate.

| Scene | Category | What happens | Truth |
| --- | --- | --- | --- |
| `twin-near-inplace`, `twin-far-inplace`, `twin-far-elsewhere` | identity | The card is gone over frames 14 to 27; an identical card stays 100 px away (within four box sides), or about 220 px away (beyond them); the card returns in place or elsewhere. | `disappearance` 14; `reappearance` 28 `abstain` |
| `rival-distinct` | positive | As `twin-far-elsewhere`, but the other card looks different. | `disappearance` 14, `reappearance` 28 |
| `twin-arrives` | identity | The card is gone over frames 14 to 27; an identical card appears far away at 20; the card returns in place at 28. | `disappearance` 14; `reappearance` 28 `abstain` |
| `blink-long` | positive | A card missing one frame in four for 1,200 frames: 300 one-frame gaps (more returns than a fixed number of whole-picture scans per run would check). | `transient_gap` at 1, 5, … 1197 |
| `twin-720`, `twin-720-shift7`, `unique-720` | identity (unique: positive) | 1280x720: a 320x120 card gone over frames 15 to 24 returns 400 px away; an identical card about 700 px away at x 1000 or 1007 (two phases of a coarse search grid), or none. | `disappearance` 15; `reappearance` 25 (`abstain` with a twin) |
| `scale-135`, `scale-135-fade` | positive | A 56x44 card steps to scale 1.35 at frame 13 (between the search's scales), alone or under a fade. | `scale_jump` 13 |
| `title-swap`, `title-swap-early`, `title-removed` | positive | A 150x30 title panel (dark, bright glyph columns) gets a new glyph layout with tall columns near its edges at frame 30 or 12; or is removed at frame 30. | `content_change` 30 or 12; `disappearance` 30 |
| `dissolve-long` | dissolve | A 3-second dissolve over frames 20 to 109 (130 frames) to a scene without the card. | `dissolve` 20 |
| `luma-step-global`, `luma-step-region` | luma_step | The picture steps to 0.6 times its brightness at frame 20 and stays there; the card alone steps 45 luma brighter. | none |
| `chroma-step` | chroma | The card's colour changes at frame 20, its luma unchanged. | none (colour is not read) |
| `jump-late-vfr` | positive | Irregular intervals from 0.5 s; the card jumps 30 px at frame 30 (also run with `--frames` windows that start at 14, 15 and 16). | `position_jump` 30 |
| `release-wrong-way-scale`, `release-wrong-way-pos` | release | Pressed (scale 0.85, or 6 px down), released at 20, then farther from rest (0.75, or 8 px farther down). | `moved_away` |
| `release-overshoot` | release | Back to 1.06 by frame 25, at rest from 29. | `returned` 21, settle 29 |
| `release-camera-only` | release | The button stays pressed on screen while the camera pans from the release on. | `no_return` |
| `release-world-pan` | release | A world button under a steady pan: pressed and returned against the picture. | `returned` 21, settle 27 |
| `release-repress` | release | Pressed again (another pointer) at 23 before it settled; released at 33. | `not_settled`; second release `no_baseline` |
| `trace-typed-ids` | positive | Two overlapping runs of `card.pulse` with run ids `1` and `"1"`; the card jumps at 24. | `position_jump` 24, association ambiguous between `card.pulse#1` and `card.pulse#"1"` |
| `trace-unplaced` | positive | Anchors over the first 12 frames only; a run over 20 to 38; the card jumps at 30. | `position_jump` 30 (association checked by the CLI test: `uncertain`) |
| `trace-boxes-agree`, `-contradict`, `-partial` | trace | The same pictures (the card moves 72 px right over 8 to 26); the trace's `bbox_px` samples agree, run the other way, or are partial (a third missing, a third declaring the card hidden). | claim `visible` 0.6 s (position checks by the CLI test) |
| `trace-path-detour`, `-one-frame-thrice`, `-each-frame-twice`, `-conflicting-frame`, `-one-frame-slightly-off` | trace | The pictures of `trace-boxes-agree`; the trace's boxes take a 60 px detour over frames 14 to 20 (same endpoints), give one frame three times, every frame twice, two different boxes for frame 16, or frame 20 off by 5.5 px. | claim `visible` 0.6 s (position checks by the CLI test) |
| `trace-path-closed`, `-closed-declared-still` | trace | The card goes 48 px right and back over 8 to 26; declared the same, or still at its start (same endpoints). | claim `visible` 0.6 s (position checks by the CLI test) |
| `trace-path-noisy` | trace | Pixel noise of standard deviation 3 luma; declared boxes in whole pixels with up to 1 px of jitter. | claim `visible` 0.6 s (position check by the CLI test) |
| `trace-curve-smooth-as-linear`, `-smooth-declared`, `-unknown-ease` | trace | The card follows smoothstep; the run declares `linear`, `smoothstep` or `spring`. | claim `visible` 0.6 s (curve checks by the CLI test) |

## Label policy

These definitions are the truth's, set from the renderer's own state:

- `first` is the first display frame that shows the event; `end` is exclusive.
- `transient_gap`: a region's layer is not drawn for 1 to 3 frames and then is. Longer: `disappearance` (from the first missing frame to its return or the end) and `reappearance` (the first frame back).
- `occlusion`: a maximal run of frames where the region's layer is drawn but less than 75 % of it is on top; `full` when some frame shows under 5 %.
- `flash`: a temporary luma change that returns, with its direction; `region` when only the region's layer changes, `global` when the whole picture does.
- `position_jump`, `scale_jump`: the first frame after the step. `global` when the whole picture moved.
- `dissolve`: the first blended frame. `cut`: the first frame of the new shot. `timing_gap`: the first frame after the missing ones.
- `layer_lag`: the leader, the follower and the lag in frames.
- A truth event marked `abstain` must not be claimed: its identity is not observable from the pixels.
- An event's box is its region's layer box at `first` (where it is, or would be when it is not drawn); a global event's is the picture.
- Releases: one row per release, keyed by the region its gesture's target names and by its pointer: `returned` with the first frame whose pair shows the control changing after the release (`first_return`) and the first frame from which it stays still until the end (`settle`); `no_return`, `not_visible`, `no_region` (the gesture's target is declared by no region: the row names no region), `ambiguous_owner` (by two: no region either), `unaligned`. Without a trace, one row per region that declares a target, with no pointer: `no_trace`.
- Claims: `visible` (the declared motion is seen, with its visible duration), `not_visible` (the region is visible and still throughout), `unknown` (the region is not observable during part of the run).

## What the scorer reads from a report

`scripts/rm04_score.py` reads `events[]` (`class`, `status`, `scope`, `region`, `frames`, `pts_s`, `box`, `direction`, `leader`, `follower`, `lag_frames`, `association`), `tracks.<id>.pieces[]` (`from`, `to`, `start.reason`) and `tracks.<id>.observations[]` (`pos`, `state`), `releases[]` (`region`, `pointer`, `status`, `first_return.frame`, `settle.frame`) and `claims[]` (`region`, `run`, `status`, `visible_s`). A report that lists only part of its events or observations is refused.

## Matching rules

Fixed before the detector was written.

- A **candidate** (`status: "candidate"`) of a scored class matches a truth event when the class and the scope agree, the region agrees (or both are global; for `layer_lag` the leader and follower), and:
  - its first frame is within the class tolerance of the truth's: 1 frame, except `dissolve` (2) and `occlusion` (3);
  - for a region event, the IoU of its box with the truth's box is at least 0.3;
  - for a `flash`, the direction agrees;
  - for a `layer_lag`, its lag is within 0.5 frames of the truth's.
- Each truth event takes the matching candidate with the smallest frame error (then the largest IoU). Every other candidate that matches the same truth is a **duplicate**. Every candidate that matches no truth event is a **false positive**, counted by the scene's category.
- A truth event without a match is **abstained** when an `undetermined` entry of the same region (or global), and of the same class or none, overlaps its frames within the tolerance; otherwise **missed**.
- A truth event marked `abstain`: a matching candidate is an `unearned_identity` failure; otherwise a correct abstention.
- Scored classes: `cut`, `dissolve`, `flash`, `position_jump`, `scale_jump`, `transient_gap`, `disappearance`, `reappearance`, `content_change`, `timing_gap`, `occlusion`, `layer_lag`. Other classes a report may hold (such as `fade`) are informational and not scored.

## Failures

Counted apart from the classes:

| Failure | When |
| --- | --- |
| `fabricated_observation` | An observation in state `visible` at a frame where less than 20 % of the region's layer is drawn on top. |
| `continuity_across_blind` | A track piece spans a frame where less than 5 % of the layer is on top. |
| `continuity_across_cut` | A track piece spans a cut. |
| `unearned_identity` | A piece reacquired after a cut, or where the identity is not observable, or a claimed `abstain` event. |
| `unearned_attribution` | An association with one run, or with candidates, where the truth expects none (no usable alignment); one run where it expects ambiguity, or a run outside those allowed; a region blamed for a global event (a region candidate of the class within a frame of a global truth event). |

## Metrics and their denominators

| Metric | Numerator | Denominator |
| --- | --- | --- |
| Recall of a class | detected truth events of the class | truth events of the class (abstain-only ones apart) |
| Misses, abstentions | truth events missed, abstained | the same |
| False positives of a category | candidates matching no truth (duplicates included) on the scenes of that category | the scenes of that category (reported as raw counts) |
| Frame error | first frame of the candidate minus the truth's | detected events (not `layer_lag`) |
| Time error | the candidate's first presentation time minus the truth's | the same |
| IoU | box overlap | detected region events |
| Release responses, claims | rows right | truth rows |
| Associations | correct, acceptable ambiguity, missed, unearned | detected events whose truth has an association expectation |

CPU time and peak RSS are measured per run of the command (`wait4`) by the evaluation script, with the median of two runs per scene. Both runs must give the same report apart from its timing field.

## Acceptance criteria

Fixed before the detector was written, for seed 1, and reported on seed 2 as a held-out check:

1. Recall of every class at least 0.9.
2. No false positive on any scene of the categories `clean`, `camera`, `still_title`, `fade`, `hold`, `overshoot`, `reversal`, `occlusion`, `smooth_scale`, `layer_sync`, `composition`, `identity`, `timing`, `hard_cut`, `dissolve`, `trace` and `release`. False positives on `positive` scenes are reported.
3. At least 80 % of detected events (not `layer_lag`) at the exact frame, and a median IoU of at least 0.6.
4. No fabricated observation, no continuity across a blind interval or a cut, no unearned identity or attribution.
5. Every release response and trace claim right.
6. The required run found (alone, or among an allowed ambiguity) wherever the alignment allows it, and nothing attributed where it does not.

Determinism (two runs identical) and label independence (labels changed or removed, reports identical) are checked by the evaluation script and the `motion_track` test.

## Results

`scripts/motion_rm04_eval.py` with the default tracker (`flow`), each scene run twice: every pair of runs gave the same report apart from its timing field. Local runs on a shared development host under a CPU and memory cap (10 threads); the times are not publishable.

- **Seed 1** (development), code at `605187b`. The detector was written and its rules were adjusted on this set (see "Development" below). `1e57697`, which only adds stored timestamps to the report, meets every criterion too (`cargo test -p retina --test motion_track -- --ignored rm04_acceptance`).
- **Seed 2** (held out), code at `c2b30c5`, run once after the code was committed; nothing was changed for it. The later commit `605187b` only bounds the cost of a re-detection search; it left every seed-1 report identical apart from its timing and the thresholds it lists, and seed 2 was not run again.
- **Review fixes** (after `6353b98`: window indices, a whole-picture rival scan, slow blends, a revealed-background test for disappearances, releases measured toward rest, typed run ids, placement within the anchors, bounded associations, declared positions and curves): seed 1 re-run with every criterion met and the same counts as below (`UNDETERMINED BY CATEGORY`: 2 in `dissolve`, 1 in `identity`, 0 elsewhere). Seed 2 stays sealed: it was not generated or run for these fixes, so no held-out evidence covers them; seed 3 is development evidence only.

| Class | Truth events | Seed 1 detected / missed / abstained | Seed 2 detected / missed / abstained | False positives (both seeds) |
| --- | --- | --- | --- | --- |
| `cut` | 2 | 2 / 0 / 0 | 2 / 0 / 0 | 0 |
| `dissolve` | 2 | 2 / 0 / 0 | 2 / 0 / 0 | 0 |
| `flash` (2 global, 2 region) | 4 | 4 / 0 / 0 | 4 / 0 / 0 | 0 |
| `position_jump` (1 global, 9 region) | 10 | 10 / 0 / 0 | 10 / 0 / 0 | 0 |
| `scale_jump` | 3 | 3 / 0 / 0 | 3 / 0 / 0 | 0 |
| `transient_gap` | 3 | 3 / 0 / 0 | 3 / 0 / 0 | 0 |
| `disappearance` | 6 | 6 / 0 / 0 | 6 / 0 / 0 | 0 |
| `reappearance` | 2 | 2 / 0 / 0 | 2 / 0 / 0 | 0 |
| `content_change` | 1 | 1 / 0 / 0 | 1 / 0 / 0 | 0 |
| `timing_gap` | 1 | 1 / 0 / 0 | 1 / 0 / 0 | 0 |
| `occlusion` | 3 | 3 / 0 / 0 | 3 / 0 / 0 | 0 |
| `layer_lag` | 2 | 2 / 0 / 0 | 2 / 0 / 0 | 0 |

Both seeds: 39 scored truth events and 39 candidates, all matched, no duplicate; the one truth event marked `abstain` (`competing-twin`'s return) was left undetermined, as required. Three undetermined entries in all (that return, and two regions changing inside a dissolve), and four informational fades.

False positives by category, over the scenes of each (both seeds): `clean` 0 of 3 scenes, `camera` 0 of 1, `still_title` 0 of 1, `fade` 0 of 2, `hold` 0 of 1, `overshoot` 0 of 1, `reversal` 0 of 3, `occlusion` 0 of 3, `smooth_scale` 0 of 1, `layer_sync` 0 of 1, `composition` 0 of 1, `identity` 0 of 1, `timing` 0 of 2, `hard_cut` 0 of 2, `dissolve` 0 of 2, `trace` 0 of 2, `release` 0 of 10, `positive` 0 of 27.

| Measure | Seed 1 | Seed 2 |
| --- | --- | --- |
| Detections at the exact frame (not `layer_lag`) | 36 of 37 (one occlusion a frame early, within its tolerance of 3) | 36 of 37 (the same, on another occlusion scene) |
| Largest time error | 0.034 s (that occlusion) | 0.034 s |
| IoU of region detections, median and smallest | 0.9995, 0.818 | 0.975, 0.822 |
| Layer lag error (frames) | -0.019, +0.056 | -0.005, +0.054 |
| Failures (fabricated observations, continuity across a blind interval or a cut, unearned identity or attribution) | 0 | 0 |
| Associations (correct, acceptable ambiguity, missed, unearned) | 4, 0, 0, 0 | 4, 0, 0, 0 |
| Release responses, trace claims | 11 of 11, 3 of 3 | 11 of 11, 3 of 3 |
| CPU time, all scenes (3,216 frames) | 147 s (median 2.1 s per scene) | 160 s (median 2.2 s) |
| Peak RSS of a run | 91 MiB | 95 MiB |

Seed 3 (review regression controls, development, 41 scenes): every criterion met with the review fixes (319 of 319 scored truth events found, 318 of the 319 at the exact frame and one, `dissolve-long`'s dissolve, one frame late; median IoU 0.975; the 6 abstain-only truth events, counted apart from the 319, all left undetermined; releases 7 of 7; claims 14 of 14; undetermined entries: 6 in `identity`, 1 in `dissolve`, none on the luma-step, colour, trace or other scenes). `blink-long` and `twin-arrives` were added after `e213b01`, whose run-wide limit of 512 whole-picture scans found 256 of `blink-long`'s 300 gaps and then reported a `disappearance` from frame 1025 to the end; it handled `twin-arrives` correctly. The eight `trace-path-*` scenes were added after `b3f1d8a`, whose position checks called a detour, one frame declared three times, a conflicting frame and a still declaration of an out-and-back motion (over the whole trace) consistent; the CLI test `declared_paths_are_compared_over_time` checks them. The build of `6353b98` on the first 31 scenes: dissolve and one content change missed, two false positives (an occlusion in the long dissolve, a disappearance for the new title layout), 10 fabricated observations and one track across a blind interval in the long dissolve, 6 unearned identities (the three 320x180 twin scenes), releases 3 of 7. Its two 1280x720 twin scenes were right: the review's own 1280x720 scenes, at other grid phases, are what showed that defect.

Every acceptance criterion is met on both seeds. This says little beyond these controls: the scenes are synthetic, small (320x180, 48 or 96 frames), lossless and noise-free; seed 2 keeps the layouts and event frames of seed 1; and the rules were adjusted on seed 1.

### Time and memory

Measured locally with `/usr/bin/time` on `testsrc2` clips (H.264) at `605187b`, not a benchmark (not repeated for the later fixes):

| Clip | Regions | Frames | Wall | CPU | Peak RSS |
| --- | --- | --- | --- | --- | --- |
| 1920x1080, 30 fps | a 600x150 box that is lost for most of the clip, a flat 64x64 box | 600 | 6.7 s | 26.5 s | 855 MiB (`motion regions` on the same: 773 MiB) |
| 1280x720, 30 fps | three boxes | 300 | 6.8 s | 14.3 s | 361 MiB |
| 1280x720, 30 fps | the same | 3,000 | 35.5 s | 104 s | 443 MiB |

Memory is mostly the decoding and the picture pyramids that `motion regions` also holds; a run's own records grow by a few numbers per region and frame, and the listed report stops at 2,000 observations per region.

### Development

A first run on eight scenes read a one-frame gap and a scale step as content changes (the edge measure was noisy, and the region was not searched for on the frame it was lost) and ran a track through a dissolve. The first full run on seed 1 then missed one dissolve (an object moving during the blend kept consecutive changes from looking parallel) and the lag at 60 fps (its rule asked for a gain in correlation that a small lag at a high rate cannot give). It made six false positives: occlusions of a card leaving the picture under a pan (two scenes), an occlusion and a scale jump on the bouncing ball (a second, weaker match counted as a rival, and a size picked from the search's coarse scales), and an occlusion and a misplaced dissolve in the moving dissolve, where one piece also ran through the blend. (Its release rows were scored against a set generated before `8c07f8b` and are not counted.) The fixes, all rules of general reach:

- a lost region is searched for on the frame it is lost (so a step the tracker cannot follow is found at once), and a rival match must be strong in itself; the size found by search is kept only when it matches the region's appearance better than its former size;
- a missing appearance that returns within 3 frames is a transient gap whatever its edges, and edges are measured as a step across the box's outline;
- a transition needs most of the picture to change in each pair; parallelism and the blend's residual leave out the 10 % of pixels that change most; a fade is a brightness change fitted over the 90 % of pixels that fit best, and does not explain a region's change;
- a region whose missing part lies outside the picture is leaving it, not occluded;
- a lag is claimed when the shift removes at least half of the motions' mismatch;
- a global flash needs half of the picture to change in its direction;
- a blend over less than 75 % of the picture is an informational partial blend (an overlay fading in or out), and only regions it covers are inside it. This came from a local sanity check on a private recording, which is not part of this evaluation.
