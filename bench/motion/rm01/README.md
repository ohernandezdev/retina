# RM-01 baseline

This frozen baseline is for [Retina Motion RM-01](../../../docs/retina-motion.md#rm-01--define-a-session-and-a-baseline). It includes synthetic `motion/0.1` sessions, their labels, what the development preview of `retina motion validate` reports, and what the pinned Retina 0.8.2 release observes on the same videos. Later milestones measure progress against it.

Everything is generated from code: `retina gen --scenario motion-rm01 --seed 1`. No recording, trace or picture comes from a real application. The sessions do not reference their labels, and the validator never reads them.

## Files

- `baseline-v0.8.2.json` contains:
  - the SHA-256 of every generated file;
  - the labels;
  - a summary of the validator report for each case;
  - the raw output of the pinned 0.8.2 binary for each video.
- `../../../scripts/motion_baseline.py` writes or checks the baseline file.
- The synthetic sessions are written to a work directory, not committed. Their format is [docs/motion-session.md](../../../docs/motion-session.md).

## Commands

The pinned binary is the official `retina-x86_64-unknown-linux-gnu` binary from the v0.8.2 release. Its SHA-256 is `bdd0b3f8a25451f1bfb620a7ebc3de22f7b5a6b73b8044e08b7d6a69cd0f52bf`. The script refuses a binary whose `--version` is not `retina 0.8.2`.

```sh
cargo build -p retina
python3 scripts/motion_baseline.py --retina target/debug/retina --pinned /path/to/retina-0.8.2/retina \
    --work /path/to/new-empty-dir --check
cargo test -p retina --test motion
```

`--write` replaces `baseline-v0.8.2.json`. Use it only when the set or the observations are meant to change. The script runs these commands on each video:

```text
retina probe -v error -select_streams v:0 -show_entries stream=codec_name,time_base,start_time,duration,nb_frames,r_frame_rate,avg_frame_rate:packet=pts,duration -of json <clip>
retina qa <clip> --json --brief --no-audio
retina info <clip> --json
```

The fixtures are byte-identical between debug and optimised builds on x86-64 Linux, where they were frozen. Another platform's OpenH264 build may write different bytes, so `--check` reports the file hashes there. The tests do not compare hashes. They compare two generations from the same build.

## Cases and labeled time ranges

The labeled range of a run spans its start and end rows: `[start, end]` in engine frames and engine seconds. In the fixed-step cases, the generator writes one 30 Hz video frame per engine frame, so media time equals engine time. Every case is a clean control. None contains an injected defect. A deliberate interruption is intended behavior.

| Case | Clock and media | Labeled runs (engine frames, seconds) | Coverage |
| --- | --- | --- | --- |
| `bare` | Video only, 24 frames at 30 fps | None | Unknown: no trace |
| `clean-a`, `clean-b` | Byte-identical fixed-step 1/30 s replays; 30 frames | `card.open` 1: completed, 4–13, 0.133333–0.433333 s<br>`card.close` `close-1`: completed, 20–26, 0.666667–0.866667 s | Complete; `toast.show` never triggered |
| `interrupt` | Fixed step 1/30 s, 30 frames | `card.open` 1: interrupted, 4–10, 0.133333–0.333333 s<br>`card.close` 2: completed, 10–16, 0.333333–0.533333 s<br>In frame 10, the end row precedes the start row. | Complete; `toast.show` never triggered |
| `repeat-overlap` | Fixed step 1/30 s, 30 frames, no catalog | `toast.show` 9: start unseen, end at 0<br>`t1`: completed, 2–12, 0.066667–0.4 s<br>`t2`: completed, 6–16, 0.2–0.533333 s; overlaps `t1`<br>3: completed, 18–22, 0.6–0.733333 s<br>4: incomplete, starts at 26, 0.866667 s | Unknown: no catalog |
| `vfr-offset` | Live monotonic clock; 24-frame video at 1/90000 that starts at 0.25 s, with 1/60, 1/30 and 0.1 s spacing | `menu.slide` 1: completed, engine frames 5003–5021, engine time 1234.55–1234.85 s, generated media time 0.3–0.6 s<br>One anchor has ±8.5 ms uncertainty. | Unknown: `frames` not declared |
| `no-anchors` | Live monotonic clock; 20 frames at 30 fps; trace rows have `t` but no `f` | `list.scroll` `s1`: completed, 10.2–10.5 s engine time; media time unknown | Unknown |
| `gaps` | Fixed step 1/24 s; image sequence with output 6 missing | `dot.move` 1: completed, 1–10, 0.041667–0.416667 s<br>The trace marks a gap at frames 4–5. Frame 9 has no rows. | Unknown: the trace is incomplete; `dot.fade` was not observed |

The labeled 100 ms recorder gap in `vfr-offset` is between presented frames 7 and 8, from 0.383333 to 0.483333 s. RM-01 does not judge gaps.

There are also 20 invalid sessions, one per fault:

- malformed JSON;
- wrong schema;
- missing step;
- live clock in fixed mode;
- step with a live clock;
- damaged trace line;
- order going back;
- alpha 1.5;
- duplicate run start;
- anchor without uncertainty;
- label in the trace;
- label in the manifest;
- absolute path;
- `..`;
- URL;
- symbolic link leaving the session (Unix only);
- missing file;
- directory as media;
- denied capture permission;
- file that is not a video.

Each one exits with status 3 and reports the labeled error code.

## What Retina 0.8.2 observes

These are raw observations from the pinned release, which has no motion session support. They are recorded as a reference for later milestones, not as verdicts.

| Case | 0.8.2 `qa --brief` | 0.8.2 `probe` / `info` | Compared with the labels |
| --- | --- | --- | --- |
| `bare` | PASS, no repeats | 1/30000, start 0, 24 frames | — |
| `clean-a`, `clean-b` | PASS; 4 repeat runs: frames [1,5), [14,16), [17,21), [27,30) | 1/30000, 30 frames | The repeats are authored holds before, between and after the runs. 0.8.2 cannot tell a hold from a stall. |
| `interrupt` | PASS; 1 repeat run [1,5) | 1/30000, 30 frames | 0.8.2 does not report the interruption. Neither result is wrong: nothing in a bare video says it was intended. |
| `repeat-overlap` | WARN `flash` 0.533–0.6 s | 1/30000, 30 frames | False alarm on a clean control. The toast is hidden for two frames between runs `t2` and 3. |
| `vfr-offset` | PASS, no repeats | 1/90000, `start_time` 0.25, `r_frame_rate` 60/1, `avg_frame_rate` 480/11; `info` gives 43.636 fps and 0.55 s from the first frame | The 100 ms recorder gap at 0.383333–0.483333 s is not reported. |
| `no-anchors` | PASS | 1/30000, 20 frames | — |
| `gaps` | Not run: an image sequence | — | — |

The packet `pts` values printed by 0.8.2 `probe` match the `pts` values in `retina motion validate --timeline` for every frame of these MP4 cases. `cargo test --test motion` checks the same agreement with the build's own probe, for MP4 and for Matroska at the usual 1 ms TimestampScale. At other scales `retina probe` prints Matroska in 1/1000 while `motion validate` and ffprobe keep the file's ticks; see [Media timestamps](../../../docs/motion-session.md#media-timestamps).

The baseline was refrozen once after the first review. The only change is `cases.invalid-label-trace.motion_validate.trace.rows`, from 1 to 0: a trace row carrying a label is now rejected whole and counted in `bad_rows` instead of being read. The labels, the expected error code and every 0.8.2 observation are unchanged.

## Limitations

- The sessions are small synthetic scenes at 64x48 pixels with simple rectangles. They exercise the format and the timing ingestion, not a detector.
- Media time for the fixed-step cases comes from the generator, not from a measurement. RM-01 does not map engine frames to video positions. The anchor case states a generated offset with no drift.
- The 0.8.2 observations come from one platform and one binary.
- A held-out evaluation set is not part of this baseline. It must stay separate from anything used for tuning, as required by [RM-12](../../../docs/retina-motion.md#rm-12--run-a-blind-comparison).
- Private pilot captures are validated locally and are not part of this baseline. No file derived from them is committed.
