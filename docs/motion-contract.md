# Retina Motion CLI and JSON contract (RM-06)

Development preview, source only. Nothing here ships in a release. The contract is versioned so
a consumer can be written against it; `retina motion contract` prints it from the binary, and
`scripts/motion_consumer.py` is a small consumer that uses nothing else.

Reads: an RM-05 index (`retina-motion-index/1`, built or rebuilt on demand) and the declared
information of a `motion/0.1` session (`motion validate`). Compare and review do not decode video,
except to write evidence images through the RM-05 query.

## Commands

```text
retina motion review SESSION [--media FILE] [--index FILE] [--out DIR] [--top N] [--max-images N] [--max-bytes B] [--json]
retina motion compare BEFORE AFTER [--before-media F] [--after-media F] [--before-index F] [--after-index F]
                      [--relative-ms A..B] [--out DIR] [--top N] [--max-images N] [--max-bytes B] [--json]
retina motion contract [--json]
```

`review` ranks the findings of one recording. `compare` aligns two recordings of the same
interaction, matches their units, and says for each whether a defect is `fixed`, `unchanged`, a
`new_regression`, or cannot be settled. `contract` prints this document in machine form. Without
`--json` the commands print a short text form of the same report.

## Versions and compatibility

- Every JSON document has `schema` (`retina-motion-review/1`, `retina-motion-compare/1`,
  `retina-motion-contract/1`), `report_version`, `retina`, `retina_motion`, and a `contract`
  object with `name` and `version`.
- The number after the slash is the major version. A consumer **refuses** a major version it does
  not know: a new major may change or remove a field.
- Within a version, fields are only added. A consumer **ignores fields it does not know**. A new
  field never changes the meaning of an existing one.
- `null` means measured and unknown; an absent field means this version does not have it.
- An enum value a consumer does not know is read as the most cautious one: `insufficient_evidence`
  for an outcome, `low` for a severity or confidence.
- `missing_capabilities` lists what this run could not provide and why (for example
  `evidence.images` without `--out`, `coverage` without a catalog). `contract` lists every
  capability with its `version`, what it `needs` and how it `degrades`. A consumer checks the
  capability it needs before it relies on a field.
- The index cache keeps its RM-05 validation: a stale or corrupt index, or one from another Retina
  version or algorithm, is rebuilt, never trusted. An index written by an older Retina is never a
  wrong answer, only a rebuild.

## Exit status

| Status | Meaning |
| --- | --- |
| 0 | success. For `compare`: `fixed` or `unchanged` in every compared pair |
| 1 | operational error: an input that passed validation could not be read or decoded, a source changed while it was read, an output could not be written, the index lock stayed held |
| 2 | bad arguments, including an existing `--out` |
| 3 | an input session is invalid (`which` names the side for `compare`); checked before any index is built. Media that `motion validate` finds truncated or undecodable is invalid (3); a decode failure after validation passed is operational (1) |
| 10 | a confirmed regression in at least one pair |
| 11 | insufficient evidence: a pair could not be settled, some pairs were incomparable while others were compared, or a warning withholds success (part of a recording was not examined); no confirmed regression |
| 12 | incomparable: no pair could be compared; no confirmed regression |

