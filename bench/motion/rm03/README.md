# RM-03 synthetic scenes and evaluation

These scenes belong to [Retina Motion RM-03](../../../docs/retina-motion.md#rm-03--separate-camera-motion-from-local-motion). They are drawn by an instrumented fixed-step 2-D renderer in code (`crates/retina/src/motion/rm03.rs`). Nothing is recorded from a real application, and nothing here is a benchmark claim: the scenes exist to test the estimator against transforms that are known exactly. Results depend on the machine and are not published here.

```sh
retina gen --scenario motion-rm03 --seed 1 --out rm03
retina motion regions rm03/pan --target r1 --json
python3 scripts/motion_rm03_eval.py --retina target/release/retina --work rm03-eval
python3 scripts/motion_rm03_eval.py --retina target/release/retina --work rm03-heldout --seed 2
cargo test -p retina --test motion_regions
```

Seed 1 is the development set: the estimator was debugged on it. Seed 2 is a held-out variant with the same layouts, every texture drawn again and every scene running 15 % faster; it is for a final check only.

## What the estimator gets, and what it never gets

The renderer writes three things per scene:

- `rm03/<scene>/clip.webm` (or `clip.mp4`): the pictures, with their presentation timestamps.
- `rm03/<scene>/session.json`: a `motion/0.1` manifest with the media, its timing (a fixed step, or `imported` for the variable-rate scene) and **neutral region boxes** (`r1`, `r2`): each object's box at the first frame, in media pixels (`bbox_px`). No name, role, trajectory or mask.
- `rm03/labels/<scene>.json`: the truth, for evaluation only. No session references it and no command reads it. It holds, per frame, the camera (zoom, roll, the world point at the pivot), each object's screen transform (`sigma`, `o`), its visible and in-picture shares (counted from the renderer's own coverage), and, per pair, the background's true similarity transform (or why there is none: `cut`, `parallax`, `perspective`, `roll`), each object's, and what an honest estimator should do (`expect`).

