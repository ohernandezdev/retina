# Motion sessions (`motion/0.1`)

**Development preview of [RM-01](retina-motion.md#rm-01--define-a-session-and-a-baseline). No release includes it; the format and the report may change.**

A motion session describes one captured interaction: the recording, the clock it was made with, and an optional trace of what the engine did. `retina motion validate` reads a session and reports what it establishes and what stays unknown. It changes no file, downloads nothing, runs nothing and does not call FFmpeg.

The reader keeps three things apart:

1. **Media timing.** The presentation timestamps the container stores, in its own time base: the track's timescale for MP4 and MOV, and the file's TimestampScale for Matroska and WebM. Variable spacing and a nonzero first timestamp stay as they are.
2. **Declarations.** What the manifest says about the clock, coordinates, regions, telemetry and capture.
3. **The trace.** What the engine recorded, row by row.

It aligns nothing and detects nothing. Placing engine time on the media timeline is [RM-02](retina-motion.md#rm-02--measure-timing-and-recording-quality). Motion measurement and defect detection come later.

## Files

```text
capture/
  session.json     the manifest (required for a session)
  events.jsonl     the trace (optional)
  clip.mp4         the media (optional; or frames/000000.png ...)
```

A video on its own is also valid input. Its clock, events and cause stay unknown.

```sh
retina motion validate capture/session.json --json
retina motion validate capture/ --json
retina motion validate recording.mp4 --json
retina motion validate capture/ --media capture/recording.mp4 --json
retina motion validate capture/ --timeline --json
```

### Pairing a video without editing the session

If a manifest has no `media` field, `--media PATH` pairs a video with it for one run. The report records `media.origin: "cli"`. The manifest, the trace and the video stay unchanged. `--media` is refused (exit status 2) when the manifest already names media or the input is a video.

## The manifest

```json
{
  "schema": "motion/0.1",
  "mode": "fixed_offscreen",
  "media": "clip.mp4",
  "events": "events.jsonl",
  "clock": {"kind": "simulation", "description": "engine delta time, one frame per step"},
  "step_num": 1,
  "step_den": 30,
  "frames": 30,
  "viewport": {"width": 64, "height": 48},
  "logical_viewport": {"width": 32, "height": 24},
  "coordinates": {"origin": "top_left", "units": "logical_px", "pivot": "top_left", "angle": "degrees_cw", "y": "down"},
  "sample_phase": "after_animation_before_render",
  "sample": "one row per object per frame, after the animation step",
  "animations": ["card.open", "card.close", "toast.show"],
  "inactive_policy": "omitted",
  "seed": 1,
  "regions": [{"id": "card", "bbox_px": [8, 16, 48, 32], "target": "card"}],
  "telemetry": [{"channel": "frame_cpu_ms", "unit": "ms", "source": "engine"}],
  "capture": {"source": "offscreen_render", "scope": "target_only", "permission": "not_required"}
}
```

| Field | Meaning |
| --- | --- |
| `schema` | Required. `motion/0.1`. |
| `mode` | Required. `fixed_offscreen` checks authored motion rendered at a fixed step. `realtime_device` records live playback with a live clock. `imported` describes a recording or export whose timing does not come from an engine step. |
| `clock` | `simulation`, `monotonic`, `wall` or `unknown`, or `{"kind": ..., "description": ...}`. Free text alone is a description. Under `fixed_offscreen`, that implies `simulation`, and the report says the kind came from the mode (`kind_source: "mode"`). Otherwise the kind is unknown. `fixed_offscreen` with a live clock is an error, and so is a live mode with `simulation`. |
| `step_num`, `step_den` | Required by `fixed_offscreen`. Seconds per engine frame = `step_num / step_den`. Engine frame `f` (zero based) is at `f × step` seconds of engine time. A live mode with a step is an error: record elapsed `t` instead. |
| `frames` | The number of engine frames rendered. The trace is complete only when this is declared, every frame from 0 to `frames - 1` has rows, no frame is marked as a gap and no row was rejected (see [Coverage and inference](#coverage-and-inference)). |
| `media` | A relative path inside the session directory. It can name an MP4, MOV, WebM or MKV video, or an image sequence such as `frames/%06d.png`. A sequence keeps its own file numbers. A missing number is a dropped output and stays a gap. The sequence takes its times from the fixed step, if one is given. |
| `events` | A relative path to the trace. |
| `viewport`, `logical_viewport` | The rendered size in pixels and the size of the coordinate space used by the trace. |
| `coordinates` | Either a description or `{origin, units, pivot, angle, y, space, description}`. Use `top_left`, `bottom_left` or `center` for `origin`. Use `px`, `logical_px` or `normalized` for `units`. Use `degrees_cw`, `degrees_ccw`, `radians_cw` or `radians_ccw` for `angle`. Use `down` or `up` for `y`. |
| `sample_phase`, `sample` | When in the frame the engine sampled its objects, as a keyword and as a description. |
| `animations` | The catalog of animations the build can play. Without it, coverage is unknown. |
| `inactive_policy` | Describes what a frame without an object's sample means. `omitted`: inactive objects are left out. `sampled`: every object is sampled every frame, so silence is a missing sample. Either is applied only when the trace is complete and the session valid; otherwise silence is unknown. `unknown` is the default. A description in `sample` is not a declaration. |
| `anchors` | `[{engine_s, engine_f?, media_pts_s, uncertainty_s, reference, description?}]` are moments matched between the engine and the media, each with an error bound. An anchor without `uncertainty_s` is an error. One anchor can only inform an offset. Drift needs more. |
| `regions` | `[{id, bbox_px \| bbox, target?, frames?, description?}]` lists named areas. `bbox_px` uses media pixels. `bbox` uses the manifest's coordinates. Each box is `[x, y, width, height]`. `frames` is `[first, end)` in engine frames. |
| `telemetry` | `[{channel, unit, source, role?, description?}]` declares channels. Use `engine`, `os`, `browser`, `recorder` or `device` for `source`. A trace row on an undeclared channel is an error. `role` (read by [`motion cadence`](#timing-and-recording-quality-motion-cadence)) is `render_frame` (one row per frame the application rendered or presented), `capture_frame` (one row per frame the recorder captured) or `intent_motion` (value 1: motion intended from this row on; 0: a hold). |
| `capture` | `{source, scope, permission, instrumentation, target?, recorder?}`. Anything left out is `unknown`. A session with media and `permission: "denied"` is an error. |
| `target_rate` | `{num, den}`: the frame rate the application aimed at, `num/den` frames per second (positive integers). Read by [`motion overhead`](#timing-and-recording-quality-motion-cadence), which compares only runs aimed at the same rate. |
| `mapping`, `seed`, `description` | Echoed in `declared`. `mapping` is not applied: engine frames are never mapped to video positions in this version. |
| `build`, `notes` | Free-form metadata: `build` is a string or an object, `notes` a string, an array or an object. Echoed in `declared` without any evaluation label inside them. |

Unknown fields are warnings, for compatibility with later versions: at the top level and inside `clock`, `coordinates`, `regions[]`, `anchors[]`, `telemetry[]` and `capture`. Anything inside `build`, `notes` and unknown fields is not interpreted.

Evaluation labels are errors at any depth of the manifest and of every trace row, including inside `build`, `notes`, arrays and unknown fields. The label keys are `label`, `labels`, `expected`, `expectation`, `expectations`, `expected_defects`, `ground_truth`, `fault`, `faults`, `injected`, `injected_faults` and `defect`. Each error names the key's path (such as `build.meta[1].expected`) but never its value. The manifest is read with every label key and its contents removed, so no label value reaches the report, valid or not. A trace row with a label is rejected whole. Keep labels in their own file. The validator does not read files that the session does not reference.

### File references

`media` and `events` must be relative paths inside the session directory. The following are refused:

- absolute paths and `~`;
- `..`;
- anything with a colon, such as URLs, `file:` and drive letters;
- backslashes and control characters;
- paths longer than 1024 bytes;
- symbolic links whose real path leaves the session directory;
- directories, FIFOs and devices.

Nothing is downloaded or executed. A hard link to a file outside the session directory cannot be told from a file inside it and is read.

### Limits

Memory, time and the report grow at most linearly with the input, within these limits:

- The manifest may be at most 1 MiB. The trace may be at most 512 MiB, with 1 MiB per line and 20 million rows.
- A name in the trace (an animation id, a run or pointer id, an object, a target, an easing, a gap reason, a marker name) may be at most 256 bytes; a longer one rejects its row (`name_too_long`). Distinct names may total 16 MiB.
- At most 100,000 each of animation runs, inputs, objects and marked gaps are kept; the next one rejects its row (`trace_too_large`). At most 100,000 unmarked gaps and markers are kept; later ones are counted (`unmarked_gap_count` becomes `null`, markers stay in `by_ev`).
- The report lists the first 10,000 runs, inputs and objects (by name), the first 1,000 gaps of each kind and up to 200 errors and warnings, with counts of them all. Unknown `ev` names are counted under at most 64 names. Input text quoted in a message is cut at 64 bytes.

## The trace (`events.jsonl`)

The trace has one JSON object per line, in engine order. Frame ids `f` and times `t` never go back. A frame may have several rows, and rows keep their file order within a frame. `f` is the engine's frame id and is never a video position. `fixed_offscreen` rows need `f`. Live rows need `f` or `t` in engine seconds.

```jsonl
{"f":2,"t":0.066666667,"ev":"down","x":16,"y":20,"target":"button.open"}
{"f":3,"t":0.1,"ev":"tap","x":16,"y":20}
{"f":3,"t":0.1,"ev":"consume","target":"card"}
{"f":4,"t":0.133333333,"ev":"anim_start","id":"card.open","run":1,"target":"card","dur":0.3,"ease":"linear"}
{"f":4,"t":0.133333333,"ev":"obj","obj":"card","x":4,"y":24,"sx":1,"sy":1,"rot":0,"a":1,"vis":true,"bbox_px":[8,48,48,30]}
{"f":10,"t":0.333333333,"ev":"telemetry","channel":"frame_cpu_ms","value":null}
{"f":10,"t":0.333333333,"ev":"anim_end","id":"card.open","run":1,"interrupted":true}
{"f":10,"t":0.333333333,"ev":"anim_start","id":"card.close","run":2,"dur":0.2}
{"ev":"gap","f":11,"frames":2,"reason":"trace writer paused"}
```

| `ev` | Fields |
| --- | --- |
| `obj`, `sample`, or absent with `obj` | An object sample. `obj` is the object's stable id. `x`, `y` are local coordinates, `sx`, `sy` scale factors, `rot` the angle and `a` alpha in [0, 1]. `vis` is a boolean visibility flag. `bbox_px` is the box in media pixels. A field left out or `null` is unknown, never zero. A visibility flag alone cannot establish what is visible after compositing. |
| `down`, `up`, `tap`, `cancel` | `down` is a press. `up`, `tap` and `cancel` release it on the same `pointer` (an integer or string, default 0). A `tap` written alone is a release whose press time is unknown. Optional fields are `x`, `y` or `bbox_px`, and a stable `target`. |
| `consume` | The application consumed the last input on that pointer. `target` is the consumer. Consumption is reported on its own frame, separate from press and release. |
| `anim_start`, `anim_end` | `id` is the animation's name. `run` is an integer or string, one per instance; `1` and `"1"` are different runs. Use a distinct run for repeated or overlapping instances. `dur` is the declared duration in seconds. Optional fields are `ease` and a stable `target` (or `obj`). `interrupted` is read on `anim_end` and ignored, with a warning, on `anim_start`. |
| `gap` | `f` and `frames` mark engine frames the trace did not record. A gap must be written before those frames. |
| `telemetry` | `channel` must be declared in the manifest. `value` is a number, or `null` when the measurement is missing. |
| `marker` | `name` labels a synchronisation point. |

Each run has one status:

| Status | Meaning |
| --- | --- |
| `completed` | The run ended with `interrupted: false`. |
| `interrupted` | The run ended with `interrupted: true`, an intentional interruption. |
| `ended` | The end row did not say whether the run was interrupted. |
| `incomplete` | The trace has no end for the run, so its outcome is unknown. |
| `start_unseen` | The trace has an end without its start. |

An interruption can end one run and start the next in the same frame. The end row may come first.

Animation coverage:

- `declared`: the catalog;
- `observed`: animations with a start or end row;
- `not_observed`: declared but not observed;
- `never_triggered`: listed only when the catalog is present, the trace is complete and the session is valid; otherwise it is `null`, with `coverage: "unknown"` and the reason;
- `undeclared`: observed but not in the catalog.

Each run reports `overlapped`: `count`, the exact number of other runs of the same animation that were open when it started; `sample`, the run ids of at most four of them, the earliest started; and `truncated`, whether `count` is larger than the sample.

### Coverage and inference

A row the reader cannot use is rejected whole and counted once in `trace.bad_rows`, however many errors it raised: bad JSON, a bad stamp or order, a label, or an invalid field of a sample, an input, a run, a gap, a telemetry value or a marker. The trace is complete only when it was read to its end with no error, no rejected row, no marked or unmarked gap, every declared frame present and every row carrying `f`.

`never_triggered`, `coverage: "complete"`, `claims.event_coverage: "complete trace"` and object silence meaning `inactive` or `missing_sample` are inferred only from a complete trace of a valid session. When the session has any error, even outside the trace, they are withheld: coverage and silence are `unknown`, with the reason in `coverage_unknown_because` and `silence_unknown_because`. The text output says the same.

## The report

`--json` prints one object. Its main parts are:

| Key | What it holds |
| --- | --- |
| `valid` | Whether the session passed validation. Errors make it false. Warnings do not. |
| `mode`, `clock`, `declared` | The manifest as understood. `declared` echoes the manifest with defaults made explicit. |
| `media` | `kind`, `container`, `codec`, `width`, `height`, `time_base`, `timestamp_scale_ns` (Matroska and WebM), `first_pts`, `first_pts_s`, `first_cts`, `last_pts`, `last_pts_s`, `end_s`, `edit_list` and `intervals`. See [Media timestamps](#media-timestamps). `origin` is `manifest`, `cli` or `input`. `--timeline` adds `pos`, `sample`, `pts`, `pts_s`, `cts`, `dur` and `key` for every presented frame. |
| `trace` | Rows used, rows per `ev`, `bad_rows`, `errors`, engine frames (`first`, `last`, `with_rows`, `max_rows_per_frame`, `declared`), marked and unmarked gaps, `complete` and `incomplete_because`. The report lists the first 1000 gaps of each kind. `unmarked_gap_count` is `null` when more than 100000 were found. |
| `animations` | Catalog, coverage, status counts, `runs_total`, `runs_listed` and the listed runs with their start and end (`f`, `t`, `line`) and `overlapped`. |
| `inputs`, `inputs_count` | One entry per listed gesture: `pointer`, `press`, `release`, `release_kind`, `consumed`, `consumer`, `target`, `position` and `status`; `inputs_count` has `total` and `listed`. |
| `objects` | `tracks_total`, `tracks_listed` and one entry per listed object: samples, frames with samples, silent frames and what they mean (`inactive`, `missing_sample` or `unknown`), plus fields that were missing. |
| `telemetry` | One entry per declared channel: values and missing measurements. |
| `alignment` | `not_performed`, with what the anchors would allow. |
| `checks` | Declared engine frames compared with media frames, and the viewport compared with the media size. These compare counts only. |
| `claims` | What this capture cannot establish. A fixed step cannot show interactive performance. Causality is not established. Event coverage is reported when it can be known. |
| `errors`, `warnings` | Up to 200 each, as `{code, message, file?, line?, field?}`. `issue_counts` counts every issue. |

The text output, without `--json`, is a short summary of the same: the first 20 runs, coverage with its reason, object silence, errors and warnings.

### Media timestamps

Every tick count of `media` is in `time_base`, `num/den` seconds per tick in lowest terms:

- MP4 and MOV: 1 over the track's timescale. `pts` has the edit list applied and `cts` is the stored composition time before it. For presented frames, `pts` is the packet time that ffprobe and `retina probe` print. Samples an edit list hides are not listed; `retina probe` lists their packets, with negative times.
- Matroska and WebM: the file's TimestampScale over 10^9 (1/1000 for the usual 1 ms ticks; 333333/1000000000 for a scale of 333,333 ns). `pts` and `cts` are the block timestamps as stored. Durations are BlockDuration or DefaultDuration, else the time to the next frame, rounded to the tick. ffprobe prints the same `pts`. `retina probe` prints Matroska in 1/1000 whatever the scale, so it matches only at the usual 1 ms scale. Retina's other commands read Matroska in 1/90000 ticks; this report does not.

`intervals` holds the spacing between consecutive presented frames: `min_ticks`, `max_ticks`, `min_s`, `max_s`, the number of distinct spacings and the most common ones. `constant` is true when the spacings differ by at most one tick (`tolerance_ticks`): a clock that cannot hold the frame period (30 fps at 1 ms ticks is 33 and 34 ms) rounds every time to its tick. A genuine variation of one tick or less cannot be told from that rounding and is reported as constant.

`pos` is a frame's index in presentation order, the numbering of `retina inspect --frame`. It is not an engine frame id.

### Exit status

| Status | Meaning |
| --- | --- |
| 0 | The session is valid. Warnings are allowed. |
| 3 | The session is invalid. See `errors`. |
| 1 | The input could not be read, for example because the path does not exist. |
| 2 | The arguments are wrong, including `--media` with a manifest that already names media. With `--json`, stdout holds `{"error": ..., "usage": true}`. |

### Error codes

| Area | Codes |
| --- | --- |
| Manifest | `manifest_malformed`, `manifest_not_object`, `manifest_too_large`, `schema_missing`, `schema_unsupported`, `mode_missing`, `mode_invalid`, `clock_invalid`, `clock_mode_conflict`, `step_missing`, `step_invalid`, `step_with_live_clock`, `frames_invalid`, `viewport_invalid`, `coordinates_invalid`, `field_invalid`, `catalog_invalid`, `catalog_duplicate`, `inactive_policy_invalid`, `anchor_invalid`, `anchor_uncertainty_missing`, `region_invalid`, `region_duplicate`, `telemetry_invalid`, `capture_invalid`, `capture_permission_denied`, `label_in_runtime_input` |
| References | `path_invalid`, `path_empty`, `path_too_long`, `path_control_character`, `path_scheme`, `path_backslash`, `path_absolute`, `path_parent`, `path_pattern`, `path_missing`, `path_unreadable`, `path_escapes`, `path_not_file`, `path_not_directory` |
| Media | `media_unreadable`, `media_empty` |
| Trace | `trace_unreadable`, `trace_too_large`, `line_too_long`, `line_not_utf8`, `row_malformed`, `row_not_object`, `frame_invalid`, `time_invalid`, `event_invalid`, `stamp_missing`, `order_invalid`, `sample_invalid`, `input_invalid`, `anim_invalid`, `field_invalid`, `name_too_long`, `run_duplicate_start`, `gap_invalid`, `telemetry_undeclared`, `telemetry_invalid`, `label_in_runtime_input` |

| Warning code | When |
| --- | --- |
| `unknown_field` | A field is not part of `motion/0.1` and is ignored. |
| `clock_kind_implied`, `clock_kind_unknown` | The clock kind came from the mode, or it is unknown. |
| `mapping_not_applied` | `mapping` is kept as a description. |
| `media_absent` | The session names no media. |
| `sequence_numbers_missing`, `sequence_without_time_base` | An image sequence skips numbers or has no fixed step. |
| `frame_count_differs` | The declared engine frames and media frames differ. |
| `region_outside_media`, `anchor_outside_media` | A box or anchor lies outside the media. |
| `anchors_absent` | A live session with media and a trace has no anchors. |
| `time_off_step` | `t` is not `f × step` under a simulation clock. The frame id is used. |
| `event_unknown` | An `ev` is not part of `motion/0.1`. It is counted and ignored. |
| `run_missing`, `run_id_reused`, `run_incomplete`, `end_without_start` | A run is missing, reused, incomplete or ended without a start. |
| `interrupted_on_start_ignored`, `interrupted_unknown` | `interrupted` appears on a start row, or is missing from an end row. |
| `press_unreleased`, `release_without_press`, `consume_without_input` | An input event has no matching press, release or input. |
| `rows_inside_gap` | Rows appear inside a marked gap. |

## What a session cannot establish

- A `fixed_offscreen` capture shows authored motion. It cannot show runtime stalls, frame pacing or device performance. The engine's fixed step is a declaration, not a measurement of when frames were presented.
- Validation attributes no visible change to an input, the application or the recorder.
- Engine frame ids and video positions are reported side by side but never mapped. Equal counts are only a count. Alignment with anchors and their uncertainty is RM-02.
- Silence in the trace means inactivity only when `inactive_policy` is `omitted`, the trace is complete and the session valid.
- `never_triggered` requires a catalog, a complete trace and a valid session. Otherwise, coverage is unknown.
- Constant spacing is judged to one tick of the media's own time base.
- A bare video has unknown clock, events, coverage and cause.

The RM-01 baseline, with synthetic sessions, labels and observations from Retina 0.8.2, is in [bench/motion/rm01](../bench/motion/rm01/README.md).

## Timing and recording quality (`motion cadence`)

**Development preview of [RM-02](retina-motion.md#rm-02--measure-timing-and-recording-quality). No release includes it; the report may change.**

```sh
retina motion cadence capture/ --json
retina motion cadence capture/ --media capture/recording.webm
retina motion cadence recording.mp4 --timing-only --json
retina motion overhead --without run-a/ --with run-b/ --json
```

`motion cadence` reads a session the way `motion validate` does, with the same errors, warnings and exit status. It decodes the video once unless `--timing-only` is given. Then it reports these parts separately:

| Key | What it holds |
| --- | --- |
| `observations.timing` | The stored timestamps in their own ticks. `quantization` gives the rounding bound of each timestamp: half a tick, or zero for numbered images. `intervals` gives the spacing. `constant_rate` gives the periods that explain every timestamp within that bound, or `inconsistent`, with the standard rates it admits. `expected_period` lists each candidate with its source and says whether it is independent of the timestamps, whether it agrees with them, and which one is used. A candidate must describe the recording, not the application: `manifest_step`, `capture_telemetry` (the capture rows' median interval), `render_telemetry_multiple` (k render periods, only when the media's own median interval is k render periods: a recorder may keep one frame in k), `mp4_sample_duration` and `matroska_default_duration` (used only when the timestamps' own constant rate confirms them: a muxer writes them, and a variable-rate file can carry a nominal one), or the timestamps' own constant rate. `render_cadence` reports the render period and the media-to-render ratio on its own; the render period alone never counts a media gap. |
| `observations.timing_gaps` | Intervals spanning missing frames, counted against the expected period. Frames are assumed to sit on a grid of that period. An interval is then a whole number of periods within the quantization. Off the grid, the nearest whole number of periods is used. `gap` means missing frames whatever the rounding; `possible_gap` means the rounding can explain the interval. No gap is counted when one constant rate at the expected period explains every timestamp. A container period that the timestamps contradict, or one that no constant rate confirms when no declared step or telemetry gives the period, produces `ambiguous_against_container` entries only: conditional counts, never missing frames, coverage or a `recorder_gap`. |
| `observations.holds` | Runs of exact copies of the decoded samples, with `start_s`, `end_s` and duration. A pause is a hold of at least 0.5 s. |
| `repeat_details` | The [shared repeat evidence](repeat-details.md), for the whole video. |
| `alignment` | Engine time on the media timeline, from the manifest's `anchors` only. Each anchor's bound is its `uncertainty_s` plus half a media tick. With no anchor, `unknown`. With one anchor, or agreeing anchors at one engine time, `offset_only`: an offset there, never a drift; duplicates give the intersection of their intervals and are all listed in `anchors_used`. With two or more, `aligned`: the lines within every bound give `rate` bounds, `drift` in ppm (`detected`, `not_detected` or `poorly_constrained`), `residuals` and `uncertainty`. An anchor that is the only obstacle to a fit is rejected and named. Otherwise the result is `contradictory`, for example when media time falls while engine time rises (a clock reset). Anchors are sorted by engine time first, so their order in the manifest does not matter. Past 1,000 anchors an evenly spread subset (with both ends) is fitted and every other anchor is checked against the fit: `anchors_omitted` counts them and names those no admissible line reaches, which lowers the confidence and reports a loss of sync. |
| `clock_quality` | `drift`, and `loss_of_sync`: `detected` when drift moves the clocks 40 ms apart over the media, when an anchor is rejected or when anchors contradict; `possible`; `none_detected`; or `unknown` without two anchors. |
| `capture_coverage` | The engine span of the trace on the media: uncovered head and tail, time missing inside the media, and the covered fraction, all as bounds. `unknown` without an alignment. Without an expected period, missing frames cannot be counted: `missing_inside_media_s` and `covered_fraction` are `null` and the status is `partial` (the head and tail are still measured). |
| `telemetry` | The `render_frame` and `capture_frame` cadences (median period, long intervals) and the `intent_motion` rows. |
| `attribution` | For each hold and timing gap, the engine interval it maps to (`outer` and certain `core`), and what each source says. Intent is `hold`, `motion`, `mixed` or `unknown`; without intent rows, animation runs stand in. Render and capture are `continuous`, `interrupted` (one long interval spans the event's certain core, but for one period of that channel at each edge) or `unknown` (including an interruption over part of the event only). For a hold (repeated pictures) the cause is `intentional_hold` when intent says hold and the capture rows do not stop; `app_stall` when motion was intended and only the render rows stop across the whole hold on a live clock; `recorder_gap` when the render rows continue and the capture rows stop. For a timing gap (missing timestamps) intent does not decide: an intended hold cannot explain missing frames. The cause is `recorder_gap` when the render rows continue and the capture rows stop or are absent (the gap is counted at the media's own period); `app_stall` when the render rows stop and motion was intended on a live clock. Everything else, including any conflict, is `unknown`, with the reason. A video alone, an invalid session, an unaligned session and a fixed simulation step never give `app_stall`. |
| `claims` | What the session cannot establish. |

`motion overhead` compares runs of one workload without recording (`--without`) and with it (`--with`), paired in order. It reports the with-minus-without differences in render frame interval and render value, with their range over the pairs, and the capture rows' own value in the recorded runs. Runs that differ by more than the recording give `mismatch`: another mode, clock, build, viewport, animation catalog, run count, render unit or `target_rate`, or both durations and frame counts more than 20 % apart. A run without `target_rate` gives `insufficient_evidence` (runs aimed at 60 and 30 fps would otherwise read as overhead), as do an invalid session and too few render rows. A fixed step gives `not_applicable`.

`--repeat-events FILE` is checked before anything is read: the manifest, the trace, the video (or `--media`), an image sequence's files and standard output are refused by any name (exit status 2). The file replaces its destination only when the command succeeds; a failure to write it is exit status 1 and leaves the old file. When no pictures are compared (a video that cannot be decoded, an image sequence or a session without media; `--timing-only` refuses `--repeat-events`), the pixel evidence is `unknown`, `repeat_details.events_written` is `false` with the reason in `events_why`, and no event file is written: an existing one is left as it was.

The synthetic controls, their labels and a repeatable local paired experiment are in [bench/motion/rm02](../bench/motion/rm02/README.md).

## Global and regional motion (`motion regions`)

**Development preview of [RM-03](retina-motion.md#rm-03--separate-camera-motion-from-local-motion). No release includes it; the report may change.**

```sh
retina gen --scenario motion-rm03 --seed 1 --out rm03
retina motion regions rm03/pan --target r1 --json
retina motion regions rm03/distinct-reference --target r1 --reference r2
retina motion regions rm03/panel-button/clip.webm --target button=48,108,24,24
retina motion regions rm03/pan-h264/clip.mp4 --frames 0..12 --method block --json
```

`motion regions` reads a session (or a video on its own) the way `motion validate` does, with the same path checks, errors and warnings. It decodes the video once, on the CPU, and measures from the pixels of each pair of consecutive presented frames (`pos`, `pos + 1`). The report is `report_version` 2.

1. **Global motion.** One translation and uniform scale of the picture outside the target boxes: a pan, a scroll, a zoom (also off-centre). It comes with its support, any competing motion, a confidence and the brightness change.
2. **Each region** (`--target`, at most 8, and one `--reference`): its displacement, direction, velocity and, when its evidence supports one, its scale. It also reports its `appearance_match` and in-picture fraction and a confidence. With a measured global motion, the report adds the motion predicted at the region's centre and the **residual**. The residual is the region's displacement minus that prediction, and its scale over the global scale when both scales are known.
3. **Target against reference** (`differential`): their difference, only when both are measured with a confidence and an appearance match of at least 0.5. The scale ratio is shown only when both scales are known. The displacement is shown only when nothing zooms: the global scale is known and within 0.002 of 1, or, without a global estimate, both regions' scales are. When neither is supported, the differential is `not_justified`.

### Regions

A region is a box `X,Y,W,H` in media pixels at the first analysed frame, optionally named (`button=48,108,24,24`), or the id of a manifest region given in `bbox_px`. A manifest box in the manifest's own coordinates (`bbox`) is refused (exit status 2): engine coordinates are never mapped to media pixels. A region's `frames` (engine frames) are not applied. Boxes must lie inside the picture and measure at least 8x8 pixels.

A region keeps its appearance from the first analysed frame: textured windows sampled in its box. On every pair the box is placed where the region has moved, and those windows are looked for there. The share found is `appearance_match`. It is an appearance match, not a measured visible area. Occlusion, leaving the picture, turning, deformation and a change of appearance all lower it, and a box that also holds other content starts with that content in its appearance. Only the windows found are tracked to the next picture.

| `appearance_match` | Outcome |
| --- | --- |
| At least 0.75 | The estimate can be `measured`. |
| 0.25 to 0.75 | It is `ambiguous` (`partly_visible`). The box still follows it, but it is never used for a residual or a differential. |
| Under 0.25, or out of the picture | The region is lost and its box is held. It is taken up again only when 60 % of its appearance returns at that place; until then it is `region_lost`. |

Re-detection elsewhere, and identity across cuts, belong to RM-04. The box follows the region's own measured motion. Its size follows the region's own scale. When that scale is unknown and the picture measurably zooms, the box takes the measured global scale as an explicit prior (`box_scale: "global_prior"`). When it is unknown and nothing zooms (a button growing or pulsing on a still background), the box takes the size at which the region's appearance matches best on the next picture: its reference windows are compared 3 % either side of the current size, and the peak of a parabola through the three (at most 6 % away, at least 1 %) resizes the box when it matches at least as well (`box_scale: "appearance"`). Both are tracking estimates for placing the box: the region's `scale`, the residual's and differential's `scale_ratio` and the segment's `scale` stay `null`. Otherwise the size is unchanged.

### Scale

A scale is reported only with evidence. `scale_status` is one of:

| `scale_status` | Meaning |
| --- | --- |
| `fitted` | The points spread at least 6 working pixels (RMS) from their mean, and a scale explains the matches significantly better (an F test of the two fits). |
| `unit_supported` | The points spread that far and no scale explains them better: evidence of a unit scale, with `scale_se`. |
| `unconstrained` | The points do not spread enough, or two layers explain them. `scale` is `null`, with `scale_why`. |

A box of about 24 px or more is needed for a scale: a 1 % per-pair error is half a pixel only 50 px from the centre. A `null` region scale makes the residual's `scale_ratio`, the differential's `scale_ratio` and the segment's `scale` `null` too. A segment's `scale` is the product of its pairs' scales, with `scale_se` from their relative standard errors. `scale_se` comes from the residuals of one pair and does not include errors shared by its points, so it understates the error of small regions.

### Confidence and support

`confidence` is the share of matched points that follow the estimate, capped by their number. It measures support, not accuracy: a wrong estimate can have confidence 1.0 (all the inaccurate estimates in the RM-03 evaluation had it). Use `status` and `reasons` to decide whether an estimate is usable.

### Conventions

| Item | Convention |
| --- | --- |
| Space | Media pixels: the decoded picture as displayed (rotation applied, sample aspect ratio not applied), as `retina inspect --crop` counts them. |
| Origin and axes | The top-left corner of the picture. Pixel `(i, j)` covers `[i, i+1) x [j, j+1)`, so its centre is `(i + 0.5, j + 0.5)`. x points right and y down. |
| Transform | A point `p` of frame `pos` is at `s * p + t` in frame `next`. `s` is a uniform scale ratio (no rotation) whose pivot is the origin, and `t` is in media pixels. `zoom_centre` is the point a fitted zoom keeps still, `t / (1 - s)`. |
| Displacement | How far a point moved, in media pixels. For the global motion it is measured at the picture's centre (`at_centre`); for a region, at its box centre. |
| Direction | `atan2(dy, dx)` in degrees: 0 is right and 90 is down, clockwise on screen. It is `null` when nothing moved. |
| Velocity | The displacement divided by the pair's own interval between stored timestamps, so a variable frame rate is kept. |
| Positions | `pos` is the absolute presentation index (`retina inspect --frame`). `pts` is the stored timestamp in the media's time base. Neither is an engine frame id. |

### Status and reasons

Each estimate is `measured`, `ambiguous` (an estimate that is shown but not used for attribution) or `unknown`. Reasons:

| Reason | Meaning |
| --- | --- |
| `low_texture` | Too few textured windows: flat colour, or edges only. |
| `no_correspondence` | Textured windows found no consistent match in the next picture: a cut, a full-frame change, motion beyond the search reach, or content that left. |
| `low_support` | No single motion holds half of the matched windows. |
| `competing_motion` | Another motion holds a large share. For the global motion: a second coherent fit holds at least 15 % of the matched windows, however dominant the first (see [Layers](#layers)); or two translations at least 0.2 working pixels apart explain the matches better than one motion (a panel drifting under half a pixel, or easing to rest: two layers, not a zoom). For a region: a second fit holds at least 15 % and more than half as many windows as the first, or two translations explain a fitted scale better. Causes include layers, parallax and a large foreground transition. |
| `model_mismatch` | For the global motion, an affine model explains 15 % more of the windows: rotation, shear or perspective. For a region, a similarity with rotation fitted to its matched windows turns at least 1 degree per pair, by at least 4 standard errors: the region turns, which the reported model (no rotation) cannot follow. A small box turning a few degrees keeps every window within the inlier tolerance, so this is judged from the turn itself. |
| `partly_visible` | A region's appearance match is under 0.75 (see [Regions](#regions)). |
| `not_visible`, `region_lost`, `outside_frame` | See [Regions](#regions). |

A residual is `measured` only when the region and the global motion are both measured. Otherwise it is `unknown`, and `why` says which part was missing.

### How it measures

Both trackers start from the same points: a grid of 15x15 windows for the global motion, and the region's reference windows. A point counts when two checks pass:

- the window it reaches correlates with its own at least 0.85 (zero-mean, normalized);
- tracking back lands within 0.75 working pixels of where it started.

Normalizing each window makes a uniform change of brightness or contrast inside it leave the match in place. The brightness change (`luma_change`, `contrast_ratio`) is then measured from the matched windows.

Each point is tracked from several starts, and the better track is kept:

- no displacement;
- the translation a coarse search finds. The search is an exhaustive normalized correlation of the whole picture, or of the region's box, over at most 48 working pixels, at the coarsest pyramid level where the area is at least 12 px and textured.
- for a region, also the global motion at that point.

A region's coarsest tracking level is the one at which its window still fits inside the region. Its tracking windows grow with its box, but never past it: the reference windows were sampled at least their radius inside the box and keep their place relative to it, so a window that grew with a growing box would straddle the region's edge and mix in what surrounds it (a still background, a panel moving otherwise).

One robust fit gives the translation and scale. RANSAC hypotheses are scored by their truncated squared residuals within 0.4 working pixels, then least squares runs on a core that narrows to the residuals. A fitted scale, or for the global motion a translation, that two translations explain better is reported as two layers. Two layers whose motions differ by less than 0.2 working pixels per pair cannot be told apart.

### Layers

Pixels alone do not tell which of two layers is the background. In one pair, a panel covering 79 % of the picture and easing over a still background looks like a page scrolling under a still header and footer that hold 21 %: one layer moves, the other is still. The command therefore withholds the attribution whenever the global points split into two coherent motions and the smaller holds at least 15 % of them, however dominant the larger: the global motion is `ambiguous` (`competing_motion`), its row gives the dominant layer's estimate with `attribution` saying it is withheld, and no residual, segment or scale prior uses that pair. A region's own displacement is still measured. Once two layers have made a pair ambiguous, the next pairs stay ambiguous while both layers are still seen and each moves about as before (within 2 working pixels plus 25 %), even if the second now holds fewer points; nothing carries across a long interval or a pair without the two layers.

What this cannot settle:

- A still or moving layer holding less than 15 % of the points from the start is taken as foreground. A header over a scrolling page is then measured, as it should be, but so is a panel that already covered 85 % of the picture when the analysis started (with `--frames`, or in a recording that starts mid-slide).
- A still header and footer together holding 15 % or more make a scroll `ambiguous` (in RM-03's label policy that content, over 20 % of the picture, already makes the global motion `either`).
- Layers under 0.2 working pixels per pair apart are one motion, mixed by their shares.

- `flow` (the default): pyramidal Lucas-Kanade.
- `block`: an exhaustive search for the best normalized correlation at each pyramid level, with a parabolic sub-pixel step, then a gradient (Lucas-Kanade) step at full resolution from the match, kept when it stays within half a pixel. The parabolic step alone is biased by the sub-pixel phase, which a small region's spread turns into a scale error.

`method.search_bound_working_px` (48) and `method.tracker_reach_working_px` are theoretical bounds. The reach observed on the RM-03 expanded set is in [bench/motion/rm03](../bench/motion/rm03/README.md#observed-reach). On those synthetic scenes both trackers followed pans of up to 48 px per pair and regions of 32 px or more moving up to 12 to 16 px per pair. Whether a 16 px region is followed depends on its texture more than its speed, and an object of 16 working pixels (a 48 px object at `--max-side 640` from 1080p) can be lost. Pictures wider or taller than `--max-side` (1920 by default) are scaled down for the measurement, and working pixels scale with them. Results are reported in media pixels.

### What it cannot establish

- Pixels show how content moved, not why. A camera move, a scrolling page and a moving layer give the same pictures, so no cause is inferred.
- A residual is geometry. It judges neither animation quality nor device fluency.
- With parallax, perspective, rotation or competing motion there is no single global motion, so attribution stays unknown. With low texture, occlusion or an unreliable reference it stays unknown too.
- Nothing is interpolated across a long interval (over 1.5 times the median interval) or an unmeasured pair. Segments in `summary` break there.

### Limits and exit status

Each run allows 8 targets and one reference. Working memory holds two picture pyramids and a 64 MiB queue of decoded pictures, whatever the length of the video. The report itself grows with the pairs it lists: at most 2,000 pairs and 200 segments per entity, while the summary counts them all. Peak memory therefore grows with the length of the video until 2,000 pairs, then stays flat (see [bench/motion/rm03](../bench/motion/rm03/README.md#time-and-memory) for measurements).

| Exit status | Meaning |
| --- | --- |
| 0 | Measured; unknowns are allowed. |
| 3 | The session is invalid, including media that cannot be read as a video, as in `motion validate`. Nothing is measured. |
| 1 | The input does not exist, cannot be decoded or is an image sequence. |
| 2 | Bad arguments. |

`retina gen --scenario motion-rm03 --seed 1|2|3|4 --out DIR` writes the synthetic scenes to `DIR`, which must not exist yet. Anything already there (a directory, even an empty one, a file, a symbolic link) is refused with exit status 2 and left exactly as it was, including its mode, owner and inode. The set is built in a hidden directory beside `DIR` (`.DIR.retina-gen-PID-K`, private to the run: mode 0700 on Linux and macOS) and published only when complete, by one move of the whole directory that fails rather than replace anything: `renameat2` with `RENAME_NOREPLACE` on Linux, `renamex_np` with `RENAME_EXCL` on macOS, `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` on Windows. The published `DIR` then gets the permissions of a new directory there. There is no other way of publishing: on another system, or a file system without such a move, the run fails (exit status 1) and publishes nothing. A path that another writer creates during the run makes the run fail (exit status 1) and is kept as it was. A failed run removes only its own hidden directory, never anything at `DIR`, and leaves nothing at `DIR`; a run killed outright (SIGKILL) leaves its hidden directory beside `DIR`, which later runs neither reuse nor remove.

The synthetic scenes, their exported truth, the tolerances and the tracker comparison are in [bench/motion/rm03](../bench/motion/rm03/README.md).

## Region tracks and discontinuities (`motion track`)

**Development preview of [RM-04](retina-motion.md#rm-04--track-regions-and-detect-discontinuities). No release includes it; the report may change.**

```sh
retina gen --scenario motion-rm04 --seed 1 --out rm04
retina motion track rm04/gap-1f --target r1 --json
retina motion track rm04/layer-delay --target r1 --target r2
retina motion track rm04/release-return --target r1 --json
retina motion track rm04/pos-jump/clip.webm --target card=50,70,40,40 --frames 0..40
```

`motion track` reads a session (or a video on its own) the way `motion validate` does, with the same path checks, errors and warnings, and `--media` to pair a video with a manifest that names none. It decodes the video once, on the CPU, follows each region through the presented frames in order with the trackers of `motion regions`, and lists what changed. Regions are given as for `motion regions` (`--target`, at most 8, and one `--reference`); a manifest region's `target` names the trace object it shows. The report is `report_version` 1. It writes no file.

| Key | What it holds |
| --- | --- |
| `tracks.<id>.observations` | One per frame: `pos`, `pts` (stored ticks in the media's `time_base`) and `pts_s`, `state`, the `box` and where it came from (`box_source`), the centre (only when `visible`), `appearance_match`, `in_frame_fraction`, `velocity_px_s` and `acceleration_px_s2` inside a piece (with `velocity_se_px_s`), `scale_in_piece`, and the pair's status, reasons and confidence. |
| `tracks.<id>.pieces` | Runs of frames where the region is observed without a break: `from`, `to`, why each starts (`given`; `reacquired`, with the evidence of its identity; `continued`, after a timing gap or an unmeasured pair) and ends (`lost`, `cut`, `left_the_picture`, `identity_ambiguous`, `identity_unverified`, `transition` (a dissolve or a partial blend over it), `timing_gap_or_unmeasured_pair`, `relocated` (taken up again elsewhere on the next frame), `unknown`, `end_of_analysis`). |
| `events` | Candidates, informational entries and undetermined entries, each with `class`, `status`, `scope` (`global` or `region`), `region`, `frames` (`[first, end)`: absolute presentation positions), `pts` and `pts_s` (of the first and last frames), `box` (media pixels), `evidence`, `reasons` and `interpretations`. |
| `layer_timing` | Per pair of regions: the lag that best aligns their velocities (`lag_frames`, `lag_s`), its correlation and mismatch, and `lag`, `in_step`, `no_clear_lag`, `unobservable` or `unknown`. |
| `alignment` | Engine time on the media timeline from the manifest's anchors: `aligned`, `offset_only`, `unknown` or `contradictory`; the anchors' `engine_span_s`, and how many runs could not be placed (`runs_unplaced`). |
| `claims`, `claims_total`, `claims_by_status` | Each animation run of a declared object checked against the pixels (listed up to 1,000; every run counted by status). |
| `declared_positions` | Per region that declares an object: the trace's `bbox_px` samples of that object over the whole trace against the region's observed box. |
| `releases`, `releases_total`, `releases_by_status` | Each release of a declared control: its response measured against its state before the press (listed up to 1,000; all counted). |
| `undetermined` | Where the pixels cannot decide (also listed in `events`). |

### States

| `state` | Meaning |
| --- | --- |
| `visible` | The region's appearance is found in its box (`appearance_match` at least 0.75). Its centre and box are a pixel observation. |
| `partly_visible` | 0.25 to 0.75 of its appearance: the box is an estimate, not an observation. |
| `hidden` | Its appearance is not found at its box, nor once nearby. The box is held where it was; nothing is measured. |
| `outside` | Its box has left the picture. |
| `ambiguous_identity` | More than one place nearby matches its appearance, or another object that looks like it was in view at the loss or is at the return (the rival scan found it). |
| `identity_unverified` | Its appearance is back (at its place or once nearby), but no whole-picture scan could be made to check that nothing else looks like it: the region's scan allowance did not cover it (`scan_allowance_spent`), the scan was saturated (`scan_saturated`), or no level gives a usable template (`no_scan_template`). The cause is in `redetection.cause`. Not an observation, and not evidence of several matches. |
| `in_transition` | Inside a dissolve (or a partial blend over the region): each picture blends two others. |
| `unknown` | Too little texture to follow. |
| `ended` | The track ended at a cut. |

### Identity

A piece starts where the region was given, or where it is taken up again. Two things count as a candidate return: its appearance returns at its last place (60 % of its reference windows), or it is found once, and only once, within four box sides of its last place, at one of six sizes from 0.8 to 1.4 (refined to the best size within 12 %). A candidate is taken up only when the whole picture shows nothing else that looks like the region, at the loss and at the return:

- **Rival scan.** The region's appearance at its first frame is correlated with the whole picture at every position of the coarsest pyramid level where it keeps at least 8 samples on its shorter side (coarser, down to 4, for a picture over 65,536 positions), at three sizes; every peak of at least 0.6 is refined with the finer template and kept when the region's reference windows are found there (60 %). Peaks are positions of local maxima, so a narrow match is not missed between grid points; a scan with 16 peaks or more is saturated and proves nothing.
- **Decision.** Another match at the loss (other than the region itself) or at the return (other than the candidate) makes the return `ambiguous_identity` and its `reappearance` undetermined, with `rival_scan` (`rivals_at_loss`, `rivals_now`, `searched_at_loss`, `searched_now`) in its evidence. A scan that could not be made, at the loss or now, makes it `identity_unverified` instead, with the cause (`not_searched_at_loss` or `not_searched_now`): insufficient evidence is never read as uniqueness, nor as several matches. A match where a rival already was at the loss is that rival, not a return.
- **Allowance.** Each region has its own scan allowance, counted in template samples correlated (places × 3 sizes × template samples; one scan is at most 65,536 × 3 × 256). It starts at two maximal scans and earns an eighth of one with every analysed frame, up to that cap. A scan is made only when the allowance covers it, and a scan at a return must leave enough for a scan at the next loss. So a region's scan work over a run is at most the cap plus the per-frame allowance times the frames, it makes at most two scans per frame, and no region's scans depend on another's or on the order of `--target`. `tracks.<id>.rival_scans` gives the scans made, their work, and the scans not made by cause; `thresholds.rival_scan` the numbers.
- **When a scan cannot be made.** A return that cannot be checked now (the allowance) stays `identity_unverified` and is checked again on later frames: once a scan finds no look-alike, the region is taken up again (a new piece; nothing is joined across the unverified frames). A scan that could not be made at the loss cannot be made up later, so that episode stays unverified.
- **Gaps and identity are separate.** Events measure where the region's appearance is missing from its own box and where it comes back; whose appearance it is is decided apart. While a region is lost (hidden, `ambiguous_identity` or `identity_unverified`), each interval where its box does not show its appearance is reported on its own, and it ends on the first frame where the box shows it again (60 % of its reference windows), even if that return is ambiguous or unverified. A look-alike found elsewhere is not a return to the box. Each interval gives one entry: a short one (1 to 3 frames) is a `transient_gap`, a candidate when the region was taken up on the return frame, otherwise `undetermined` with the reason (the look-alike, or the cause of the missing scan); a longer one is a `disappearance` up to the return plus a `reappearance`, a candidate only when the return was verified. With no return to the box, a disappearance runs to the end of the analysis or to a cut, never across it, and a look-alike found elsewhere gives an `undetermined` `reappearance`; an interval of up to 3 frames cut off by the end of the analysis or a cut is `undetermined` without a class, since a gap and a disappearance cannot be told apart there. No return to the box establishes identity, motion or a new piece: the track is taken up again only by the identity rules above. One pass over the frames finds the intervals.
- **Limits.** The scan sees only luma appearance at the region's first-frame size within 0.9 to 1.12; an object that differs only in colour, or a rival seen only at a very different size or rotation, is not found. A region too small or too flat to scan, or one among many look-alikes (a saturated scan), stays `identity_unverified` after any loss. A track never continues across a cut, and nothing is filled in across a frame where the region is not observed: velocities and accelerations exist only between frames of one piece, and a timing gap breaks the piece too. A missing scale is never taken as 1: `scale_in_piece` is the product of measured scales, and `null` once a pair has none.

### Events

| `class` | What the pixels show |
| --- | --- |
| `cut` | Consecutive pictures share no content after the picture's own motion. |
| `dissolve` | Every picture between two endpoints is a linear blend of them, over at least 75 % of the picture. Both endpoints are inspected: a region present in one only is not reported as disappearing. Blends are sought between consecutive frames and between frames 8 apart: a long dissolve changes each picture by less than a luma step. Its endpoints are then the last frame at weight 0.015 or less and the first at 0.985 or more (`compared_frames_apart` says which); a run's thumbnails are thinned to 256, so a blend of any length is fitted in bounded memory (`weights` and `weights_at`). A step of brightness inside such a run (one pair carrying more than half of the change) is not a blend. |
| `fade`, `partial_blend` | Informational: endpoints that differ by brightness only; a blend over part of the picture (an overlay fading in or out), with its `changed_box`. |
| `flash` | Brightness leaves and returns within 3 frames, brighter or darker (`direction`). `global`: the picture's mean, with most of the picture changing that way. `region`: the region against its ring of surroundings, while its appearance stays and the ring does not change. A global flash is never blamed on a region. |
| `position_jump` | A displacement unlike the motion on the pairs before and after: its excess over their average must pass 6 px, 15 % of the region's size and 1.5 times the faster neighbour (twice it with one side). For a region, the displacement is taken after the picture's own motion when that is measured on the three pairs; when it is measured on none, the region's own; otherwise the entry is `undetermined`. `global`: the whole picture jumped (no region is blamed). A one-sample pause, a reversal, a bounce or an overshoot stays below the bound. |
| `scale_jump` | The same rule on the log of the region's measured scale (0.06 at least), or a size found by search at least 0.15 away. |
| `transient_gap` | The region's appearance is missing for 1 to 3 frames, its surroundings unchanged, and it returns. |
| `disappearance`, `reappearance` | Missing longer, with the layer's edges gone and the box now showing what surrounds it: its luma spread within 1.5 times the ring's and its mean within 0.75 of the ring's spread of the ring's mean (`box_vs_ring`). Its return to the box, with the evidence of its identity. A return whose identity is not observable is `undetermined`. |
| `content_change` | The appearance went while the surroundings stayed and the box does not show them: new content in the same place, whether its edge contrast stayed or dropped (a new title on the same panel). |
| `occlusion` | Something covers the region: partly (`partial`), or fully after a gradual loss or with its surroundings changing at once (`full`). It runs from the onset (the frames where the box showed the region only in part) to the first frame where the box shows it fully again (75 % of its appearance), or to the end of the analysis or a cut when it does not; never into the next missing interval. Not an anomaly. A region leaving the picture is not an occlusion. |
| `layer_lag` | One region repeats another's motion later: the shift (at most 6 frames) correlates at least 0.9 and removes at least half of their mismatch, which is at least 10 % without it. |
| `timing_gap` | An interval over 1.5 times the median: nothing is carried across it. |

Not events, by design of this version: a permanent step of brightness (of the picture or of one layer) without a return is not a flash, a fade needs a ramp, and the track continues through it; a push or slide transition is reported by what the pixels show (a `cut` where the thumbnails stop correlating, a global `position_jump` where the picture moves at once), with no transition class of its own; colour is never read (luma only), so a change of colour alone gives nothing.

Thresholds are listed in `thresholds`. An event is a measurement, not a verdict: `interpretations` lists hypotheses (an intended snap, a capture fault), and no event says whether something was intended. A region change during a dissolve, a partial blend over it or a global flash is `undetermined` (`explained_by`). This is judged for each missing interval on its own, from its onset to the loss: the explained interval is undetermined up to its return to the box, the global event is kept, and earlier and later intervals are judged without it. A change of the ring over a pair of frames that a global flash or blend touches is not taken as something covering the region. An episode without a missing interval (partly visible, or inside a blend) is explained when the change touches its first frame.

### Trace

Without anchors, or with one, engine time is not placed on the media: nothing is associated, claims are `unknown` and releases `unaligned`. With two consistent anchors (`aligned`), engine times are mapped with their bounds, and only within the anchors' span: a run that starts or ends outside it is not placed (`placement` in the alignment). The rate is taken as the alignment fits it (`alignment.rate`); it is not checked against a fixed-step session's own step, so two anchors that imply a rate far from 1 are accepted and every placement follows them. Runs are named `animation#1` for a numeric run id, `animation#"1"` for a string id and `animation#?` for none (the animation quoted when it holds `#`, `"` or `@`; `@line N` added when a name would repeat); `run_key` and `candidate_keys` give the typed `{animation, run, line}`.

- **Association.** A region event is given the runs of the object its region declares whose certain interval (start's upper bound to end's lower bound) overlaps the change into its first frame: `run` (one), `ambiguous` (several), or `none`. `candidates_total` counts them all and `candidates` lists the first 16 (by start); runs that only touch it within the bounds are counted in `boundary_total` and sampled in `boundary`. When a run of that object that cannot be placed may overlap the event (it starts before the event's end or ends after its start as far as the trace says), the answer is `uncertain` (or `ambiguous` with two placed candidates), with `unplaced_total` and a sample in `unplaced`: an unplaceable run never yields a confident `none` or a unique `run`. Global events are not associated. Runs are swept once per object in time order, so the cost grows with events plus runs, not their product.
- **Claims.** Each run of a declared object: `visible` with the time the region moved (`visible_s`) and three checks, or `not_visible` (visible and still throughout), `unknown` (not observed or not measured during part of the run, or the run not placed), `no_region` or `ambiguous_owner`.
  - `duration_check`: motion slower than the still threshold at a run's ends is not seen, so the visible duration a run of `dur` seconds shows depends on its curve. For each supported curve over `dur` from the mapped start, the visible duration it would show is computed (`expected_visible_s`); the duration is `consistent` when one of them is within the mapping's bounds plus two frame periods of the measured one (`curves_explaining`), `differs` otherwise. A motion that ends where it started (a pulse) is compared as is. An interrupted run is compared with the time it actually ran.
  - `curve_check`: progress along the line from the region's position at the run's mapped start to its position at the mapped end, against the share of the run's time elapsed. Its tolerance is three standard errors of the measured progress (from the trackers' translation errors) plus the timing bounds' share of the duration and 0.02. It reports the gap to the declared ease, the best-fitting supported curve, the curves within tolerance, and whether the best fit is `identifiable` (the only one within tolerance). Supported eases: `linear`, `smoothstep`, and ease in, out and in-out, quadratic and cubic (names compared without case or punctuation, so `easeInOutCubic` is `ease_in_out_cubic`); another ease, or an interrupted run, is `not_compared` with its reason.
  - `position_check`: see below, over the run's time.
- **Declared positions.** Object samples (`obj` rows) with `bbox_px` are compared with the region's observed box, in media pixels as given: engine coordinates are never transformed, and declarations never feed the tracker (the pixel tracks are the same with any trace). Samples are indexed once per object by mapped time, so each listed claim reads only its own interval.
  - **Frames.** A sample is used when it maps, within the anchors' span, to exactly one analysed frame inside its bounds. Skipped samples are counted by reason (`outside_the_anchors_span`, `no_frame_at_that_time`, `several_frames_within_the_bounds`, `no_bbox_px` (missing or null: never zero), `region_not_observed`, `over_the_sample_limit` at 4,096 per check). Declarations of one frame are collapsed: equal boxes (centres within 2 px of the first declaration for that frame) count once (`same_frame_duplicates_collapsed`); different boxes, or a box and `vis: false`, are a conflict of the trace with itself (`conflicting_frames`, with a sample in `conflicts`) and that frame is not compared. A frame declared hidden while its region is seen counts in `declared_hidden_but_visible_frames`.
  - **Over time.** Each compared frame's declared centre is compared with the observed one against 2 px plus three times that frame's centre standard error. A stretch of consecutive compared frames beyond it is a deviation, listed with its frames, times, number of frames and worst distance (`deviations`, the first 16; `deviations_total`). Two or more frames in a row, or one frame beyond twice the tolerance, prove a disagreement (`proven`); a single frame between one and two tolerances is noted, not taken as a defect. A detour inside the path is therefore found even when the endpoints and the median agree.
  - **Path.** Over the compared frames: net displacement (first to last) and travel along the path, counted in steps of at least 4 px so that pixel noise does not add up. A path is `still` (no travel), `closed` (it travels and comes back: under 4 px net) or `moving`; a closed path is never called still. Different shapes differ; two moving paths must agree within 30 degrees and a factor 1.25 in net length, and travel lengths within 1.25.
  - **Status.** `contradicts` (a proven deviation, a differing path, or a frame declared hidden while seen, with `why`); `conflicting_declarations` (the trace contradicts itself on a frame and nothing else disagrees: no agreement is claimed); `insufficient` (fewer than 3 distinct observed frames: one frame repeated cannot show a direction or stillness); `partly_compared` (no disagreement, but samples were left out by the per-check limit or the reader's 200,000-sample cap); `consistent`; `not_compared`. `coverage` gives the first and last compared frames and the largest gap between them.
  - **Limits.** Centres only: a declared box of the wrong size with the right centre agrees. The tolerance follows the tracker's own error estimate, not a measured ground truth; a slow drift under it passes. Sparse declarations are compared only where they exist (see `coverage`). The checks compare declarations with pixels; whether the declared motion was the intended one is not something they can say.
- **Releases.** Each release (`up`, `tap` or `cancel`, `release_kind`) of a control a single region declares is measured against its state just before the press (`baseline_frame`): the region visible on that frame and the one before, and at rest between them, on the screen, against the picture (a control that moves with a camera or scroll), or both (`rest_frame_of_reference`); positions are then compared in that frame of reference. The press must have displaced the control's position (over 1 px plus three standard errors) or scale (over 0.01 in log plus three), as accumulated over measured pairs from the baseline to the release. After the release, the change since the release is projected on the way back to rest, per displaced component: `first_return` is the first frame that moves toward rest, `overshoot_share` how far past rest it went, `settle` the first frame from which it stays still (in its frame of reference) for at least 0.25 s to the window's end, and the offset from rest there decides: `returned` (back within the same margins) or `settled_away_from_rest`. Each time is given after the release and after the next consuming update when the trace has one. The window ends at the next press on the same object or after 5 s: a touch on another control does not reset it. Other statuses: `moved_away` (farther from rest after the release), `no_return` (it stayed where the press left it), `not_settled`, `not_displaced`, `no_baseline` (not observed at rest before the press, for example a second press before it settled), `not_visible`, `no_region`, `ambiguous_owner`, `unaligned`, `unknown` (the two frames of reference disagree, or a quantity is not measured), and `no_trace` (one row per declared region when the session has no trace).

### What it cannot establish

- Pixels show what changed, not why. A camera move, a scroll and a moving layer give the same pictures; a missing layer, a capture fault and an intended blink give the same frame.
- A trace is a declaration. It is related to the pixels only through anchors, and checked against them.
- A fixed-step offscreen capture shows authored motion, not device fluency or capture artefacts.
- Identity is an appearance match. Two objects that look alike cannot be told apart, and the command says so instead of choosing; two that differ only in colour look alike to it.
- An identical object that arrives near the region's place while the region is gone, and is the only look-alike in view when it is found, is taken as the region: nothing in the pixels at that moment tells them apart, and the track then follows it.
- Colour is not read. A change of colour alone, or an object distinguished only by colour, is invisible to every check.

### Limits and exit status

Each run allows 8 targets and one reference, and 18,000 frames (`--frames` chooses a range; a region box applies to the window's first frame, frames and times in the report stay absolute). It lists 2,000 observations per region, 1,000 events, claims and releases, 16 runs per association list, and counts them all; lists are built bounded (events are pruned while they are found, claims and releases get rows only up to the limit), never built whole and then cut. It keeps at most 200,000 declared object boxes (the rest are counted as dropped) and its whole-picture scans are bounded by each region's allowance (above). Working memory holds two picture pyramids, a 64 MiB decoding queue, 64 thumbnails (and up to 256 more while a slow blend runs) and a few numbers per region and frame. Exit status as `motion regions`: 0 measured, 3 invalid session, 1 unreadable input or an image sequence, 2 bad arguments.

`retina gen --scenario motion-rm04 --seed 1|2|3 --out DIR` writes the synthetic controls to a new `DIR`, as `motion-rm03` does (seed 3: the review regression controls, a development set). The scenes, their separate truth, the matching rules, the acceptance criteria and the evaluation are in [bench/motion/rm04](../bench/motion/rm04/README.md).

## A local index and evidence within a budget (`motion index`, `motion query`)

**Development preview of [RM-05](retina-motion.md#rm-05--query-a-recording-within-a-budget). No release includes it; the index format and the reports may change.**

```sh
retina gen --scenario motion-rm05 --seed 1 --out rm05
retina motion index rm05/portfolio-run-02
retina motion query --request rm05/request.json --out evidence --json
retina motion query rm05/portfolio-run-02 --action reverse-scroll-1 --relative-ms -250..500 --region title --max-images 3 --max-bytes 750000 --out ev1
retina motion query rm05/repeat-overlap --animation card.open --instance '"1"' --out ev2 --json
retina motion query rm05/quiet-gaps --window 0..6.1 --max-images 4 --out ev3
retina motion index rm05/bare-vfr-reorder/clip.mp4
retina motion query rm05/bare-vfr-reorder/clip.mp4 --frames 40..48 --critical 1.6..1.7 --out ev4
```

`rm05/request.json` is the evidence request of the [roadmap example](retina-motion.md#how-to-review-motion), unchanged:

```json
{
  "session": "portfolio-run-02",
  "action": "reverse-scroll-1",
  "window_ms_relative_to_action": [-250, 500],
  "region": "title",
  "include": ["scene_overview", "ordered_crops", "timing_gaps"],
  "budget": { "max_images": 3, "max_bytes": 750000 }
}
```

`motion index` analyses a session (or a video on its own) once and keeps what it found in a local file. `motion query` then chooses evidence from that file and decodes only the frames it shows. A query from a new process reads the index instead of the video.

### What the index holds

The index keeps measurements of the earlier stages. It adds no interpretation.

| Part | What it holds |
| --- | --- |
| `media` | The presentation timestamps as stored (display order, the media's own ticks, edit list applied), the time base, the last frame's duration and the positions of key pictures. Variable spacing, a late first frame and pictures stored in another order than shown are kept as they are. |
| `activity` | Per frame, how many pixels of a small luma picture (160 px on its longer side) changed by 8 or more since the frame before, and the box of the change in media pixels. |
| `transitions` | Maximal runs of changing frames (2 changed pixels or more), joined across at most 2 quiet frames, with the box of their change. |
| `alerts` | The events of [`motion track`](#region-tracks-and-discontinuities-motion-track), each with `source`, `class`, `status`, `scope`, `region`, frames `[first, end)` and box, and from [`motion cadence`](#timing-and-recording-quality-motion-cadence), its timing gaps (`gap`, `possible_gap`, `ambiguous_against_container`) and holds attributed to `app_stall` or `recorder_gap`. `fade`, `partial_blend` and `occlusion` are kept as descriptions (`alert: false`). |
| `holds` | Every hold of `motion cadence` with its cause (`unknown` when the evidence does not settle it). |
| `regions` | The manifest's regions in `bbox_px` (or `--target`), whether they were tracked, and their observed boxes per frame. A region in manifest coordinates (`bbox`), smaller than 8x8, outside the picture or past the eighth is kept untracked, with the reason. A region whose id is not a name (letters, digits, `_`, `.` and `-`, at most 64 bytes), or past the ninth, is not indexed. With no region at all, `motion track` follows the whole picture only for its global events (cuts, dissolves, flashes, jumps of the picture, timing gaps); its region events are dropped. |
| `trace` | Markers and inputs (an input's name is its target) numbered by occurrence, and animation runs with their run ids as written: `1` and `"1"` are different runs, and `--instance` compares typed JSON values, so `7`, `7.0` and `"7"` are three different ids. Each engine time is placed on the media only through two or more consistent anchors, inside their engine span, as an estimate and bounds ([alignment](#timing-and-recording-quality-motion-cadence)). Otherwise it is unplaced, with the reason: no anchors, one anchor (an offset at one moment only), contradictory anchors, or outside the span. |
| `coverage` | For `activity`, `track` and `cadence`: the frames analysed, whether their lists are complete, and from which frame they are not. `motion track` analyses at most 18,000 frames and lists 1,000 events and 2,000 observations per region. A list it cut is `partial` from its last listed entry on, and is never read as "nothing found" there. |

Building runs three CPU decodes of every frame: the activity pass, `motion cadence` (exact copies) and `motion track`. When `motion track` cannot run on the manifest's regions (for example a region under 6 px at the working size), the index is built without its events: `coverage.track` is `not_run` with the reason, the regions are untracked, and queries report the alert lists as not analysed. A region given with `--target` that the tracker refuses is a usage error. The report gives the time of each stage, the frames each decoded, the CPU time and the peak memory of the process. An invalid session is not indexed (exit status 3). An image sequence is refused.

### Where it is, and when it is stale

The index is one file. By default it is `.retina-motion-index` beside `session.json`, or `VIDEO.retina-motion-index` beside a video on its own; `--index PATH` chooses another. The file is a header line and a body:

```text
{"format":"retina-motion-index/1","body_bytes":N,"body_sha256":"..."}
{...the body: format, algorithm, retina, source, settings, mode, media, activity, transitions, alerts, holds, coverage, regions, trace...}
```

The index records the following. Any difference makes it stale:

- **Sources.** The kind of input (`session` or `bare_video`), where the media came from (`manifest`, `cli` for `--media`, `input`), and the length and SHA-256 of the media, the manifest and the trace. A same-size edit of one byte changes the hash. A trace added to or removed from the session counts too.
- **Analysis settings.** `--method`, `--max-side` and `--target`, and the activity measure's constants.
- **Versions.** The format (`retina-motion-index/1`), the analysis (`algorithm`) and the Retina version that built it.

A fresh index is reused: `motion index` reports `fresh` and decodes nothing, unless `--force` is given. Its report names the index by its last path component (`index.file`), never the whole path, and says whether a build replaced an earlier index (`index.replaced`) and whether the sources were read through the descriptors held open (`source.read_through_descriptors`, true on Linux and macOS). The query choices (moments, region, budget, what to include) never invalidate an index. Analysis settings given to `motion query` must equal the index's. Otherwise the index is stale (`settings_differ`).

`motion query` refuses an index it cannot use, with exit status 4, its `status` and its reasons:

| `status` | Meaning |
| --- | --- |
| `missing` | No file at the path. |
| `partial` | The header line or the body is shorter than announced: an interrupted or foreign write. |
| `corrupt` | The body's length or SHA-256 differs from the header, the body is not a valid index, or a field or reference fails its check. |
| `incompatible` | Another format. |
| `stale` | The sources, the settings or the versions differ. Each reason is named: `media_changed`, `manifest_changed`, `trace_changed`, `trace_added`, `trace_removed`, `input_kind_changed`, `media_origin_changed`, `settings_differ: ...`, `algorithm_changed`, `retina_version_changed`. |

`--reindex` rebuilds the index first, with the settings given, else those of a stale index, else the defaults. The report then says `rebuilt` and gives the build's cost. A rebuild replaces only a Retina index (see [Writing](#safety-and-limits)): a missing, partial, corrupt, incompatible or stale index is rebuilt, any other file is refused before any work.

The index records the picture size as the decoder shows it (rotation applied, sample aspect ratio not), the size every box and crop is counted in. A query refuses an index whose size, frame count or timestamps differ from what the decoder sees (exit status 1), before it plans or encodes anything.

### Safety and limits

- **What a writer may replace.** `motion index` (with or without `--force`) and `motion query --reindex` create the index when nothing is at its path, and replace an existing file only when its first bytes are an index header (`{"format":"retina-motion-index/`). Any other file is refused with exit status 2 and left as it was: a user's notes, a manifest, a request, an empty file, an index whose header was cut before its format. These checks run before anything is created: no lock and no temporary file appear beside a refused path. A lock path that is a link, not a regular file, or not empty (not a lock this command made) is refused too.
- **Writing.** The writer takes an exclusive lock on `INDEX.lock` (kept afterwards; released when the writer exits, even when it is killed), and checks the path again under it. A second writer fails (exit status 1) instead of interleaving. The index is written to a new temporary file beside it (`.INDEX.PID.N.part`) and flushed to disk. When nothing was at the path, it is moved there by a rename that fails if anything appeared meanwhile. When an index was there, the two entries are swapped in one step (`renameat2` with `RENAME_EXCHANGE` on Linux, `renamex_np` with `RENAME_SWAP` on macOS), after checking that the path still holds the very file checked (device, inode, length, modification and change times); the entry swapped out must be that file, or the swap is undone and the run fails. Only that checked index is then removed. A system or file system without such a swap (Windows, some network file systems) never replaces an existing index: the run fails and asks for the old index to be removed. A reader sees the old index or the new one, never a part.
- **Sources held open.** Every stage of a run reads the manifest, the trace and the media from the files it opened first, so a file renamed over a source cannot mix two sources in one index or one set of images: the hashes, the analysis and the pixels come from the same files. The manifest and the trace are read from the held files themselves, each time from their start, by positional reads that neither use nor move the file's shared offset. The media is opened by its readers through the descriptor's own name (`/proc/self/fd/N` on Linux, `/dev/fd/N` on macOS, where such an open shares the held file's offset), and every media reader uses positional reads only. The macOS behaviour was checked only by emulating its `/dev/fd` semantics on Linux, not on a Mac. Before writing, the run checks that none of them changed in place (their length and modification and change times, which a write moves and nobody can set back) and, for `motion index`, that each session path still names the file it read; otherwise it fails (exit status 1) and writes nothing. A query checks again just before publishing. A rename over a source while a query runs moves the held file's change time too, so it fails the same way, safely. Without descriptor paths (Windows), stages reopen the paths and the run can only compare lengths and modification times at the end: a weaker guarantee.
- **Residual races.** A writer killed outright leaves its `.part` file beside the index, and a killed query leaves its staging directory beside `--out`; later runs neither reuse nor remove them. Between the check after a swap and the removal of the old index under the temporary name, something renamed onto that private name would be removed instead. Another program writing at the index path while the lock is held is detected by the identity checks, except between the last check and the swap itself.
- **Paths.** An `--index` that is a symbolic link, a directory, one of the inputs (the manifest, the media, the trace), the request file, inside `--out`, or anywhere inside a published evidence directory (a directory holding `evidence.json` and `images/`; its `images/` and anything below it included) is refused, and so is one whose lock file would be one of those. The path is resolved from its nearest existing ancestor (links, `.` and `..`), so another spelling of the same directory is refused too. The session's references follow the [file reference rules](#file-references). `--out` must not exist. The evidence is built in a private hidden directory beside it (`.OUT.retina-query-PID-K`) and published by one move that never replaces anything, [as `retina gen` publishes](#limits-and-exit-status). A request's `session` is a relative path inside the request file's directory: `..`, absolute paths, URLs and symbolic links leading out are refused. A request holding an evaluation label is refused.
- **Reading.** An index file is read only up to 256 MiB, with a header of at most 1 KiB. Before anything uses it, every field is checked: the timestamps rise, durations are not negative, lists hold at most 100,000 entries and 1,000,000 frames, every frame index, box, region reference and run id is in range, settings are in range, and every name and status is at most 256 bytes (reasons at most 1 KiB) without control characters. Nothing in the index names a file to open: the query finds the session's files itself and checks them against the hashes. At query time, the decoder's frame count, picture size and timestamps must equal the index's.
- **Output and work.** At most 64 images and 1 GiB per query, 32 moments, 16 critical windows and 200 listed omissions (all counted). Overlapping critical windows are merged, so each frame counts once. Candidates are generated lazily: the first 280 (64 + 16 + 200) in rank order are ranked and listed, and the rest are counted exactly (critical frames and ordered crops as intervals per crop), never listed one by one. At most the image budget plus 16 candidates are decoded and encoded, and each PNG is encoded only until it passes `--max-bytes`: one that cannot fit is dropped at once, with a lower bound of its size. Finished PNGs are kept in memory up to 64 MiB in all; for the others only their size and SHA-256 are kept. Once the images are chosen, the cached bytes of the others are released. In the private staging directory, the cached accepted images are written first, each released once written and synced. Then the second pass encodes every other accepted image again from its frame straight into its file, and the file must equal the first encoding (length and SHA-256). Encoded data held at once is therefore at most 64 MiB plus the one image being encoded, over the whole query: up to `--max-bytes` in the first pass, one 64 KiB chunk in the second. The evidence is published only when every file is complete. A failed write, or a source changed during the second pass, publishes nothing and removes the staging directory. Decoded pictures wait in a queue of at most 64 MiB. The process's peak memory is the decoder's working set, plus a second decoding session during the second pass, plus these bounds. It does not grow with the bytes accepted: for 4K noise in [bench/motion/rm05](../bench/motion/rm05/README.md#bounds-of-a-query), about 0.6 GB with nothing written, 0.95 GB for 3 images, and 1.2 to 1.3 GB from 12 to 46 images (0.26 to 1.07 GB on disk).
- **Privacy.** The index stores the media's file name only, never a directory. The report names the index and the output directory by their last component. Nothing is uploaded, and no model is called.

### Choosing moments

A query chooses one kind of moment. Each moment keeps its own `key`, so repeated runs, overlapping runs and repeated actions are never merged.

| Flag (request key) | Moments |
| --- | --- |
| `--window A..B` (`window_s`) | Media seconds: every frame on screen at some time inside `[A, B]`. A frame is on screen from its timestamp to the next one's. |
| `--frames A..B` (`frames`) | Display positions `[A, B)`, as `retina inspect --frame` numbers them. |
| `--action NAME` (`action`), `--occurrence K` (`occurrence`) | Each marker named `NAME` and each input whose target is `NAME`, or the K-th of them. The window runs from the action's earliest placed media time plus the first offset of `--relative-ms` (`window_ms_relative_to_action`, default `-250..500`) to its latest plus the second offset. The alignment's bounds widen it. Its anchor is the frame on screen at the estimate. |
| `--animation NAME` (`animation`), `--instance RUN` (`instance`) | Each run of the animation, or the one with that run id. `--instance 1` is the number 1, and `--instance '"1"'` is the string. The window runs from the start's earliest time to the end's latest, widened by `--relative-ms` (default `0..0`). A run without an end, or whose end is not placed, runs to the end of the recording. A run without a start begins with it. The moment's `notes` say which. |
| `--object OBJ` (`object`) | The runs whose target is `OBJ`, cropped to the region that declares it. With `--action` or `--window`, it only chooses that region. |
| none | The whole recording. |

An action or a run that cannot be placed is listed as `unplaced` with the reason. It gets no frames and no image. Time and frame queries need no trace. An action or animation query on a session without a trace, or on a video, is refused (exit status 2).

`--region ID` crops to a region of the index (its tracked boxes over the moment, or its box), and `--region [NAME=]X,Y,W,H` to a box in media pixels. A region the index did not track has no region events: its coverage says so. `--critical A..B` (`critical_s`, repeatable) protects every frame of a window. Those frames are chosen before anything else.

### Choosing evidence

Candidates are ranked in a fixed order. The same index and query always give the same images and report, apart from the costs.

1. Every frame of each critical window, taken in turn from each window.
2. The overview: the whole picture, scaled to 320 px on its longer side, at the first moment's anchor.
3. A reserve for transitions that raised no alert: the first changed frame of each (or its first frame inside the moment). A third of the images left after steps 1 and 2 is reserved, at least one, when two or more are left.
4. The alerts that overlap a moment (with a region chosen, its own and the global ones): candidate region events, then candidate global events (a timing gap of `motion track` among them), then the gaps and attributed holds of `motion cadence`, then undetermined entries, then possible and ambiguous timing gaps. Each alert gets its first frame inside the moment's window, then the frame before it, then the frame after, in passes over all of them; a frame outside the window is not taken, so that a `--frames` or `--window` query spends its budget inside it.
5. Ordered consecutive crops around each moment's anchor: the anchor, then +1, -1, +2, -2 and so on, taken in turn from each moment.
6. The rest of the reserve (the frame before each unalerted transition).

`--include` (`include`) keeps part of this: `scene_overview` (step 2), `critical_transitions` and `ordered_crops` (steps 3, 4 and 6; `ordered_crops` also step 5), and `timing_gaps` (timing gap alerts). The default is all four. A candidate chosen twice (the same frame and the same crop) is one image with all its reasons.

A crop is in media pixels, as `motion regions` counts them: the decoded picture as displayed, from the top-left corner. With a region, the crop is the union of the region's observed boxes over the moment, or its box when it was not tracked. Without one, it is the union of the changed boxes over the moment, or the whole picture when nothing changed or the change covers most of it. Every crop is padded by a quarter of its longer side, and at least 16 px, then clipped to the picture. An alert's own box is used for a region event when no region is chosen. Images are PNG at the original resolution, except the overview.

### Budgets

An image is written only when it fits both limits: `--max-images` (`budget.max_images`, default 6, at most 64) and the bytes left of `--max-bytes` (`budget.max_bytes`, default 2,000,000), measured on its encoded PNG. Candidates are accepted in rank order. One that does not fit is skipped, and a smaller one after it may still fit. A budget of 0 images, or fewer bytes than the smallest PNG (67), writes no image. A budget equal to an image's size admits it. Critical windows larger than the budget are cut like everything else, and their frames left out are listed. The report counts what is on disk again after publishing, and fails rather than report a different number.

`evidence.json` is metadata. It holds the report without `metadata`, `output` and `cost`. Its size is given in `metadata.bytes` and is not part of `--max-bytes`.

### The report

| Key | What it holds |
| --- | --- |
| `index` | `file`, `status` (`fresh` or `rebuilt`), size, format, algorithm, settings and coverage. With `--reindex`, the previous status and the build's summary and cost. |
| `media` | Size, frames, time base, first timestamp, end and median interval. |
| `query` | The choices as understood, with the critical windows in frames. |
| `moments` | Per moment: `kind`, `key`, `placement` (with the engine time, the media estimate and bounds, or why it is unplaced), `status`, `frames`, `pts_s`, `window_s`, `anchor` and `coverage`. |
| `evidence` | Per image, in display order: `file`, `pos`, `pts` (stored ticks), `pts_s`, `kind` (`crop` or `overview`), `crop` (`[x, y, w, h]` in media pixels), `crop_basis`, `size`, `scale`, `class` (`critical_window`, `overview`, `unalerted_transition`, `alert`, `timing_gap`, `ordered`), `rank`, `reasons`, `moments`, `alerts`, `transition` and `bytes`. |
| `sequences` | Crops of one framing in display order. Each step between two images gives the frames not shown and whether a timing gap of the media lies between them, so that a strip never hides a dropped frame. |
| `budget`, `omitted`, `omitted_total`, `omitted_by_reason`, `candidates_total`, `candidates_listed`, `critical_frames_total` | The limits, the images and bytes written, the reserve, and the candidates not written with their rank and reason: `max_images`, `max_bytes` (with `bytes` when it fits the limit, or `bytes_at_least` when its encoding was stopped at the limit) or `not_attempted` (ranked below the encoded candidates). `candidates_total` counts every distinct candidate of the request; those past the listed ones are counted in `omitted_total` and `omitted_by_reason` with the reason the budget's final state gives them, so `omitted_total` plus the images written always equals `candidates_total`. |
| `next_window` | The highest-ranked evidence left out, widened only by the other leading omissions within 8 frames of it: one contiguous stretch. When nothing was left out, the next transition after the moments. |
| `coverage` (per moment) | Frames in the window and frames shown, images, quiet frames, transitions (and those without alerts) and alerts in the window with those shown, timing gaps and holds, whether the alert lists are complete there, and the region's status. An alert or a transition is shown when an image lies inside it and inside the window. The frame before a transition counts for it. `alert_lists` says, for `motion track` and `motion cadence`: `complete`; `not_analysed` when the stage did not run or the window lies wholly past the frames it analysed; or `partial`, with every reason that applies (frames past the analysed range, and a list the stage cut). |
| `tokens` | `measured: false`. Model tokens are never estimated here. They are measured apart, from a real request (RM-12). |
| `cost` | Seconds per stage: `input_validation` (finding and opening the files), `hashing` (reading them for their SHA-256), `index_read`, `decode`, `encode`, `second_pass` (accepted images encoded again), `detector` (always 0) and `write`. Also the media bytes hashed, the index bytes read, `decoded_samples` (the samples the decoder's plan reads for the frames encoded, each from the key picture before it, both passes), `frames_delivered`, `images_encoded_again`, `encoded_bytes_kept` (the most encoded PNG bytes held in memory at once, over both passes), `encoded_bytes` (`cache_limit`, `cache_peak` for the cache of finished images, `image_peak` for the largest image in progress, and `live_peak`, their largest sum, equal to `encoded_bytes_kept`), `frames_total`, and the process's CPU time and peak resident memory (`max_rss_kib`, which also counts the decoder and everything else). |
| `metadata`, `output` | The size of `evidence.json`, and the images and bytes counted on disk. |

### What it cannot establish

- The index holds what the earlier stages measured. A defect they did not detect has no alert. Its frames are still shown when they fall in a moment, an unalerted transition or the ordered crops, but nothing marks them.
- A query never runs a detector. A region given only at query time has no events. Rebuild the index with `--target` for them.
- Engine times are never mapped without two consistent anchors. The bounds of a placed action widen its window, they are not removed.
- Coverage counts frames, transitions and alerts against the window. It does not say that what was not shown is clean.
- Model tokens are not measured here.

### Exit status

| Status | `motion index` | `motion query` |
| --- | --- | --- |
| 0 | Indexed, or a fresh index reused. | Evidence written. A moment may be unplaced. |
| 1 | The input could not be read or decoded, an image sequence, the lock is held or cannot be made, a source changed or was replaced while it was read, something appeared at or changed the index path during the run, or the write failed. | The input could not be read or decoded, the decoder's timeline or picture size differs from the index, a source changed while it was read, or the publication failed (nothing is left at `--out`). |
| 2 | Bad arguments, including an `--index` that is a link, a directory, an input, the request, inside `--out` or an evidence directory, or an existing file that is not a Retina index. | Bad arguments, including an existing `--out`, a request path that leaves its directory, an action or animation query without a trace, and (with `--reindex`) an index path a rebuild may not replace. |
| 3 | The session is invalid. Nothing is indexed. | (from `--reindex`) the session is invalid. |
| 4 | | The index is missing, partial, corrupt, incompatible or stale. |

The synthetic controls, their separate truth, the matching rules, the acceptance criteria and a measurement of index and query costs are in [bench/motion/rm05](../bench/motion/rm05/README.md).

## Comparing runs and reviewing a recording (`motion review`, `motion compare`)

Development preview of Retina Motion RM-06. No release includes it. Both commands read the RM-05 index (built or rebuilt on demand, under its lock) and the declared information of the session. They decode nothing except the frames of the evidence images. The command lines, JSON schemas, field semantics, exit statuses, mixed-outcome precedence and compatibility rules are in [motion-contract.md](motion-contract.md). The synthetic controls, labels, matching rules, acceptance criteria and measurements are in [bench/motion/rm06](../bench/motion/rm06/README.md).

### What they cannot establish

- A `fixed` item needs the defect in the before recording and an independent corroboration in the region's own path of the after recording being clean, with a covered window, no capture gap near it, a visible tracked region and a usable alignment. Anything less is `insufficient_evidence`.
- A missing event, a unit one side lacks, a window the recording does not cover, a capture gap, a weak alignment and a pair of different viewport, scale or capture mode are never a fix and never a regression.
- Positions are region centres, not outlines. Detector classes without an independent path check are never settled as fixed or new.
- Elapsed time differences are information, not a verdict.
- At most 500 units per recording and 64 items per pair are compared; more is reported as a warning that withholds success (exit 11), never as a success. Events (region or whole-picture) outside every unit window are counted in a warning of the same kind.
- Poor alignment, an incomplete window or incomplete event lists on either recording block a fix and a regression in that pair, whichever recording shows the defect.
- One image and byte budget covers all the evidence of a run; what did not get images is listed.
- A pair can be `fixed` while another item of it is `unchanged`. A tool that verifies a correction must read every item.
- Locking was tested on Linux only.