Precedence when outcomes are mixed: operational error (1, 2, 3), then regression (10), then
insufficient evidence (11), then incomparable (12), then fixed or unchanged (0). So a regression in
one pair is 10 whatever the others are, and a correction in one pair never hides an unsettled one.
The overall rule, exactly: `regression` if any pair is a `new_regression`; else `insufficient_evidence`
if any pair is insufficient, or some pairs are incomparable while others were compared; else
`insufficient_evidence` if a warning withholds success (below); else `incomparable` if no pair could be compared
(also a comparison with zero units, with the warning `no_units`); else `fixed` if any pair is fixed; else `unchanged`.
A regression that is independently supported (both recordings placed, covered, complete, no capture gap, the
region's own path agreeing) stays exit 10 even when the comparison is incomplete elsewhere; the warnings are
still listed. An incomplete comparison is never exit 0. `exit_status` in the report is the
status the process returns; `outcome_basis` counts the pairs and items behind it.

### Warnings

`warnings[]` has `code`, `effect` and `message`. `effect` is `none` (information, the exit status is
unchanged) or `withholds_success` (a would-be exit 0 becomes 11; a regression stays 10). A consumer treats
any effect it does not know as `withholds_success`. The text output prints every warning.

| Code | Effect | Meaning |
| --- | --- | --- |
| `no_units` | none | neither recording has a unit: nothing to compare (outcome `incomparable`) |
| `units_not_compared` | withholds_success | units beyond the 500 kept per recording were not examined |
| `units_not_listed` | none | `review` only: units beyond the 500 kept are not listed |
| `findings_not_listed` | none | `review` only: more findings than the 200 listed |
| `trace_truncated` | withholds_success | the index holds fewer trace rows than the trace has |
| `events_outside_windows` | withholds_success | events (region or whole-picture, every non-gap alert, the same ones a window would compare) lie outside every unit window of a recording; capture gaps keep their own rules; the report counts them per side (`events.before/after`, with a few examples). Run `motion review` on that recording |

Instance counts come from the whole trace, not from the units kept, so a group cut by the cap is never matched by
position: equal totals are compared instance by instance up to the cap and the rest is `units_not_compared`;
different totals are `repeat_count_differs`.

## What `compare` does

1. **Units.** Each recording's trace is split into units: markers (`marker:tap#1`), inputs and
   runs (`run:card.slide#2`). The key is `kind:name#occurrence`.
2. **Matching, never guessing.** Units match only when the instance counts are equal (otherwise every
   instance is `incomparable` with `repeat_count_differs`), runs only when the typed run ids are equal
   (`1` and `"1"` are different: `run_id_differs`), and targets equal. A unit only one side has is
   `insufficient_evidence` (`unit_missing_in_after` / `unit_missing_in_before`): a missing event is
   missing evidence, never a fix.
3. **Recording differences.** Media size, viewport, scale, capture mode and capture source that differ
   make every pair `incomparable` (`recording_differs`), listed in `differences` with `effect`
   `blocks_comparison`. Initial state and coverage differences are listed and do not block.
4. **Windows and real time.** A unit's window is placed on the unit's own media time:
   `-250 ms .. +500 ms` around an action (`--relative-ms` changes it), and `-0.1 s .. longest run + 0.25 s`
   for a run. Real presentation times are used, so a clock offset or variable frame spacing does
   not change the answer. A window the recording does not cover is `insufficient_evidence`.
5. **Items.** Alerts of the two windows are matched by class, region and time relative to the unit within two
   frames plus the placement uncertainty of both anchors. An unmatched item is `fixed` or `new_regression` only when
   all of this holds, on **both** recordings: the window is covered (`window_not_recorded`), the region events are
   complete (`alert_lists_incomplete`), the alignment is not poor (`alignment_poor`: a placement bound over 2 median
   frame intervals), no capture gap lies near (`capture_gap`, `capture_gap_overlaps`), the event is a candidate
   (`undetermined`); and, on the recording that does not show the event, the region is tracked, visible and
   observed to the window's end (`region_not_tracked`, `region_not_visible`, `observations_incomplete`); and the
   region's own path agrees (`not_corroborated`, `after_not_clean`, `before_not_clean`): a continuity excess of at
   least max(6 px, 15 % of the region size) for `position_jump`, hidden observations for `disappearance`,
   `transient_gap`, `content_change` and `reappearance`. Other classes and whole-picture events are
   `no_independent_check`. Any pair-level reason (`window_not_recorded`, `alert_lists_incomplete`, `alignment_poor`,
   `too_many_events`) also blocks `fixed` and `new_regression` for every item of that pair: such an item is
   `insufficient_evidence` with the same reason, whichever side shows it. A pair is `new_regression` if any item is,
   else `insufficient_evidence` if any is or a pair-level reason applies, else `fixed` if any is, else `unchanged`.
   A pair can be `fixed` while another item of it is `unchanged`: the defect that stays is an item, and a consumer
   that verifies a correction must look at every item (the reference consumer withholds on any `unchanged` item).
6. **Elapsed time.** `pairs[].elapsed` compares the unit's trace duration and its visible-motion span
   with a tolerance from the placement bounds and the frame interval. Status: `within_uncertainty`, `slower`, `faster`,
   `unknown`, or `inconsistent` (the trace duration and the visible motion disagree). A run with no end event has no
   measured duration: `trace.status` is `unknown` and only the declared duration is reported (`declared_*_s`,
   `end_event`). Visible motion is measured inside the unit's window: when the window starts or ends inside the motion
   (`visible_motion.clipped`), its status is `unknown`, not `slower`; a run's window is long enough to hold the motion,
   an action's window (default -250..+500 ms) often is not. Elapsed time is information; it never makes a regression
   or a fix alone.
7. **Trajectories.** `pairs[].trajectories[]` has, per region, `geometry` (displacement from the
   window start against time since the anchor, tolerance max(3 px, 7.5 % of size): `same`, `differs`,
   `unknown`, or `incomparable` when the region is not tracked in both recordings) and `continuity` (`continuous`, `discontinuous`, `unknown`) **as separate fields**,
   and `initial` (offset of the starting state, reported apart). A global activity peak alone never
   validates a local change; no result rests on it.
8. **Coverage.** `coverage.before` / `coverage.after` give `declared`, `seen`, `interrupted`,
   `never_triggered`, `undeclared`. Without a catalog, or without a complete trace, `coverage` is
   `unknown` with `unknown_because`; `never_triggered` is never invented.

## What `review` does

`findings[]` are ranked: severity (`high`, `medium`, `low`), motion before recording-level findings,
confidence, then time. Each has `id` (`F1`...), `rank`, `domain`, `animation`, `object`, `class`,
`region`, `unit`, `interval` (frames, `pts_s`, `relative_to_unit_s`), `expected`, `observed`,
`confidence` (`level`, `basis`, `caveats`), `uncertainty`, `alternatives` (what else could explain
it), `corroboration`, and `evidence`: `planned_frames` (the ordered frame strip with real positions
and timestamps) and, with `--out`, `images` (`file`, `pos`, `pts_s`, `size`, `bytes`) written under
`evidence/F#/`. `summary.note` is always "no finding is not a clean bill".

## Evidence and limits

With `--out`, evidence images come from the RM-05 query and obey its limits. Defaults: top 4
findings, 16 images, 2,000,000 bytes; ceilings 16 / 64 / 1 GiB. **One budget covers every image of a
run**: for `review`, all findings; for `compare`, every item and both recordings. The budget is handed out
in priority order (new regressions, then insufficient, then fixed; for `review`, rank order) and each
request receives its share of what is left, so the files on disk never exceed `--max-images` or
`--max-bytes`, whatever the number (0, 1, odd or large). `evidence.images`, `evidence.bytes` and
`evidence.budget` (what is left) are counted from the files written, and a test compares them with the disk.
Anything that did not get images is listed in `evidence.omitted` with its `why` (`the image budget is 0`,
`the aggregate image budget is used up`, `the aggregate byte budget is used up`, `beyond --top: no evidence
requested`, or the query's own reason), and `missing_context` lists what the written strips lack. Other
bounds: 500 units per recording, 64 items per pair (`too_many_events` beyond 256 anomalies in a window),
200 findings listed.

`--out` must not exist and must not lie inside an input directory; `review` writes `review.json` and
`evidence/`, `compare` writes `compare.json` and `evidence/<unit>-<n>/{before,after}/`. The path is
resolved through its nearest existing ancestor before anything is created, so missing parents, links and
aliases (`in/../in/x`, a link to the session) cannot hide it; a `..` below a missing directory, or a link that
cannot be resolved, is refused (exit 2). The index paths are resolved the same way: two recordings that resolve
to one index file (by path or by file identity), or an index path inside `--out`, are refused (exit 2). The
output is published whole or not at all. Inputs and any published evidence directory are not modified; the
only write beside an input is the RM-05 index (`.retina-motion-index`, with its lock). A second process that
wants the same index waits for the lock (up to 120 s) and then fails with exit 1.

## Reason codes and statuses

`contract --json` lists them all (`reasons`, `statuses`, `warnings`); a test fails when a code or status is
emitted that is not listed, listed that nothing emits, or listed but not documented here. An unknown code is read
as the cautious reading of the outcome it comes with.

Pair reasons (`pairs[].reasons`): `recording_differs`, `repeat_count_differs`, `run_id_differs`, `target_differs`
(incomparable); `unit_missing_in_after`, `unit_missing_in_before`, `unit_unplaced`, `units_not_compared`,
`trace_truncated` (insufficient evidence); `window_not_recorded`, `alert_lists_incomplete`, `alignment_poor`,
`too_many_events`, `window_limited` (they also block every fix or regression in the pair).

Item reasons (`items[].reasons`): `capture_gap_overlaps`, `capture_gap`, `undetermined`, `no_independent_check`,
`not_corroborated`, `after_not_clean`, `before_not_clean`, `observations_incomplete`, `region_not_tracked`,
`region_not_visible`, plus the pair reasons above when they block the item.

Statuses: `elapsed.status` is `within_uncertainty`, `slower`, `faster`, `unknown` or `inconsistent`;
`geometry.status` is `same`, `differs`, `unknown` or `incomparable`; the continuity comparison is `same`,
`differs` or `unknown`, and each recording's continuity is `continuous`, `discontinuous` or `unknown`;
`initial_state[].status` is `same`, `differs`, `missing_in_after` or `missing_in_before`; `differences[].effect`
is `blocks_comparison`, `limits_claims` or `info`; evidence status is `written`, `error`, `none` or
`not_requested`; coverage is `complete` or `unknown`; a warning's effect is `none` or `withholds_success`.

## Verifying a correction

`compare` answers what changed; whether a correction is verified is the consumer's decision, and the reference
consumer (`scripts/motion_consumer.py verify`) is strict: exit 0 only when the outcome is `fixed` and every item
is `fixed`, or the outcome is `unchanged` with no item on either side (both recordings clean), with no warning
that has an effect and no pair left `insufficient_evidence` or `incomparable`. A regression is 20. Everything else is
21 (withheld): a warning, insufficient evidence, an incomparable pair, a defect that persists (`unchanged` item), a
fix beside a remaining defect. The report's own `outcome` stays `fixed` for such a mixed pair: the remaining defect
is an `unchanged` item, listed.

**Trust assumption.** `uncertainty_s` of an anchor is trusted: the placement bound, the alignment check and the matching slop are derived from it. Anchors that are wrong by more than they declare are not detectable from the input and can give a false `fixed` or `new_regression`.

## Examples

Real output (synthetic set, `retina gen --scenario motion-rm06 --seed 1 --out set`):

```text
$ retina motion compare set/recordings/r10 set/recordings/r09        # a repeated action, one fixed
outcome: fixed (exit 0)
  marker:tap#1: unchanged
  marker:tap#2: fixed
    marker:tap#2.1 position_jump of card: fixed
  marker:tap#3: unchanged
  run:card.slide#2: fixed
    run:card.slide#2.1 position_jump of card: fixed
```

| Case | Command | Outcome | Exit |
| --- | --- | --- | --- |
| fixed | `compare r03 r01` | `fixed` | 0 |
| unchanged | `compare r03 r04` | `unchanged` | 0 |
| new regression | `compare r01 r03` | `regression` | 10 |
| incomparable | `compare r01 r05` (other viewport) | `incomparable` | 12 |
| negative control | `compare r03 r06` (defect in a capture gap) | `insufficient_evidence` | 11 |

Run them all and the consumer: `python3 scripts/motion_rm06_eval.py --retina BIN --work DIR` and
`python3 scripts/motion_consumer.py --retina BIN demo --work DIR` (see `bench/motion/rm06/README.md`).