The command line gets only the session (or the video) and the region ids with their roles (`--target r1 --reference r2`, from `labels/index.json`'s `cli`). The `motion_regions` test changes and deletes every label file between two runs and checks that the reports are byte-identical (except the timing field).

## Renderer conventions

- Screen space is media pixels: the origin at the top-left corner, x right, y down. Pixel `(i, j)` covers `[i, i+1) x [j, j+1)` and averages 2x2 samples at `i + 0.25` and `i + 0.75`.
- The camera projects `screen = zoom * R(roll) * (world - c) + pivot`: `c` is the world point shown at `pivot`, so a zoom keeps the pivot still. An off-centre pivot gives an off-centre zoom.
- A sprite is a rectangle in local units placed by its centre: `screen = sigma * local + o`. World sprites move with the camera; screen sprites (UI) do not.
- Frame `k` shows the state at its presentation time `t_k`, after animation and before rendering.

A unit test (`rm03::tests::exported_transforms_match_the_pictures`) checks the conventions against the pictures: the centroid of a Gaussian spot under an off-centre zoom and a pan lies within 0.02 px of the exported position, its spread follows the exported scale within 3 %, each frame shows its own time and not a neighbour's, and the pivot is the fixed point of a zoom.

## Scenes

Landscape scenes are 320x180 and portrait scenes 180x320, at 30 fps in lossless VP9 (decoded luma equals rendered luma) unless noted.

| Scene | What happens | Region |
| --- | --- | --- |
| `pan`, `pan-portrait` | The camera pans. | A card attached to the world: motion with the camera, residual 0. |
| `zoom-centre` | Zoom in, 1.5 % per frame, about the centre. | A world card. |
| `zoom-offcentre` | Zoom out about (90, 60). | A world card. |
| `scroll`, `scroll-portrait` | A page scrolls under a fixed header. | A card on the page. |
| `still` | Nothing moves. | A still card (a static control). |
| `target-only` | Only the target moves. | The moving card. |
| `small-on-moving` | A 16x16 object moves against a panning background. | The object. |
| `distinct-reference` | Two cards move in different directions. | `r1` target, `r2` reference. |
| `reference-hidden` | A panel covers the reference for a while. | `r1` target, `r2` reference. |
| `reference-unstable` | The reference changes its appearance every frame. | `r1` target, `r2` reference. |
| `occlusion-partial` | A still post covers part of a moving card. | The card. |
| `occlusion-full` | A panel slides over a still card and away. | The card. |
| `occlusion-full-moving` | A moving card passes behind a still panel and comes out elsewhere. | The card. |
| `textureless` | A flat card over a flat background. | The card. |
| `cut` | A hard cut to another scene at frame 18; the card exists before it only. | The card. |
| `panel-button` | A panel 40 % of the width slides in while a 24x24 button scales from 1 to 1.25. | The button. |
| `panel-only`, `button-only` | Each of the two alone. | The button (still in `panel-only`). |
| `fade` | Still pictures dim to 60 % with an offset. | A still card. |
| `parallax` | Two layers; the far one (top half) moves at 0.4 of the near one. | A card on the near layer. |
| `roll` | The camera rolls 1 degree per frame. | None. |
| `perspective` | A camera moving along a tilted ground plane. | None. |
| `pan-h264` | A pan with a small object, H.264 at QP 22, with noise. | The object. |
| `zoom-h264-portrait` | An off-centre zoom in portrait, H.264 at QP 22, with noise. | A world card. |
| `vfr-offset` | A constant 150 px/s pan with intervals of 20 to 100 ms and a first timestamp of 1 s. | A card. |
| `pan-720p`, `scroll-720x1280` | Representative sizes for time and memory (H.264 for the portrait one). Not in the test set. | An object, a card. |

## Expectations (label side)

Set by the renderer from its own truth, per pair:

- **Global**: `abstain` when the background has no single similarity transform (cut, parallax, perspective, roll) or no texture; when content outside the targets that moves unlike the background covers at least half of the picture. `either` when it covers 20 % to 50 %. Otherwise `measurable`.
- **A region**: `abstain` when its object is flat, changes its appearance every frame, is absent on either side of the pair (a cut), or is less than 20 % visible on either side. `either` from 20 % to 60 %. Otherwise `measurable`.

## Tolerances (fixed before the first evaluation)

Each estimate is scored once per pair:

| Outcome | When |
| --- | --- |
| correct | Measured where `measurable` or `either`, within every tolerance below. |
| inaccurate (failure) | Measured where `measurable` or `either`, outside a tolerance. |
| incomplete (failure; since the review of `13caf3f`) | Measured where `measurable` or `either`, within every tolerance given, but with an applicable quantity left unknown (see "Scoring"). |
| measured where abstention was required (failure; formerly "false confidence") | Measured where `abstain`. |
| abstained | Not measured where `measurable`. Lowers coverage; not a failure. |
| correct abstention | Not measured where `abstain`. |
| either, abstained | Not measured where `either`. |

`ambiguous` counts as not measured.

| Quantity | Tolerance |
| --- | --- |
| Global endpoint error (mean over a 5x5 grid spanning the picture) | 0.25 px + 2 % of the true displacement at the centre |
| Global scale error | 0.002 |
| Global direction error at the centre | 5 degrees, when the true displacement there is at least 2 px |
| Region endpoint error at the reported box centre | 0.5 px + 5 % of the true displacement |
| Region scale error | 0.01 |
| Region direction error | 10 degrees, when the true displacement is at least 2 px |
| Residual endpoint error (when measured) | 0.6 px + 5 % of the true residual |
| Residual scale ratio (since the review of `13caf3f`) | 0.012 (the region's 0.01 plus the global 0.002) |
| Differential displacement error (when shown) | 0.75 px + 5 % of the true difference; scale ratio 0.015 |
| Visibility (scored apart) | the reported visible fraction within 0.25 of the true visible share at `pos` |
| False motion on a static control | measured displacement over 0.5 px, or scale off by more than 0.005 (region) or 0.002 (global), where the truth is still |

Usable coverage is correct over `measurable`. Direction errors in degrees, magnitude and endpoint errors in pixels, scale errors, confidence, visibility, time and memory are reported as distributions per scene, with raw counts.

## Scoring

`scripts/rm03_score.py` scores the reports, and the `motion_regions` test scores them again in Rust (`crates/retina/tests/rm03_score`) with the same rules. The definitions below replaced the first ones with the review of `13caf3f`, and were frozen with the regression controls (seed 4) before any of that review's fixes was evaluated. Both scorers must give the counts written by hand in `scoring-controls.json` (22 controls: exact reports, null and wrong scales and ratios, scale-only differentials, honest abstentions, tiny and partly visible boxes, zooms), and the `python_and_rust_scorers_agree` test compares their counts on real reports of both trackers.

**Rows.** Both scorers walk the truth, not the report, and score four kinds of rows:

- global: every truth pair;
- regions: every region the scene names, per pair;
- residual: one per region and pair;
- differential: one per target and pair when the scene has a reference.

A report that misses, repeats or adds a pair, a region row, a residual or a differential row is rejected, and so is one that lists fewer pairs than it analysed. A run with nothing scored, or a `--cases` name the set does not have, ends the evaluation without a decision (exit status 1 or 2). The denominators are therefore fixed by the truth and are the same for both trackers. The rule refuses to compare trackers scored on different denominators.

**Expectations of derived rows.**

- A residual is `measurable` when the global motion and the region are both `measurable`. It is `abstain` when either is `abstain` or the background has no single transform, and `either` otherwise.
- A differential is `measurable` when the target and the reference are both `measurable`. It is `abstain` when either is `abstain`, and `either` otherwise.

**Quantities.** Each row carries two quantities: global and regions a displacement (with its direction) and a scale; residuals and differentials a displacement and a scale ratio. Whether a quantity is applicable comes from the truth alone:

| Quantity | Applicable when |
| --- | --- |
| Displacement (global, region, residual) | The truth has the transforms involved. |
| Differential displacement | The pair is zoom-free: the true scales of the target, the reference and the background are within 0.002 of 1, without rotation. Under a zoom a displacement depends on where it is taken. |
| Global scale | The background has a similarity transform. |
| Region scale | The object has a similarity transform, its box at the pair's first frame is at least 24 working pixels on its shorter side (media pixels times min(1, `--max-side` / longer side)): the documented minimum for a scale; and at least 60 % of it is visible on both frames (below that the label policy itself only says `either`). |
| Residual scale ratio | The region scale and the global scale are both applicable. Tolerance 0.012: the region's 0.01 plus the global 0.002, since a ratio of two scales near 1 is off by about the sum of their errors. |
| Differential scale ratio | Both regions' scales are applicable. Tolerance 0.015 (as before). |

On a measured row, a quantity is `correct` or `wrong` when the report gives it (a value given is judged even where it is not applicable), `unknown` when it is applicable and left null, and `inapplicable` otherwise (also when the truth cannot judge a given value: a rotation has no uniform scale).

**Outcomes.** A row measured where its expectation is `measurable` or `either` is:

- `inaccurate` when a quantity is wrong;
- else `incomplete` when an applicable quantity is unknown;
- else `correct`.

The other outcomes are as in the table above: `measured_when_abstain`, `abstained`, `correct_abstention`, `either_abstained`. `ambiguous`, and a differential that is not `shown`, count as not measured.

**Metrics, with their numerators and denominators.**

| Metric | Numerator | Denominator |
| --- | --- | --- |
| Failures (decision step 1) | inaccurate + incomplete + measured_when_abstain rows, all four kinds | every scored row, all four kinds (the 2 % margin is of this) |
| Usable coverage (decision step 2) | correct rows whose expectation is `measurable`, all four kinds | rows whose expectation is `measurable`, all four kinds |
| Coverage of one kind | the same, for that kind | that kind's `measurable` rows |
| Coverage of a quantity | rows of that kind with the quantity `correct` and expectation `measurable` | that kind's `measurable` rows where the quantity is applicable |
| Wrong / unknown counts of a quantity | measured rows (not `abstain`) with the quantity wrong / unknown | listed with the quantity's applicable rows |

An applicable quantity left unknown is therefore never better than a wrong one: putting `null` in place of a bad scale changes neither the failures nor the coverage. A row the tracker declines to measure (an honest abstention) is not a failure; it lowers coverage. Until the review of `13caf3f` the decision's coverage counted global and region rows only, and a null scale neither passed nor failed a row; both are now as above. Displacement, scale and visibility errors, confidence on correct, inaccurate, incomplete and `measured_when_abstain` rows, time and memory are reported apart.

## Regression controls (seed 4) and acceptance criteria

`retina gen --scenario motion-rm03 --seed 4` writes regression controls for the review of `13caf3f`. They were frozen, with the scoring definitions above and the criteria below, before any of that review's fixes was evaluated. The renderer, the textures (band-limited, as in seed 3) and the label policy are those of the other seeds; seeds 1 to 3 are unchanged.

| Case | What happens |
| --- | --- |
| `y-panel{55,66,6675,75,85}` | A panel 55, 66, 66.75, 75 or 85 % of the width slides in from the right and eases to rest over 30 frames, over a still background, beside a still 32 px button. |
| `y-panel75-left`, `y-panel75-up`, `y-panel75-broadbg` | The same at 75 % from the left, from the bottom (75 % of the height), and with a broadband background under a narrow-band panel. |
| `y-panel70-subpixel` | A panel already covering 70 % eases 9 px to the left, at most 0.45 px per pair, beside a still button. |
| `y-panel66-grow24`, `y-panel55-grow20` | A 24 px button growing to 1.25 beside a 66 % panel; a 20 px button growing to 1.3 beside a 55 % panel. |
| `y-grow20`, `y-grow20-moving` | A 20 px button growing to 1.3 over 29 pairs, still and moving 3 px per pair. |
| `y-pulse{16,20,22,24,32}` | A button of that size growing to 1.25 and back over 29 pairs. |
| `y-grow20-occluded`, `y-grow20-cut`, `y-grow20-rotate`, `y-grow20-mixed` | The growing 20 px button with a bar sliding over it, a cut after which it is gone, a turn of 4 degrees per pair, and a 40x20 box that holds as much background. |
| `y-pan-smallfg`, `y-scroll-header`, `y-zoom`, `y-slow-pan` | Controls that must stay measured: a pan with a small untargeted object moving its own way, a scroll of 6 px per pair under a header of 11 % of the height, a zoom of 1 % per pair, a pan of 0.3 px per pair. |

Acceptance criteria, for both trackers unless stated:

1. On every pair whose global expectation is `abstain` (moving content other than the background covers half the picture or more, moving by more than 0.5 px), the global motion is not measured and no residual is measured.
2. The still buttons get no invented movement: no false motion, and no measured residual over 0.25 px where the global motion is measured.
3. The growing buttons beside a panel are measured with good local evidence: the 24 px one with a fitted scale within tolerance on at least 90 % of its measurable pairs; the 20 px one with a correct displacement on at least 90 %.
4. The small growing and pulsing targets (16 to 32 px) have a correct displacement on at least 90 % of their measurable pairs, a scale only where it is applicable and right, and no measured row where the expectation is `abstain` (occlusion, cut, rotation, mixed box).
5. The pan, scroll, zoom and slow-pan controls are measured on every measurable pair with no failure.
6. On seed 3, the default tracker keeps no failure; block has at most 5 region scales outside the 0.01 tolerance and none off by more than 0.02.

## Expanded set (seed 3) and the protocol for the review fixes

Seed 3 was frozen in its own commit before any fix for the review of `73cc059` was evaluated. Its textures are band-limited sums of 24 cosines:

- narrow band: wavelengths of 10 to 24 px;
- broadband: wavelengths of 4 to 60 px.

The layouts are new. It is not derived from seeds 1 or 2, and seed 2 is not used to tune anything. Speeds are in pixels per pair at 30 fps.

| Case | What happens |
| --- | --- |
| `x-reg{16,32,48}-v{6,9,12}` | A square object of 16, 32 or 48 px moves 6, 9 or 12 px per pair at 15 degrees over a still narrow-band background (320x180, 11 pairs). |
| `x-reg32-v{6,9,12}-broad` | The same at 32 px with broadband textures. |
| `x-pan{16,24,32}`, `-broad` | The camera pans 16, 24 or 32 px per pair (and a quarter of that vertically) with a 32 px world card. |
| `x-hd@{1920,1280,960,900,640}` | One 1920x1080 scene, a smooth pan of 7.2 px per pair and a 48 px world object, measured with `--max-side` 1920, 1280, 960, 900 and 640. |
| `x-portrait-reg32-v9` | A 32 px object at 9 px per pair in a 180x320 picture. |
| `x-scroll-fast` | A portrait scroll of 24 px per pair under a fixed header. |
| `x-vfr-gap` | A pan of 120 px/s with 33 ms intervals and one of 233 ms (28 px). |
| `x-still`, `x-flicker-h264`, `x-fade` | Still pictures: narrow band; H.264 with a per-frame brightness flicker of up to ±15 and noise; a fade to half. |
| `x-textureless-edges` | Flat colours with edges only and a flat card moving. |
| `x-rotate2`, `x-rotate8` | A 40 px card turning 2 or 8 degrees per pair about its centre. |
| `x-mixed-box` | A box that holds a 24 px card moving 3 px per pair and as much still background. |
| `x-panel-rest` | A panel covering 55 % of the width eases to rest over a still background; a still 24 px button. |
| `x-zoom-tiny`, `x-zoom-tiny-ref` | A 2 % per frame zoom about (300, 20) with a 12x12 world card; the second adds a 14x14 world reference. |
| `x-small-zoom` | A genuine small zoom, 0.3 % per pair about the centre, with a 40 px world card. |
| `x-local-scale` | A 40 px button growing 3 % per pair on a still background. |
| `x-unstable-ref` | A target moving 4 px per pair and a reference whose appearance changes every frame. |

Label-side expectations add two rules to those above:

- A region whose object turns 3 degrees or more per pair is `abstain`; from 0.5 degrees it is `either`.
- A region whose box is less than 75 % covered by its object at the first frame is `abstain` (the box mixes motions).

Rotating truth transforms are exported as a 2x2 matrix `a` with `t`.

Protocol:

1. Run `scripts/motion_rm03_eval.py --seed 3` on the code under review, before any fix, and keep its results as the "before" evidence.
2. Develop the fixes. The independent review's own scenes (read only) are counterexamples to check against.
3. Run seeds 3 and 1 on the final code, both trackers in matched serial order. Choose the default with the rule below, applied to seed 3, the expanded set. Seed 1 is reported for continuity.
4. Run seed 2 once, at the end, to reproduce and report. Nothing is tuned on it.
5. Report the observed reach apart from the theoretical search bound. The observed reach is, per tracker, the largest speed of the region and pan grids at which every pair of the case is measured within tolerance. The theoretical bounds are the `method.search_bound_working_px` and `method.tracker_reach_working_px` the command reports.

## Choosing the default tracker

Both trackers get the same points, windows, validity checks and fits. The rule, fixed before the evaluation:

1. The tracker with fewer failures over every scene: inaccurate plus measured where abstention was required (and, since the review of `13caf3f`, incomplete; see "Scoring" for the rows counted).
2. If the failures differ by at most 2 % of the scored estimates, the one with more usable coverage.
3. If coverage differs by at most 2 percentage points, the one with less CPU time per pair.

Timing uses matched serial runs on one machine: per scene, one untimed warm-up per tracker, then the order block, flow, flow, block (twice by default), with the same thread settings; the medians are kept. Every run's report must be identical apart from its timing field.

## Result of the comparison (fixes for the review of `73cc059`)

Scored with the definitions of that time (a null scale neither passed nor failed a row; decision coverage over global and region rows only). The results with the current definitions are in the next section.

Final code, `scripts/motion_rm03_eval.py` with its default matched serial order (one warm-up, then block, flow, flow, block, twice). Every row is scored on the truth denominators, which are the same for both trackers. A failure is an inaccurate estimate or an estimate made where abstention was required.

| Set | Tracker | Scored rows | Failures | Usable coverage | Median CPU ms/pair | Max RSS MiB |
| --- | --- | --- | --- | --- | --- | --- |
| seed 3 (decision) | block | 1,482 | 3 | 0.9862 | 389 | 256 |
| seed 3 (decision) | flow | 1,482 | 0 | 0.9942 | 55 | 168 |
| seed 1 (continuity) | block | 2,818 | 1 | 0.9850 | 550 | 255 |
| seed 1 (continuity) | flow | 2,818 | 0 | 0.9863 | 76 | 254 |
| seed 2 (held out, run once) | block | 2,818 | 2 | 0.9823 | 545 | 254 |
| seed 2 (held out, run once) | flow | 2,818 | 0 | 0.9843 | 79 | 243 |

On seed 3 the failures differ by 3 of 1,482 (0.2 %) and the coverage by 0.8 points, both within the 2 % margins. The rule therefore picks **flow** at step 3: about 7x less CPU per pair. Flow also has no failure on any of the three sets. Every block failure is a region scale error of 0.011 to 0.016 (tolerance 0.01) on a box of 24 to 40 px: `x-portrait-reg32-v9`, `x-panel-rest`, `occlusion-full-moving` and `occlusion-partial`. Displacement was within tolerance in each of them.

By kind of row, seed 3:

| Rows | Tracker | Correct | Inaccurate | Abstained where measurable | Endpoint error median / max (px) | Scale error max | Scale unknown | Scale coverage |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| global | block | 441 | 0 | 0 | 0.014 / 0.060 | 0.0002 | 0 | 1.0 |
| global | flow | 441 | 0 | 0 | 0.0006 / 0.018 | 0.0001 | 0 | 1.0 |
| regions | block | 426 | 3 | 9 | 0.025 / 0.315 | 0.0118 | 123 | 0.687 |
| regions | flow | 433 | 0 | 5 | 0.008 / 0.244 | 0.0044 | 101 | 0.754 |
| residuals | block | 417 | 0 | 9 | 0.031 / 0.298 | - | - | - |
| residuals | flow | 421 | 0 | 5 | 0.008 / 0.240 | - | - | - |
| differentials | both | 0 | 0 | 13 | - | - | - | - |

The 13 measurable differentials are all in `x-zoom-tiny-ref`: a 12x12 and a 14x14 world card under a 2 % zoom. Neither box has a scale, and the picture zooms, so neither the scale ratio nor the displacement difference is justified, and the command says `not_justified`. The code under review showed 9 (block) and 6 (flow) of them as correct only because it reported both unfitted scales as 1.0, which is also the true ratio. The other 5 and 8 were inaccurate.

The same evaluation on the code under review (`73cc059`, seed 3, one timed repetition) gave block 88 failures and flow 62, with coverage 0.881 and 0.836. The rule then picked block at step 2. Flow abstained on most or all pairs of `x-reg16-v9`, `x-reg16-v12`, `x-reg32-v9`, `x-reg48-v12` and `x-reg32-v12-broad`, and on every pair of the narrow-band pans of 16, 24 and 32 px per pair. Both trackers had inaccurate region scales on 16 px boxes (for example 6 of 11 pairs of `x-reg16-v6` with flow), and both measured the mixed box where abstention was required (10 pairs each).

## Result after the review of `13caf3f`

Historical: these are the results of the code at `2f11d95`, superseded by later fixes. The current results (code at `759a268`) are in "Seed-4 acceptance after the review of `2f11d95`" below, where the literal seed-4 criterion 4 is recorded as not met.

Code at `2f11d95`, `scripts/motion_rm03_eval.py` with its default matched serial order, scored with the definitions in "Scoring" (failures include incomplete rows; coverage over all four kinds of rows). Before: the code under review, the same sets and scoring, one timed repetition.

| Set | Tracker | Failures before → after | Usable coverage before → after | Median CPU ms/pair | Max RSS MiB |
| --- | --- | --- | --- | --- | --- |
| seed 3 (decision) | block | 43 → 7 | 0.9467 → 0.9691 | 395 | 285 |
| seed 3 (decision) | flow | 0 → 0 | 0.9822 → 0.9807 | 57 | 165 |
| seed 1 | block | 2 → 2 | 0.9801 → 0.9784 | 560 | 241 |
| seed 1 | flow | 0 → 0 | 0.9818 → 0.9818 | 78 | 240 |
| seed 4 (controls) | block | 292 → 135 | 0.9030 → 0.9309 | 406 | 49 |
| seed 4 (controls) | flow | 287 → 147 | 0.8921 → 0.9184 | 63 | 48 |
| seed 2 (held out, run once) | block | → 6 | → 0.9725 | 573 | 243 |
| seed 2 (held out, run once) | flow | → 2 | → 0.9773 | 82 | 240 |

Seed 3, 1,482 rows: failures differ by 7 (0.5 %) and coverage by 1.2 points, so the rule picks **flow** at step 3 (about 7x less CPU per pair). Seeds 1, 2 and 4 give the same choice. Block's 7 failures on seed 3 are 5 region scales outside 0.01 (at most 0.012 off) and one region and one residual whose scale was left unknown, all on the 24 px button of `x-panel-rest` and in `x-portrait-reg32-v9`.

Coverage by kind on seed 3 (correct over `measurable` rows; displacement and scale or ratio coverage over the rows where each applies):

| Tracker | Global | Regions (displacement, scale) | Residuals (displacement, ratio) | Differentials |
| --- | --- | --- | --- | --- |
| flow | 435/436 | 426/431 (0.988, 1.0) | 408/414 (0.986, 0.997) | 0/13 |
| block | 435/436 | 416/431 (0.979, 0.982) | 403/414 (0.976, 0.994) | 0/13 |

The one global row lost is in `x-panel-rest`: a second layer of 15 % or more now withholds the attribution there. The 13 differentials are those of `x-zoom-tiny-ref` (`not_justified`, see "Result of the comparison" above).

Seed 4 against its acceptance criteria (both trackers):

1. Met. No global motion and no residual is measured on the 92 pairs where the label policy requires abstention (before: 46 with flow, 48 with block; 73cc059: 45 and 47, plus 17 inaccurate global rows each).
2. Met. The still buttons beside the panels get no false motion and no residual over 0.25 px.
3. Not met with flow for the 24 px growing button: a fitted scale within 0.01 on 25 of 29 pairs (86 %), as before the fixes; block meets it. The four errors come every 5 pairs, 0.011 to 0.017 above the truth, with a `scale_se` seven times the usual: the button's sharp edge moves 0.09 px per pair per side, and the renderer's 2x2 sampling moves it by half pixels. The 20 px button beside its panel is measured on 29 of 29 pairs.
4. Partly met. The growing and pulsing targets of 16 to 32 px have a correct displacement on every measurable pair, with both trackers. Flow gives no wrong scale; block gives 5 (2 on `y-pulse22`, 3 on `y-pulse24`, at most 0.016 off). Two controls fail:
   - The turning button (`y-grow20-rotate`, 4 degrees per pair) is measured on its first 5 pairs, where the policy requires abstention: a 20 px box turning that much keeps every point within the inlier tolerance (13caf3f: 4 or 5; 73cc059: 10 or 11).
   - The mixed box (`y-grow20-mixed`, half background) is measured on all 29 pairs: the button grows about its still centre, so both halves of the box move alike to within 0.1 px, and nothing in the pixels shows that the box is mixed (as before).
   - On the pairs where the growing button is 24 to 26 px, its scale is often still unknown (incomplete rows): the scale needs points spread 6 px from their centre, which such a box barely gives.
5. Met. The pan with a small object of its own, the scroll under an 11 % header, the zoom and the 0.3 px per pair pan are measured on every measurable pair with no failure.

On the review's own scenes (read-only, scored by an independent checker with the same label policy), no global motion or residual is measured where abstention is required on the panels easing to rest (`restb66/75/85`, `rest60/75`; before: 38 pairs with flow and 34 with block over those five scenes). The 20 px growing button and the 16, 20 and 22 px pulses are measured on 29 of 29 pairs (before: 14, 26, 20 and 20). Two scenes lose pairs:

- the review's `scroll-header-footer`, whose still header and footer hold 21 % of the points: global ambiguous on all pairs (that content covers 24 % of the picture, `either` under the label policy);
- `button-on-panel`, a growing button moving faster than its panel: 10 pairs instead of 13, once its box, sized by its appearance, passes 25 px and the tracking window grows from 9 to 11 px over the panel.

## Seed-4 acceptance after the review of `2f11d95`

`scripts/rm03_criteria.py` checks the six criteria above literally, for both trackers, over truth rows (exit status 1 when one is not met), and the `motion_regions` test `seed4_acceptance_criteria_as_frozen` does the same (ignored by default: `cargo test -p retina --test motion_regions -- --ignored seed4_acceptance`). Matched serial evaluations, 2 repetitions, before (`2f11d95`) and after:

| Criterion | flow before → after | block before → after |
| --- | --- | --- |
| 1. No global or residual where abstention is required (92 pairs) | met → met | met → met |
| 2. Still buttons: no false motion, no residual over 0.25 px | met → met | met → met |
| 3. 24 px growing button: fitted scale within 0.01 on 27 of 29 | 25 → **29** | 15 → **29** |
| 3. 20 px growing button: right displacement on 27 of 29 | 29 → 29 | 29 → 29 |
| 4. Growing and pulsing targets: right displacement on 90 % | 242 of 242 → 242 of 242 | 242 of 242 → 242 of 242 |
| 4. Scales wrong | 0 → 0 | 5 → **0** |
| 4. Scales given where the truth makes them inapplicable | 2 → 2 | 1 → 2 |
| 4. Rows measured where abstention is required: turning button | 5 → **0** | 5 → **0** |
| 4. Rows measured where abstention is required: mixed box | 29 → 29 | 29 → 29 |
| 4. Rows measured where abstention is required: cut, occlusion | 0 → 0 | 0 → 0 |
| 5. Pan, scroll, zoom and slow pan | met → met | met → met |
| 6. Seed 3 bounds | met (0 failures) → met (0) | met (5 scales out, max 0.0119) → met (0, max 0.0045) |

Criteria 1, 2, 3, 5 and 6 are met by both trackers; **criterion 4 is not** (exit status 1), for two reasons:

- **The mixed box is not observable from its pixels.** `y-grow20-mixed` holds the growing button and as much still background. A still card whose texture is the background under it, holding the same button, renders the same pictures, so any tracker gives the same report for both; but the box's label says `abstain` (half background) and the card's `measurable`. The test `mixed_box_is_indistinguishable_from_a_still_card` scores the one report against both truths: each of the 29 rows is either a measurement where the box must abstain or an abstention where the card is measurable, and every row measured is right for the card. The measured displacement (about 0.01 px), and the scale where given (within 0.01 of 1), are therefore valid for the box's content as a still card; only the claim that the box holds one object is not.
- **Two pulse scales sit on the 24 px boundary.** On `y-pulse22`, at pairs 3 and 26 the truth's box is 23.76 px (a scale is not applicable under 24 px) while the tracker's box, 23.4 to 23.6 px, already gives its points the spread a scale needs (the threshold depends on the box the region was given). Both scales are right (errors 0.002 and 0.005). A rule refusing a scale under a 24 px box of its own moved the error to the other side: on seeds 3 and 1, still 24 px boxes tracked at 23.9 px lost scales the truth says are applicable (flow: 0 to 10 and 0 to 29 failures), so it was not kept. Telling 23.76 from 24.0 px needs the box's size to better than its estimate's 0.2 to 0.4 px.

What changed (`db34336`, `7a6ead0`):

- A region's tracking windows no longer reach past its box: they were sampled at least their radius inside it, and a radius recomputed from a grown box (4 to 5 px at 25 px) took in the background, whose edge the renderer steps by half pixels. Flow's 24 px button had a scale 0.011 to 0.017 too high every 5 pairs; the review's `button-on-panel` (a growing button moving faster than its panel) lost its tracks after 10 pairs and is now measured on 35 of 35, with both trackers.
- Block matching refines its parabolic sub-pixel step with a gradient step at full resolution. Its region scales on seed 3 now err by at most 0.0045 (was 0.0119, 5 over 0.01).
- A region whose matched windows turn coherently (at least 1 degree per pair, 4 standard errors) is `ambiguous` (`model_mismatch`): the 4 degree per pair turn reads 3.9 to 4.4 degrees on its first five pairs, with an error of about 0.4; the growing buttons read under 0.1.

Seed 4 in full (failures = inaccurate + incomplete + measured where abstention was required; coverage over all four kinds):

| Tracker | Failures | Coverage | Global ok / abstained | Regions ok / wrong / unknown / measured-where-abstain | Residuals ok / wrong / unknown / measured-where-abstain | CPU ms/pair | Max RSS MiB |
| --- | --- | --- | --- | --- | --- | --- | --- |
| flow, 2f11d95 | 147 | 0.9184 | 549 / 31 | 634 / 4 / 40 / 34 | 430 / 1 / 34 / 34 | 62.8 | 48 |
| flow, now | 132 | 0.9212 | 549 / 31 | 638 / 0 / 40 / 29 | 431 / 0 / 34 / 29 | 61.3 | 46 |
| block, 2f11d95 | 135 | 0.9309 | 552 / 26 | 641 / 5 / 32 / 34 | 438 / 2 / 28 / 34 | 406 | 49 |
| block, now | 126 | 0.9201 | 543 / 35 | 641 / 0 / 37 / 29 | 428 / 0 / 31 / 29 | 397 | 48 |

Unknown means an applicable scale (or ratio) left unknown, mostly while a growing or pulsing target is 24 to 26 px. Block's 9 global pairs fewer are all in `y-panel70-subpixel`: with the refinement, block now tells the panel drifting by under half a pixel from the still background, as flow did (both 2 of 30 measured, the rest `competing_motion`; the label says `measurable` there, so this is coverage, not a failure).

Seeds 3 and 1 (matched, 2 repetitions), `2f11d95` → now: flow 0 → 0 failures on both, coverage 0.9807 → 0.9807 and 0.9818 → 0.9818; block 7 → 0 and 2 → 0 failures, coverage 0.9691 → 0.9869 and 0.9784 → 0.9801. CPU per pair: flow 56.7 → 60.5 and 77.9 → 78.9 ms, block 395 → 415 and 560 → 596 ms (shared host; the block refinement adds one Lucas-Kanade solve per point); max RSS flow 165 → 192 and 240 → 255 MiB, block 285 → 284 and 241 → 253 MiB. The rule still picks **flow**: on seed 3 the failures are equal (0) and the coverage differs by 0.6 points, so step 3 (CPU) decides.

## Observed reach

Search bounds, in working pixels: the coarse search covers ±48 (`search_bound_working_px`) and refines from level 1 of the pyramid. The trackers' own reach without that start (`tracker_reach_working_px`) is a theoretical bound only. Observed reach, final code, both trackers alike unless stated. A cell is pairs measured within tolerance out of pairs; the rest are abstentions (no inaccurate estimates).

| Motion | Seed 3 (frozen set) | Independent review's scenes |
| --- | --- | --- |
| Global pan, narrow band and broadband | 16, 24, 32 px/pair: 7/7 each | 8, 16, 24, 32, 48 px/pair: 7/7 each |
| 1080p pan of 7.2 px/pair at `--max-side` 1920, 1280, 960, 900, 640 | 11/11 at each | 11/11 at each |
| Regions of 32 and 48 px | 6, 9, 12 px/pair: 11/11 each (block: 10/11 in portrait at 9, a scale error) | 32 px at 3 to 16 px/pair, 48 px at 3 to 12: 9/9 each |
| Regions of 24 px | - | 2.6, 5.1, 7.7, 10.2 px/pair: 15/15 each; 15.4 px/pair: 13/15 |
| Regions of 16 px | 6: 11/11; 9: flow 6/11, block 2/11; 12: 11/11 | 3: 9/9; 6: flow 2/9, block 6/9; 9: 9/9; 12: flow 6/9, block 8/9 |
| 48 px object in the 1080p scene | measured at every `--max-side` | lost at 640 (16 working px) |

So global motion and regions of 32 px or more were followed up to the fastest speed tested. A 16 px region is followed or not depending on its texture, not on its speed: a 16 px box on a fine texture holds too few points that survive the validity checks. When it is not followed it abstains (`no_correspondence`, then `region_lost`); a lost region is taken up again only where it was held. The review's `small-moving-bg` (a 16 px object on a fine texture over a moving background) is measured on 2 (flow) and 1 (block) of 39 pairs, as before the fixes. A region's scale needs a box of about 24 px: every 16 px region has `scale` null.

## Time and memory

Median CPU time per pair over all scenes, all threads (decode plus 4 worker threads), test-profile binary, shared host at load 13 to 16: see the comparison above. Flow costs about 55 to 80 ms per pair and block about 390 to 550 ms. Those numbers compare the trackers on matched serial runs; they are not publishable timings.

Peak RSS for a long video: a 1280x720 30 fps H.264 test pattern (`testsrc2`, 100 s), 3 targets, measured with `/usr/bin/time`:

| Pairs analysed | Pairs listed | flow MiB | block MiB |
| --- | --- | --- | --- |
| 119 | 119 | 256 | 244 |
| 1,199 | 1,199 | 271 | 278 |
| 2,000 | 2,000 | 294 | - |
| 2,999 | 2,000 | 299 | - |

Memory grows with the listed report (about 20 KB per pair with 3 regions) until 2,000 pairs, then stays nearly flat (+4.5 MiB from 2,000 to 2,999 pairs). The rest is the two picture pyramids and the 64 MiB queue of decoded pictures. Most regions of the test pattern are unknown (flat colours), which does not change what is kept per pair.

With the fixes for the review of `13caf3f`, CPU time per pair is unchanged within the noise of a shared host (seed 3: flow 56.8 → 56.7 ms, block 400 → 395 ms; the appearance search runs only for boxes without a scale, and the layer checks only on the global points), and so is peak RSS (seed 3: flow 160 → 165 MiB, block 280 → 285 MiB).
