# RM-02 controls

These controls belong to [Retina Motion RM-02](../../../docs/retina-motion.md#rm-02--measure-timing-and-recording-quality). They are synthetic `motion/0.1` sessions, one for each timing cause and evidence case, and the expected answers of `retina motion cadence` and `retina motion overhead` for them. Everything is generated from code. No recording, trace or picture comes from a real application. The RM-01 baseline in [../rm01](../rm01/README.md) is unchanged.

```sh
retina gen --scenario motion-rm02 --seed 1 --out rm02
retina motion cadence rm02/app-stall --json
retina motion overhead --without rm02/overhead-without --with rm02/overhead-with --json
cargo test -p retina --test motion_cadence
```

The expected answers are written to `rm02/labels/labels.json`. No session references that file, and no command reads it. The `motion_cadence` test runs every case through the command line and compares the reports with the labels.

## Cases

Unless a case says otherwise, a live session has these properties:

- Its monotonic engine clock starts at 100 s. Its media starts at 0.
- The media is lossless VP9 WebM, 64x48, with 1 ms ticks. Decoded copies are therefore exact.
- Two anchors at the first and last frame have ±2 ms each.
- One `render_frame` row and one `capture_frame` row are written per 1/30 s frame.
- Intent is motion from the start.
- Frames 30 to 59 repeat frame 29 (a hold, frames `[30, 60)`).

| Case | What differs | Expected |
| --- | --- | --- |
| `hold-intended` | `intent_motion` is 0 over the hold. | `intentional_hold` |
| `app-stall` | No render rows during the hold. | `app_stall` |
| `recorder-dup` | No capture rows during the hold. | `recorder_gap` |
| `recorder-gap` | Frames 40–49 are missing from the media; capture rows stop. | One timing gap of 10 frames, `recorder_gap` |
| `pixels-only` | The video alone. | `unknown`, no alignment |
| `underspecified` | Telemetry without roles; no animation runs. | `unknown` |
| `ambiguous-telemetry` | Render and capture both continue while the picture repeats. | `unknown` |
| `fixed-stall` | `app-stall` on a fixed 1/30 s simulation step. | `unknown`: a fixed step cannot establish a realtime stall |
| `one-anchor` | One anchor. | `offset_only` (offset −100 s), `unknown` cause |
| `drift` | 10 s; media 0.5 % fast; five anchors ±1 ms. | Drift `detected` with 5000 ppm inside its bounds; loss of sync `detected` |
| `offset` | Media 0.25 s ahead; two anchors 2.7 s apart. | Offset −99.75 s; drift `not_detected`; no loss of sync |
| `anchors-outlier` | One of four anchors is 0.2 s off. | That anchor rejected by index; `app_stall`; loss of sync `detected` |
| `anchors-reset` | Media time falls between two anchors. | `contradictory` |
| `anchors-duplicate` | Two anchors at one engine time disagree. | `contradictory` |
| `anchors-close` | Two anchors 10 ms apart, ±5 ms. | Drift `poorly_constrained`; `unknown` cause |
| `anchors-before-gap` | Anchors only before a 10-frame recorder gap; a stall after it. | Both `unknown`: the alignment is not extrapolated across the gap |
| `coarse-ticks-drop` | MP4 at 30 ticks a second; one 2-tick interval among 1-tick ones. | RM-01 calls the spacing constant. Cadence finds one constant rate of 29.0–30.0 fps (not exactly 30) that explains it. No gap is counted, and one interval is ambiguous against the container's 1-tick sample duration. |
| `coarse-ticks-drop-telemetry` | The same media with render rows at exactly 30 Hz and a missing capture. | One gap of exactly one frame, `recorder_gap` |
| `coarse-ticks-24` | 24 fps rounded to 30 ticks a second (1, 1, 2, 1 … ticks). | A constant rate that admits 24 fps; no gap |
| `true-vfr` | Intended variable spacing in WebM; no container period. | No constant rate, no expected period, no gap counted |
| `mkv-default-duration`, `-rounded` | 30 fps WebM with DefaultDuration 33 333 333 ns, or 33 000 000 ns (rounded to the tick). | No gap |
| `long-hold` | A 5 s intended hold. | `intentional_hold`, one pause |
| `long-gap` | 3 s (90 frames) missing from the media. | One gap of 90 frames, `recorder_gap` |
| `gap-during-hold`, `-no-capture` | `recorder-gap` with intent hold over the gap; the twin has no capture rows. | `recorder_gap`: an intended hold explains repeated pictures, never missing timestamps |
| `render60-media30`, `-no-capture` | A 60 Hz application recorded at 30 fps, with and without capture rows. | No gap, no attribution, coverage at least 0.99; the render period is 1/2 of the media's |
| `render120-media30-no-capture`, `render144-media48-no-capture`, `render60-media24-no-capture` | Other render and recording rates (ratios 4, 3 and 2.5). | No gap, no attribution |
| `render60-media30-drop`, `-no-capture` | The 60/30 case with one media frame dropped (capture row missing, or no capture rows). | One gap of exactly one frame, `recorder_gap` |
| `vfr-anchored` | `true-vfr` with two anchors and intent rows only. | Coverage `partial`: missing time and covered fraction unknown, not zero |
| `stall-first-half`, `stall-second-half` | Render rows missing for only half of the hold. | `unknown`, never `app_stall` for the whole hold |
| `anchors-same-moment` | Three anchors at one engine time, ±1 ms and ±50 ms. | `offset_only`: −100 s inside ±1.5 ms, all three anchors listed |
| `vfr-default-duration` | Variable spacing (17 to 100 ms) in a WebM whose DefaultDuration says 60 fps, with two anchors and intent rows. | no expected period, 0 gaps, 5 intervals in `ambiguous_against_container`, missing time unknown, no events |
| `drop-default-duration` | A 30 fps WebM with DefaultDuration and frame 45 dropped, on its own. | no expected period, 0 gaps, 1 ambiguous interval, no events |
| `drop-default-duration-capture` | The same clip in a session whose capture rows stop at frame 45. | `capture_telemetry`: 1 gap of 1 frame at [44,45], `recorder_gap` |
| `overhead-*` | 240 render rows at 60 Hz with frame work of 4 ms (without recording) and 6 ms (with recording), deterministic jitter. One run has another build and one has five rows. | `measured` (+2.0 ms frame work), `mismatch`, `insufficient_evidence` |
| `overhead-target-30`, `overhead-no-target` | A recorded run aimed at 30 fps, and one that declares no `target_rate`. | `mismatch` against the 60 fps run; `insufficient_evidence` |

## A paired local experiment

`retina motion workload` is hidden and meant for this check. It runs a bounded synthetic render loop on the live monotonic clock. Each frame draws a moving scene into memory and logs a `render_frame` row whose value is the drawing time. With `--record`, each frame is also encoded with Retina's own H.264 encoder and logged as a `capture_frame` row. Nothing is shown on screen and nothing outside the process is captured. Alternate runs without and with recording, and compare them:

```sh
for i in 1 2 3 4 5; do
  retina motion workload --out runs/without-$i --seconds 3 --fps 60 --size 1280x720
  retina motion workload --out runs/with-$i --seconds 3 --fps 60 --size 1280x720 --record
done
retina motion overhead --json \
  --without runs/without-1 --without runs/without-2 --without runs/without-3 --without runs/without-4 --without runs/without-5 \
  --with runs/with-1 --with runs/with-2 --with runs/with-3 --with runs/with-4 --with runs/with-5
retina motion cadence runs/with-1 --json
```

Each run declares its target rate (`target_rate`), and runs aimed at different rates are a `mismatch`. In the recorded runs the encoder runs on the render loop's own thread. The difference in frame interval therefore measures the cost of recording on the same machine and in the same run order. Results depend on the machine and its load. They are not published here.

The workload's `--out` must be a new or empty directory. The directory is opened once, and every file is written under a hidden name created exclusively in it, then linked under its final name, `session.json` last. A link never replaces anything: if another writer created `clip.mp4`, `events.jsonl` or `session.json` during the run (a file, a directory or a symbolic link), the run exits 1 and names it. It leaves that entry as it is, and removes the files it had already published, but only while they are still its own (same device and inode). It also removes the directories it created, if they are empty. A link at one of those names is never followed. If the directory is moved during the run, the session goes into it, wherever it now is. For tests, `RETINA_WORKLOAD_GATE=PREFIX` holds the run before it publishes NAME, until `PREFIX.NAME` (when it exists, normally a FIFO) has been read to its end.

## Limitations

- Workload publication: removing an already published file after a conflict checks its identity and then removes it in a second call. A writer that replaces that exact name between the two calls can still lose its file. A signal that kills the run leaves its hidden staged files (`.NAME.retina-PID-N`) in `--out` and the clip's spool in the temporary directory. The files are linked, so a file system without hard links fails the run (exit 1) and publishes nothing. The directory is not synced after publication. On systems other than Unix the names are linked by path, and published files are not removed after a conflict.
- The sessions are small synthetic scenes. They check the timing model, the alignment and the attribution rules, not a detector on real footage.
- Telemetry roles are a development-preview addition to `motion/0.1`. Real applications must write render, capture and intent rows for a cause to be attributed.
- Attribution needs at least two consistent anchors. One anchor only gives an offset, and the error away from it is unbounded.
- Gaps are counted against an expected period from a declared step, capture telemetry, a whole multiple of the render period that the media's median interval confirms, or a container period that the timestamps' own constant rate confirms, on a grid of that period. Without one, missing time inside the media is reported as unknown. A container period alone (Matroska DefaultDuration, MP4 sample durations) gives only `ambiguous_against_container` counts: real drops in a file without telemetry are then not counted as missing frames. Recorders whose frames do not sit on a grid produce off-grid intervals, which are counted by rounding.
- `motion overhead` compares the medians of matched runs in order. It does not model scheduling noise, and its range is only the spread over the pairs given.
- Image sequences are timed by their file numbers. Their pictures are not compared in this version.
