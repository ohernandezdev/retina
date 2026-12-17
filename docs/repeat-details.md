# Repeat details (`--repeat-details`)

**Development preview. No release includes it; the object and its keys may change.**

`qa`, `analyze` (reading every frame) and `inspect --stats-only` have always reported repeated frames with a heuristic: a frame whose motion score dips far below the motion around it. That answers "did the picture stop while things were moving?", not "is this frame a copy?". `--repeat-details` adds a `repeat_details` object that keeps four answers apart:

| Key | What it establishes | Basis |
| --- | --- | --- |
| `exact_adjacent` | A frame's decoded samples equal those of the frame before it, byte for byte. | The decoder's visible samples ([below](#exact-comparison)) |
| `exact_recurrences` | A picture returns after at least one different picture, inside a search window. | The same samples, verified byte for byte |
| `near_identical` | The frame is proven different from the one before it, but its motion score is at most 0.10. | Native inequality plus the shared motion score |
| `inferred_stutter` | The stutter heuristic flags the frame (as `repeat_frames`, `stutters` do). | Motion scores only |

A frame can be in `inferred_stutter` and in any of the others, or in none of them. The heuristic does not say a frame is a copy, and a copy is not necessarily a stutter (a still title is a copy of the frame before it on every frame). Neither exact copies nor near-identical changes raise a warning: verdicts, warnings, exit status and every other key stay as they are.

## Examples

The synthetic controls are generated from code, written losslessly, with their expected answers in a separate file that no command reads:

```sh
retina gen --scenario repeats-m05 --seed 1 --out m05
retina qa m05/mixed.webm --json --brief --no-audio --repeat-details --repeat-search-window 48
retina analyze m05/mixed.webm --scan full --profile general --out m05/an --json --repeat-details --repeat-search-window 48
retina inspect m05/mixed.webm --frames 20..40 --stats-only --json --repeat-details --repeat-search-window 48
retina qa m05/mixed.webm --no-audio --repeat-details --repeat-events m05/events.ndjson
```

`m05/labels/labels.json` holds the expected answers. For `mixed.webm` (49 frames, 96x64, 30 fps):

```json
{
  "repeat_details": {
    "version": 1, "scope": "full", "frame_range": [0, 49],
    "adjacent_coverage": {"eligible_pairs": 48, "compared_pairs": 48, "exact_pairs": 2, "unequal_pairs": 46, "unknown_pairs": 0},
    "exact_adjacent": {"runs_total": 1, "frames_total": 2, "runs": [{"frame_range": [15, 17], "previous_frame": 14}]},
    "exact_recurrences": {"lookback_frames": 48, "events_total": 1, "events": [{"frame": 35, "matches_frame": 4}]},
    "near_identical": {"runs_total": 2, "frames_total": 2, "runs": [{"frame_range": [25, 26]}, {"frame_range": [30, 31]}]},
    "inferred_stutter": {"runs_total": 3, "frames_total": 4, "runs": [{"frame_range": [15, 17]}, {"frame_range": [25, 26]}, {"frame_range": [30, 31]}]}
  }
}
```

(Abridged: times, thresholds and the other keys are left out.) Frame 21 changes every chroma sample by 8: it is unequal with a motion score of 2.67, so it is neither near-identical nor a stutter. `inspect`'s own `repeats` list (luma only, a shorter median window) still flags it, as it always did.

The text output (without `--json`) adds lines such as:

```text
  repeat details (full frames 0..49): 48 pairs, 48 compared, 0 unknown
    exact adjacent copies: 2 frames in 1 runs [15,17)
    exact recurrences (lookback 48 frames): 1: 35 returns 4
    near-identical changes: 2 frames in 2 runs [25,26) [30,31)
    possible stutter (heuristic): 4 frames in 3 runs [15,17) [25,26) [30,31)
```

## The object

| Key | Meaning |
| --- | --- |
| `version` | 1. |
| `scope` | `full` (every frame of the file) or `window` (an inspect window). |
| `frame_range` | `[first, end)` of the frames whose pair with the frame before them is reported. |
| `context_frames` | `[0, end)` of the frames read. `inspect` reads from frame 0 to 12 frames past its window: the heuristic's threshold can carry over from any earlier frame, and its median window reaches 12 frames ahead. |
| `exact_basis`, `exact_representation` | `native_visible_samples`, and the first frame's layout: size, bit depth, alpha, range, matrix and `status` (`native`, or `derived: <reason>`). |
| `motion_basis`, `motion_size` | The motion score: the larger of the luma mean absolute difference and the weighted luma and chroma mean, on 8-bit limited-range 4:2:0 at the analysis size (480 rows at most). The score `qa` and `analyze` use. |
| `near_identical_max_score` | 0.1, in 8-bit levels, inclusive. |
| `stutter` | The heuristic's constants: 25 scores in the window, a median strictly above 0.5, a score strictly below a tenth of it. |
| `adjacent_coverage` | `eligible_pairs` in the range; `compared_pairs` settled as equal or unequal; `exact_pairs`, `unequal_pairs`, `unknown_pairs` and `unknown_by_reason`. A measured zero and missing evidence are told apart here. |
| `exact_adjacent`, `near_identical`, `inferred_stutter`, `unknown_pairs` | `runs_total`, `frames_total`, `runs_omitted` and the first 20 `runs` in order: `frame_range` (later frame ids), `previous_frame` (`first - 1`), `start_s`, `end_s`. `near_identical` runs add `max_score`; unknown runs add `reason`; a run cut by the window has `clipped: true`. |
| `exact_recurrences` | `status: not_requested`, or `lookback_frames`, `events_total`, `events_omitted`, `unknown_candidates` (fingerprint matches whose bytes were not kept), `restarts` (one per stretch of missing frames, and one per other unknown pair) and the first 20 `events`: `frame`, `matches_frame` (the first frame of the earliest matching picture in the window), `t_s`, `matches_t_s`. No match inside the window is not a result about the whole video. |
| `legacy_outputs` | Which older keys are heuristic. |

Frame ids are display indices from 0, the numbering of `inspect --frame` and `--frames`. Times are seconds from the first frame on the stored presentation timestamps: two frames 0.4 ms apart keep their own ids. Totals are uncapped. `--repeat-events FILE` writes one JSON line per event when it ends (runs as above with a `kind`; recurrences with `frame` and `matches_frame`), with every event, not only the first 20.

## Exact comparison

The compared samples are the picture as the decoder outputs it: the visible area after the coded crop, before any scaling, range change, bit depth reduction, rotation or mirroring. Luma, both chroma planes and the alpha plane (VP8 and VP9 alpha in WebM) are compared, with the width, height, bit depth, range and matrix of the stream. Row padding, packet bytes and timestamps are not compared. 10-bit samples are compared as 10-bit samples.

When those samples are not the stream's own, equality cannot be proven. The pair is then unknown, and the reason is counted. An unequal pair is still unequal, because the same conversion of equal samples gives equal results. The reasons are:

- `chroma_converted_to_420`: 4:2:2, 4:4:4 or monochrome streams, which the decoders hand over as 4:2:0;
- `bit_depth_reduced`;
- `hardware_decoder` (`--repeat-details` decodes on the CPU, so this should not occur);
- `alpha_not_decoded`;
- `layout_mismatch`: the size changes between the two frames;
- `missing_frame`: a frame did not decode.

Nothing is bridged: a missing frame makes its pairs unknown, restarts the stutter heuristic after it and restarts the recurrence search.

Decoded equality is what it says. A lossy encoder can turn two different source frames into equal decoded frames, or two equal ones into different decoded frames. The source frames and the author's intent are not observable here.

## The event file

`--repeat-events FILE` is checked before anything is read or written. A file the command reads (the video; for `motion cadence` also the manifest, the trace and an image sequence's files) or writes (for `analyze`, anything inside `--out` and the `--extract-wav` file), standard output and a directory are refused by any name, including hard and symbolic links (exit status 2). The events are written beside the destination and replace it only when the command has finished: a completed check publishes them whatever its verdict, and a failure anywhere, including after the scan, leaves the old file as it was (exit status 1). A pipe or a device is written only at the end, and never replaced by a regular file.

## Recurrences

`--repeat-search-window N` keeps one entry per picture of the last N frames: a 64-bit fingerprint and, under a 256 MiB budget, the picture's samples. A returning picture is reported only when its samples equal a kept picture's samples byte for byte. A fingerprint match whose samples were not kept is counted in `unknown_candidates`. The picture just before (adjacent, and known to differ) is never a candidate.

## Cost

Without the option nothing changes. With it, each frame's visible samples are copied on the decoder's threads and compared with the previous frame's samples, which costs O(P) time and memory for P sample bytes per frame. Decoded frames waiting for the reader, with their samples, are held to 64 MiB; each decoder job in flight also holds the pictures it has decoded (up to the GOP it reorders), so the increase grows with the number of decoding threads and the picture size: about 300 MB more on a 4K clip with 16 threads, and much less with `RETINA_THREADS=4`. The heuristic keeps 25 scores. Each listing keeps 20 rows. The recurrence search adds a fingerprint per frame and at most 256 MiB of kept pictures. `inspect --repeat-details` decodes twice: its own statistics read the window, and the repeat details read again from frame 0 to 12 frames past the window, so a window late in a long video costs a decode of everything before it (a 10-frame window near the end of a 30 s 720p clip takes about as long as a whole-clip `qa --repeat-details`). The decode runs on the CPU, even where `qa` would otherwise use a GPU decoder.
