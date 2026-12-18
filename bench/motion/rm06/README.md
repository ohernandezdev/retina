# RM-06 synthetic controls and acceptance criteria

These scenes belong to [Retina Motion RM-06](../../../docs/retina-motion.md#rm-06--compare-runs-and-stabilize-the-interface). Code draws them (`crates/retina/src/motion/rm06.rs`) and Retina's own H.264 encoder writes them. Nothing is recorded from a real application, nothing here is a demonstration, and no result here is a performance claim.

```sh
retina gen --scenario motion-rm06 --seed 1 --out rm06
```

This file, the scenes, their truth, the matching rules and the acceptance criteria were committed before `motion review` and `motion compare` were written. The criteria below are not relaxed after the evaluation. The expected results derive from the scene parameters (the frame a jump was drawn at, the frames a recorder dropped), never from the output of a detector.

## What the commands get, and what they never get

`rm06/` holds:

- `recordings/r01` ... `r18`: each a `session.json`, an `events.jsonl` and a `clip.mp4`, with neutral names. No file there says what a scene contains.
- `pairs.json`: 17 pairs `p01` ... `p17`, each only a `before` and an `after` path.
- `labels/`: the truth, for evaluation only. `labels/rNN.json` gives the drawn card centre and the pts of every display slot, the jumps and the capture gaps. `labels/pNN.json` gives the pair's name and the expected result. No session references them and no command reads them; a consumer that reads them is not testing anything.

## Recordings

Every recording is 90 frames at 30 fps of a 320x180 picture (a textured background, a 40x40 textured card at y = 90), unless said. The card's x is 60, plus a linear move, plus jumps (a jump is a permanent shift). The default move is 90 px from frame 20 over 30 frames (3 px a frame). The trace holds a marker `tap` at frame 18, a run `card.slide` (id 1, target `card`, declared 1 s) from frame 20 to 50, and one `obj` row per engine frame for `card`; the catalog is `card.slide` and `card.fade` (`card.fade` is never triggered). The manifest has one region, `card`, with the drawn box at frame 0, and two anchors (frame 0 and the last frame, uncertainty 2 ms).

| Recording | What differs |
| --- | --- |
| `r01`, `r02` | The default, twice (two copies). |
| `r03`, `r04` | A jump of 30 px at frame 35 (the card moves 33 px between frames 34 and 35). Two copies. |
| `r05` | A 256x144 viewport, the whole scene scaled by 0.8 (card 32 px, move 72 px). |
| `r06` | The recorder dropped 4 frames before display slot 35 (media timestamps skip them; 94 engine frames, 90 media frames). |
| `r07` | The trace holds object samples only: no marker, no run. |
| `r08` | Cut off after frame 31 (32 frames); the run has no end row. |
| `r09` | 100 frames, three taps at 8, 38, 68 and three runs of `card.slide` (ids 1, 2, 3) from frames 10, 40, 70, each 15 frames: right 45 px, left 45 px, right 45 px. |
| `r10` | As `r09`, with a jump of 20 px at frame 47 (in run 2). |
| `r11` | As `r09`, with a jump of 20 px at frame 77 (in run 3). |
| `r12` | As `r09` with two taps and two runs. |
| `r13` | The default, but the run id is the string `"1"`. |
| `r14` | The same 90 px over 45 frames (run 20 to 65, declared 1.5 s). |
| `r15` | 120 px in the same 30 frames. |
| `r16` | A `realtime_device` session with a monotonic clock 1.5 s ahead of the media; the same pictures as `r01`; two anchors. |
| `r18` | Three taps and runs as `r10`; the second run jumps 20 px at frame 47 and the third at frame 77 (two defects). Added after the independent review. |
| `r17` | As `r16` with the clock 3.2 s ahead and variable spacing: intervals of 2700 and 3300 ticks (1/90000 s) alternating; the card follows the same path in real time. |

## Pairs and expected results

`overall` is the worst outcome by the precedence of the contract: `regression` > `insufficient_evidence` > `incomparable` > `fixed` > `unchanged`; the exit status is 10, 11, 12, 0, 0. A unit key is `kind:name#occurrence`: `marker:tap#1`, `run:card.slide#2`. The action window is the default, 250 ms before the action to 500 ms after; a run's window runs from 100 ms before its start to the longer of the two runs plus 250 ms.

| Pair | Before | After | What it tests | `overall` | Units | Items |
| --- | --- | --- | --- | --- | --- | --- |
| `p01` | `r03` | `r01` | a fixed defect | `fixed` | tap unchanged; run fixed | `position_jump` of `card`, fixed |
| `p02` | `r01` | `r03` | a new regression | `regression` | tap unchanged; run new regression | `position_jump`, new regression |
| `p03` | `r03` | `r04` | the same defect in both | `unchanged` | both unchanged | `position_jump`, unchanged |
| `p04` | `r01` | `r02` | clean in both | `unchanged` | both unchanged | none |
| `p05` | `r01` | `r05` | a different viewport | `incomparable` | both incomparable | none |
| `p06` | `r03` | `r06` | negative control: the defect's frames fall in a capture gap | `insufficient_evidence` | tap unchanged; run insufficient | `position_jump`, insufficient |
| `p07` | `r03` | `r07` | negative control: the marker and the run are missing from the after trace | `insufficient_evidence` | both insufficient (unit missing in after) | none |
| `p08` | `r03` | `r08` | negative control: the after recording ends before the window | `insufficient_evidence` | both insufficient | none |
| `p09` | `r10` | `r09` | repeated actions, one fixed | `fixed` | taps 1 and 3, runs 1 and 3 unchanged; tap 2, run 2 fixed | `position_jump` in tap 2 and run 2, fixed |
| `p10` | `r09` | `r12` | three instances against two: not matched by guessing | `incomparable` | all six incomparable | none |
| `p11` | `r03` | `r13` | typed run ids `1` and `"1"` are different runs | `insufficient_evidence` | tap unchanged; run incomparable | none |
| `p12` | `r16` | `r17` | a different clock offset and variable spacing, the same real motion | `unchanged` | both unchanged | none |
| `p13` | `r01` | `r14` | the same motion, slower | `unchanged` | both unchanged | none |
| `p14` | `r01` | `r15` | other geometry, still continuous | `unchanged` | both unchanged | none |
| `p15` | `r01` | `r16` | a different capture mode | `incomparable` | both incomparable | none |
| `p16` | `r10` | `r11` | mixed outcomes | `regression` | taps and runs 1 unchanged; 2 fixed; 3 new regression | `position_jump` fixed in tap 2 and run 2; new regression in tap 3 and run 3 |
| `p17` | `r18` | `r11` | a fix beside a defect that stays | `fixed` | taps and runs 1 and 3 unchanged; 2 fixed | `position_jump` fixed in tap 2 and run 2; unchanged in tap 3 and run 3 |

Expected measurements: `p12` run elapsed time differs by at most 0.05 s and is `within_uncertainty`, although the engine clocks are 1.7 s apart and the frame counts differ in each window; the card's path against time since the action is `same`. `p13` run elapsed time is `slower` by 0.5 s (tolerance 0.05 s) and the path `differs`. `p14` elapsed time is `within_uncertainty`, the path `differs`, and the continuity of both recordings is `continuous`.

## Matching rules

- **Unit.** A reported pair matches an expected unit when its key is the same; its outcome must equal the expected one. A reported unit that no expected unit names is a mismatch.
- **Item.** A reported item matches an expected item when its unit key, region and class are the same and its frames, in the before recording for a fixed or unchanged item and in the after recording for a new regression, overlap the drawn frame within 2 frames (35 for `r03`, `r04` and `r06`, 47 in `r10`, 77 in `r11`). Its outcome must equal the expected one.
- **One-sided units.** A unit that only one recording has (a missing event) is `insufficient_evidence`, never a fix or a regression, and never `incomparable`: the recordings can be compared, the evidence is missing. `incomparable` means the recordings or the instances cannot be matched (viewport, mode, instance counts, run ids).
- **Extra.** An item that matches no expected item is extra. An extra item is allowed only when its outcome is `insufficient_evidence` or `unchanged`.
- **Overall and exit.** Exact.
- **Frames and times.** An evidence image of a finding matches display slot `k` when its `pos` is `k`, its `pts` equals the label's pts of slot `k`, and its pixels at the reported crop match the redrawn slot (mean absolute luma error at most 4, the rule of RM-05).

## Acceptance criteria

1. **Outcomes.** For each of the 17 pairs, `motion compare` gives the overall outcome and exit status of the table.
2. **Units and items.** Every expected unit and item matches; there is no extra item with the outcome `fixed` or `new_regression`. This is the false-fix and false-regression count: 0.
3. **Negative controls.** `p06`, `p07`, `p08` and `p11` are never `fixed` and never a regression; `p06` keeps the before defect `insufficient_evidence` with the capture gap as its reason; `p07` and `p11` name the unit that could not be matched.
4. **Timing.** `p12`, `p13` and `p14` give the expected elapsed status, from real presentation times.
5. **Geometry and continuity.** The report gives local geometry and continuity as separate fields; `p14` has geometry `differs` and continuity `same`; `p01` has continuity discontinuous before and continuous after; no result rests on the activity of the whole picture alone.
6. **Repeats and ids.** `p09` and `p16` judge each occurrence on its own; `p10` and `p11` refuse to match, with the reason.
7. **Recording differences.** `p05` and `p15` name the differences (media size and viewport; mode) that make them incomparable; `p06` reports the capture gap.
8. **Review.** `motion review` of `r03` gives a `position_jump` finding of `card` over the frames [35, 36) with severity ranked above any recording finding, an ordered frame strip, and, with `--out`, images that match their slots (rules above) within the image and byte limits, with omissions and missing context reported.
9. **Coverage.** `motion review` of `r01` reports `card.slide` declared and seen, `card.fade` never triggered (complete trace of a valid session); the same session without a catalog reports coverage unknown.
10. **Determinism.** Two runs of each command give the same JSON apart from `cost`.
11. **Safety.** An existing `--out` is refused and left as it was; inputs are byte-identical after a run, apart from the default index; an index path that is an input is refused; limits are enforced and reported.
12. **Consumer.** `scripts/motion_consumer.py`, using only the documented command line and JSON, ingests `r03` and `r01`, retrieves the evidence of the finding, and verifies the correction (`p01` fixed, exit 0), the regression (`p02`, exit 10) and the negative control (`p06`, exit 11, certainty withheld).

### Added after the independent review of the first implementation

Criteria 1 to 12 are unchanged. These were added with `r18` and `p17`; each has a test in `crates/retina/tests/motion_compare.rs` that fails on the first implementation.

13. **Alignment limits bind both recordings.** Anchors that are honest but poor (uncertainty 0.3 s or 0.5 s, shifted by 0.2 s) on either recording never give a `fixed` or `new_regression` item or pair, in either direction, whichever recording shows the defect.
14. **No success from an incomplete comparison.** Units cut by the cap, a trace the index cut, and events outside every unit window (region or whole-picture, not capture gaps) are warnings that withhold success (exit 11, never 0); a group cut by the cap is never matched by position; an independently supported regression stays exit 10.
15. **One image and byte budget.** The files on disk and the report never exceed `--max-images` or `--max-bytes` (0, 1, odd and large values), for `review` across findings and for `compare` across both recordings and all items, and every omission is explained.
16. **The consumer verifies only a real correction.** `p01` and the clean pair `p04` are verified (0); the regression (`p02`, 20); `p03` (the defect stays), `p17` (a fix beside a defect that stays), `p06`, an incomparable pair, a warned comparison and poor anchors are withheld (21).
17. **The contract is the interface.** Every reason code, status and warning the commands emit is in `contract --json`; every one listed is emitted by the source and documented in `docs/motion-contract.md`.
18. **Outputs are refused before anything is created.** An `--out` inside an input, through missing parents, links, dangling links or `..`, and index paths that alias each other or lie inside `--out`, are refused (2), with no file or directory created and inputs unchanged; a valid external destination still works.

Matching rules, tightened: every expected item must be reported exactly once (no fallback that ignores its frames), the test and `scripts/motion_rm06_eval.py` both check it, and an extra item may only be `unchanged` or `insufficient_evidence`.

The development set is seed 1; there is no held-out seed. RM-12 owns the blind comparison.

## Amendments

- The item lists of `p09` and `p16` named only the run units. Each defect also lies inside the window of the tap unit before it (tap 2 at frame 38 reaches frame 53, tap 3 at frame 68 reaches frame 83), and the unit outcomes of the table already said so (tap 2 fixed). The item lists now name the tap units too. Found while writing the first contract test, before any result was read against the criteria; no criterion was relaxed.
- The sentence on `overall` named a precedence only; the exact rule (in `docs/motion-contract.md`) is: regression if any pair is a new regression; else insufficient evidence if any pair is insufficient, or some pairs are incomparable while others were compared; else incomparable if none could be compared; else fixed if any pair is fixed; else unchanged. The tables above agree with it.

- `r18` and `p17` were added after the independent review (a fix beside a defect that stays). The frozen recordings, pairs and labels `r01`..`r17`, `p01`..`p16` are unchanged.

## Evaluation

Reproduce, under a memory cap (the tools allocate little, but the rule is the same for every run):

```sh
retina gen --scenario motion-rm06 --seed 1 --out DIR/set                       # 18 recordings, 17 pairs, labels apart
python3 scripts/motion_rm06_eval.py --retina retina --work DIR/eval              # scores every pair against the labels
python3 scripts/motion_consumer.py --retina retina demo --work DIR/demo          # the standalone consumer, end to end
cargo test --release -p retina --test motion_compare                             # the contract and control tests
```

Measured on the development set (seed 1), release build, one run on a shared host, 320x180 recordings of 90-150 frames:

| Criterion | Result |
| --- | --- |
| 1 Outcomes | 17 of 17 pairs give the expected overall outcome and exit status |
| 2 Units and items | every expected unit and item matched exactly once, frames included; false fixes 0, false regressions 0 |
| 3 Negative controls | `p06`, `p07`, `p08`, `p11` are `insufficient_evidence` (11); none is fixed or a regression |
| 4-7 | covered by `every_pair_matches_the_frozen_truth`, `elapsed_time_...`, `geometry_and_continuity_...`, `repeats_and_typed_ids_...` and `incomparable_...` in `crates/retina/tests/motion_compare.rs` |
| 8 Review | `r03` gives `F1` `position_jump` of `card`, frames [35, 36), severity high, 6 pixel-matched images inside the limits |
| 9 Coverage | `card.slide` seen, `card.fade` never triggered; unknown without a catalog |
| 10 Determinism | identical JSON apart from `cost` |
| 11 Safety | existing `--out` refused (2) and untouched; inputs byte-identical; index path equal to an input refused |
| 12 Consumer | `p01` verified (exit 0), `p02` regression (20), `p06` withheld (21) |
| 13-18 (review fixes) | 7 tests in `motion_compare.rs` that fail on the first implementation and pass now; the consumer demo also gives `p04` 0 and `p03`, `p17` 21 |

Cost: the first run of a pair builds both indexes, 0.3-1.7 s wall for the two; a pair with fresh indexes takes a few milliseconds and about 13 MiB of resident memory. Index size is the RM-05 one. These are timings of a small synthetic set on a loaded machine, not a performance claim.

Mutation checks (a deliberate break of the production code, reverted after): ignoring capture gaps, ignoring typed run ids and ignoring window coverage each make `every_pair_matches_the_frozen_truth` and `negative_controls_withhold_certainty` fail.

## Open limitations

- Synthetic inputs only, seed 1, no held-out seed; RM-12 owns the blind comparison.
- Only a region's centre is compared; a change of size or shape is not seen unless the detector reports it.
- `fixed` and `new_regression` need an independent path check, which exists for `position_jump`, `disappearance`, `transient_gap`, `content_change` and `reappearance`; other classes stay `insufficient_evidence`.
- At most 500 units per recording, 64 items per pair, 256 anomalies per window.
- Timing-gap alerts on variable-rate recordings are information, not a verdict.
- The index lock wait (120 s) and the lock itself were tested on Linux only.
- Source only: no release, no skill, no capture tool in this milestone.
- A comparison reports events, region or whole-picture, that no unit window covers as a warning that withholds success (exit 11). A real session with sparse actions will often have such events: run `motion review` on it, or add the marker that covers them.
- Poor anchors (a placement bound over 2 median frame intervals) make every fix or regression in the pair `insufficient_evidence`, by design; the same pictures with honest, tight anchors are judged.
- The declared `uncertainty_s` of the anchors is trusted. Anchors that are consistently wrong by more than they declare (for example +0.2 s declared as ±0.002 s) cannot be detected from the input and can give a false fix or regression.
