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
| 1 | operational error: an input could not be read or decoded, a source changed while it was read, an output could not be written, the index lock stayed held |
| 2 | bad arguments, including an existing `--out` |
| 3 | an input session is invalid (`which` names the side for `compare`); checked before any index is built |
| 10 | a confirmed regression in at least one pair |
| 11 | insufficient evidence: a pair could not be settled, or some pairs were incomparable while others were compared; no confirmed regression |
| 12 | incomparable: no pair could be compared; no confirmed regression |

Precedence when outcomes are mixed: operational error (1, 2, 3), then regression (10), then
insufficient evidence (11), then incomparable (12), then fixed or unchanged (0). So a regression in
one pair is 10 whatever the others are, and a correction in one pair never hides an unsettled one.
The overall rule, exactly: `regression` if any pair is a `new_regression`; else `insufficient_evidence`
if any pair is insufficient, or some pairs are incomparable while others were compared; else
`incomparable` if no pair could be compared (also a comparison with zero units, with the warning
`no_units`); else `fixed` if any pair is fixed; else `unchanged`. `exit_status` in the report is the
status the process returns; `outcome_basis` counts the pairs and items behind it.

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
5. **Items.** Alerts of the two windows are matched by class, region and time relative to the unit
   (slop 2 frames). An item is `fixed` or `new_regression` only when all of this holds: the alert
   has candidate status, no capture gap lies near it, the region's track covers the window and the
   region is visible, the alignment is not poor (uncertainty at most 2 median frame intervals), and
   the region's own path corroborates it (a continuity excess of at least max(6 px, 15 % of the region
   size) for `position_jump`; hidden observations for `disappearance`, `transient_gap`,
   `content_change`, `reappearance`). Any other class is `insufficient_evidence`. Otherwise the item is
   `insufficient_evidence`, with the reason (`capture_gap`, `poor_alignment`, `no_corroboration`,
   `window_not_covered`, `region_not_tracked`, `too_many_events`, ...). A pair is
   `new_regression` if any item is, else `insufficient_evidence` if any is, else `fixed` if any is,
   else `unchanged`.
6. **Elapsed time.** `pairs[].elapsed` compares the unit's trace duration and its visible-motion span
   with a tolerance from the placement bounds and the frame interval. Status: `within_uncertainty`,
   `slower`, `faster`, `unknown`. It is information; it never makes a regression or a fix alone.
7. **Trajectories.** `pairs[].trajectories[]` has, per region, `geometry` (displacement from the
   window start against time since the anchor, tolerance max(3 px, 7.5 % of size): `same`, `differs`,
   `unknown`) and `continuity` (`continuous`, `discontinuous`, `unknown`) **as separate fields**,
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
findings, 16 images, 2,000,000 bytes; ceilings 16 / 64 / 1 GiB. Omissions are listed in
`evidence.omitted` and `missing_context`, never silent. Other bounds: 500 units per recording,
64 items per pair (`too_many_events` beyond 256 anomalies in a window), 200 findings listed.

`--out` must not exist and must not lie inside an input directory; `review` writes `review.json` and
`evidence/`, `compare` writes `compare.json` and `evidence/<unit>-<n>/{before,after}/`. The
output is published whole or not at all. Inputs and any published evidence directory are not
modified; the only write beside an input is the RM-05 index (`.retina-motion-index`, with its lock).
A second process that wants the same index waits for the lock (up to 120 s) and then fails with exit 1.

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
