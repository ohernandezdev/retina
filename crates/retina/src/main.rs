//! `retina` command-line interface.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use retina::fast::Content;
use retina::profile::Profile;
use retina::{gen, product};
use std::path::PathBuf;

const ABOUT: &str =
    "FFmpeg's command line for AI agents, without FFmpeg: `retina -i in.mp4 ... out.mp4` as ffmpeg, `retina probe ...` as ffprobe (--help for more).";

const LONG_ABOUT: &str = "FFmpeg's command line for AI agents: ffmpeg and ffprobe options, filters and log lines in
one binary that does not link, load or call FFmpeg.

Write the FFmpeg command you know, with `retina` for `ffmpeg` and `retina probe` for `ffprobe`:
  retina -i in.mp4 -vf scale=1280:-2 -c:v libx264 -crf 23 out.mp4
  retina -ss 12 -i in.webm -frames:v 1 frame.png
  retina -i in.mp4 -vf \"fps=1,scale=320:-2,tile=4x4\" -frames:v 1 sheet.png
  retina -i in.mp4 -vn -af loudnorm=I=-16:TP=-1.5 speech.wav
  retina probe -v error -show_entries format=duration -of csv=p=0 in.mp4
Linked or copied as `ffmpeg` and `ffprobe`, the binary answers to those names.

What this build has: `retina -filters`, `-encoders`, `-formats`, `-muxers`, `-demuxers`,
`retina -h filter=NAME` (or encoder=NAME). An unknown FFmpeg option or filter is named
and stops the command with exit status 69. Some unsupported values return 1 instead.
Options without effect on the file (-probesize, -thread_queue_size)
are accepted; those that steer an encoder Retina does not have (x264's -tune) are accepted
with one warning line. The full list: docs/REFERENCE.md.

Reads MP4, MOV, M4V, WebM, MKV, NUT (probe only), WAV, MP3, FLAC and Ogg files, PNG and JPEG images and
raw video: H.264, HEVC, VP8, VP9 and AV1 video (8 to 12 bit); AAC, MP3, Opus, Vorbis, FLAC,
ALAC and PCM audio. Writes H.264 (OpenH264, not x264) in MP4 and MKV, VP8 and VP9
in WebM and MKV (not in Windows or cross-compiled builds), AAC, Opus, FLAC and PCM audio, PNG, JPEG,
GIF and WebP images. The default -hwaccel auto selects the CPU or GPU (NVDEC, VA-API,
VideoToolbox) by codec, thread count and estimated work.

The commands below are Retina's own tools for agents (from Retina 0.7): keyframes and crops of
what changed (analyze), contact sheets, audio measurements, render QA and simple edits.
Exit status for them: 0 success, 1 the run failed, 2 the arguments were wrong, 3 `qa` found a
FAIL. With --json a failure is also printed on stdout as {\"error\": \"...\"}.";

const ANALYZE_HELP: &str = "Output, in <OUT>:
  manifest.json   events (exact ms, bounding box, kind), images (file name, kind, event,
                  tokens), stutters and their uncapped stutter_totals, token estimate.
                  Full scans report subject geometry changes in visual_discontinuities
                  and other localized cuts or blends in localized_transitions.
                  Printed to stdout with --json.
                  Image files are in the directory the manifest names as out_dir.
  sheet_NN_<kind>.png           overview with times burned in: shots, slides, timeline,
                                states or transcript (open first; listed in read_first)
  NNN_crop_e<id>_<t>ms.png      changed regions at native resolution
  NNN_keyframe_<t>ms.png        a whole frame, when an event needs its context

Use one --out directory per video and per run: a new run removes the images of the
previous one in the same directory.

--repeat-details (every frame: --scan full, or auto on a video read in full) adds
repeat_details to the manifest and the brief: exact adjacent copies of the decoded samples,
exact recurrences (--repeat-search-window <frames>), near-identical changes and possible
stutter (the heuristic behind stutters), apart, with frame ranges and uncapped totals. The
selection of images does not change. docs/repeat-details.md.

Profiles (--profile):
  auto       measure the video and choose one of the four below (default)
  ui         screen recordings, app and browser captures
  talk       presentations: one tile per slide or shot after it settled, the opening
             and its title first
  gameplay   game capture: larger margins around changes, more context frames
  general    anything else

Examples:
  retina analyze gameplay.mp4 --out out --json --brief
  retina analyze screen.mp4 --out final --json --brief --final-state
  retina analyze e2e-run.webm --out out --profile ui --budget-tokens 8000
  retina analyze flythrough.mp4 --out out --motion
  retina analyze render.mp4 --out out --scan full --json --brief --repeat-details";

const SHEET_HELP: &str = "One image instead of many: the tiles are evenly spaced in time over the window, left to
right, top to bottom.

Examples:
  retina sheet trailer.mp4 --out overview.png --json
  retina sheet capture.mp4 --window 2.3..2.6 --crop 1100,560,320,260 --max-tiles 16 --out popin.png
  retina sheet demo.mp4 --window 30..60 --cols 2 --rows 2 --out late.png";

const AUDIO_HELP: &str = "Output: codec, sample_rate, channels, duration_s, rms_db, peak_db, silent_pct, is_muted,
clipping_count, silences [[start_s, end_s]], active_segments [[start_s, end_s]], peaks
[{t_s, db}]. With --wav, a 16-bit PCM WAV file (decoded natively, no FFmpeg).

Examples:
  retina audio video.mp4 --json
  retina audio video.mp4 --wav speech.wav --rate 16000 --mono      ready for Whisper
  retina audio narration.wav --silence-db -45 --min-silence 0.5 --json";

const QA_HELP: &str = "Checks, each reported with start_s and end_s:
  black_gap / black_start / black_end / all_black   unexpected black (fail if >= 3 s mid-video)
  freeze / judder                                   repeated frames while the picture moves
  visual_discontinuity                             a subject changes size or position through a cut or blend
  flash                                             a one- or two-frame glitch unlike its neighbours
  no_audio / muted_audio / audio_clipping / audio_gap
  duration_mismatch                                 audio and video lengths differ (fail if >= 1 s)
  audio_offset                                      the audio track starts > 40 ms before or after the first frame
  decode_error                                      frames that do not decode

With --json --brief, repeat_frames contains [first,end) pairs, optionally followed by
a stride for a regular sequence of single repeats. Frames start at zero. repeat_s gives
the corresponding time spans in seconds. For a stride, divide each frame ID by fps.
black and freeze contain [first,end,start_s,end_s]. All ends are exclusive.
repeat_runs and repeated_frames give the totals. A judder warning requires at least five
repeat runs shorter than 0.5 s, accounting for at least 3% of active frame intervals.

--repeat-details adds repeat_details, which keeps apart: exact adjacent copies (the decoded
samples equal byte for byte, alpha and bit depth included), exact recurrences (a picture that
returns; with --repeat-search-window <frames>), near-identical changes (proven unequal, motion
score <= 0.10) and possible stutter (the heuristic behind repeat_frames). Each has
[first,end) frame ranges, uncapped totals and the first 20 events; --repeat-events <file>
writes every event as NDJSON when the command succeeds (a file it reads or writes is
refused, exit 2). Pairs it cannot settle are counted as unknown. It decodes on
the CPU. The other keys, verdicts and exit status are unchanged. docs/repeat-details.md.

Exit status: 0 PASS or WARN, 3 FAIL, 1 the check could not run, 2 bad arguments.

Examples:
  retina qa render.mp4 --json --brief
  retina qa screencast.mp4 --no-audio
  retina qa final.mp4 --require-audio && upload final.mp4
  retina qa render.mp4 --json --brief --repeat-details --repeat-search-window 120";

const TRIM_HELP: &str = "Video packets are copied where possible. An H.264 cut needing hidden references
re-encodes only the pictures outside its whole GOPs (video_mode: smart). The audio starts on
the sample and ends on it (edit lengths are counted in 1/720000 s: 15 to a 48 kHz sample).
--audio auto copies the source track when the cut keeps all of it and otherwise writes the cut's
samples as FLAC, lossless for the decoded samples (audio_mode: copied or flac); --audio opus and
--audio pcm on request.
--snap-keyframe starts on that key frame instead, for players without edit lists.

The cut holds the frames that start at or after --start and before --end. A time within
half a millisecond of a frame's start means that frame, so the start_s and end_s that
`analyze` and `inspect` print cut exactly the frames they describe. Frame numbers
(--start-frame, --end-frame; the end is excluded) are exact at any frame spacing.

Examples:
  retina trim talk.mp4 --start 12.5 --end 47 -o part.mp4 --json
  retina trim run.mp4 --start-frame 827 --end-frame 829 -o flash.mp4     an event's frame_range
  retina clip run.mp4 --end 10 -o first10s.mp4";

const CONCAT_HELP: &str = "Clips must share codec, size, pixel aspect ratio and orientation. Match them with
`retina convert`. H.264 clips with different parameter sets are copied into one avc3 track;
H.264 clips with hidden pictures re-encode the video (video_mode: reencoded).

The sound of every clip (silence for clips without audio) is decoded onto one sample timeline
and written once as FLAC, lossless for that timeline (resampling to a common rate and downmixing
come first), which Chromium and Firefox play: about 6 MB a minute for stereo speech and music.
--audio opus writes 48 kHz Opus (small, lossy); --audio pcm writes 48 kHz 16-bit PCM
(11.5 MB a minute, not played by Firefox).

The JSON field `audio_mode` is `flac`, `opus`, `pcm` or `none` (no audio in the video spans).
Check `notes` for details. If a codec failure prevents audio preservation, concat stops with
an error. To intentionally drop audio, run `retina mux --strip-audio` on the affected inputs
first.

Example:
  retina concat intro.mp4 scene1.mp4 outro.mp4 -o final.mp4 --json";

const MUX_HELP: &str = "The video is copied. The audio is cut to the length of the video: an MP4/M4A/MOV track that
fits whole is copied (PCM and ALAC excepted), anything else (WAV, MP3, FLAC, OGG, a longer
track) is written as FLAC (lossless for the decoded samples; 32-bit and float PCM rounded to
24 bits), every sample of a file that fits kept. An MP3's encoder
delay and padding (LAME tag) are removed first. --audio-mode opus or pcm on request (48 kHz).

Examples:
  retina mux render.mp4 --audio narration.wav -o final.mp4 --json
  retina mux capture.mp4 --strip-audio -o silent.mp4";

const CONVERT_HELP: &str = "Examples:
  retina convert demo.mp4 --width 1280 -o demo720.mp4
  retina convert demo.mp4 --fps 30 --speed 2 -o fast.mp4
  retina convert demo.mp4 --width 480 --fps 12 -o demo.gif
  retina convert demo.mp4 -o demo.webp";

const BURN_HELP: &str = "Subtitles are drawn at the bottom, centred, white on a dark box, with the bundled DejaVu
Sans Mono font, left to right, for the time of each output frame. The font covers Latin, Greek,
Cyrillic, Armenian and Georgian; text with a character it lacks (Chinese, Japanese, Korean,
emoji, ...) or in a right-to-left script is refused before anything is written, naming the
character, its code point and its cue. The audio is copied when the source track fits the
video whole, FLAC otherwise.

Examples:
  retina burn talk.mp4 --srt talk.srt -o subtitled.mp4 --json
  retina burn demo.mp4 --watermark \"retina demo\" --position tr -o marked.mp4
  retina burn demo.mp4 --watermark logo.png --opacity 0.5 -o branded.mp4";

const INFO_HELP: &str = "Reads the index and measures the audio; no video frame is decoded. retina_budget is the
limit `analyze` starts with, worked out before the video is analyzed: --budget-tokens when
given (at least 800), otherwise 4000 tokens plus 60 per second (at most 12000), held to the
cost of one frame per second when that is less and never under 800. `analyze` raises a
default limit when the manifest text alone needs more (its notes say so, and
tokens.budget_effective is the limit it used); with a --budget-tokens that is too small it
stops and names the budget to ask for. retina_budget_basis says which of these applies.

Examples:
  retina info video.mp4 --json
  retina info video.mp4 --cost-model fixed --budget-tokens 8000";

const INSPECT_HELP: &str = "Output, in <OUT>: inspect_f<frame>_<t>ms.png and inspect.json (printed with --json).
Each image reports its difference to the previous one, so repeated frames are visible.

A time that Retina printed (t_s, start_s) selects the frame it was printed for: a time
within half a millisecond of a frame's start means that frame. Frame numbers (--frame,
--frames <first>..<end>, the end excluded) are exact at any frame spacing. --window
<start>..<end> is half-open too: it stops before the frame that starts at <end>, so the
window one command prints is the same frames in `sheet` and `trim`.

With --stats-only, --repeat-details adds repeat_details, which keeps apart: exact adjacent copies (the decoded
samples equal byte for byte, alpha and bit depth included), exact recurrences (a picture that
returns; with --repeat-search-window <frames>), near-identical changes (proven unequal, motion
score <= 0.10) and possible stutter (the heuristic behind repeats). Each has
[first,end) frame ranges, uncapped totals and the first 20 events; --repeat-events <file>
writes every event as NDJSON when the command succeeds (a file it reads or writes is
refused, exit 2). Pairs it cannot settle are counted as unknown. It reads from the first frame to 12 frames past the window (the heuristic's
context) and reports the window's pairs, including the one into its first frame; it decodes on
the CPU. The other keys, verdicts and exit status are unchanged. docs/repeat-details.md.

Examples:
  retina inspect video.mp4 --at 12.4 --out zoom --json
  retina inspect video.mp4 --at 12.4 --crop 800,400,320,160 --scale 2 --out zoom
  retina inspect video.mp4 --frame 744 --crop 800,400,320,160 --out zoom
  retina inspect video.mp4 --window 12.2..12.6 --crop 800,400,320,160 --out zoom --json
  retina inspect video.mp4 --frames 732..756 --stats-only --json
  retina inspect video.mp4 --frames 732..756 --stats-only --repeat-details --json";

const MOTION_HELP: &str = "Retina Motion (format motion/0.1), a development preview of milestones RM-01 to RM-06 of
docs/retina-motion.md. Not part of a release: the format and the output may change.
  validate   read a session (or a video) and report what it establishes (RM-01)
  cadence    timing and recording quality: gaps, holds, alignment, causes (RM-02)
  overhead   capture overhead from matched runs (RM-02)
  regions    global motion and the motion of chosen regions, from pixels (RM-03)
  track      region tracks and candidate discontinuities: jumps, flashes, gaps, cuts (RM-04)
  index      analyse a session (or a video) once into a local, versioned index (RM-05)
  query      evidence for chosen moments within an image and byte budget, from the index (RM-05)
  review     ranked findings and an ordered frame strip for one recording (RM-06)
  compare    a before/after comparison with exit status 10 for a regression (RM-06)
  contract   the versioned command line and JSON interface, for a consumer (RM-06)

The format and the reports: docs/motion-session.md.";

const MOTION_REVIEW_HELP: &str = "Reads a session (or a video on its own), builds or reuses its local index (as `motion index`)
and lists what it found, ranked: severity (high, medium, low), then motion before recording faults,
then confidence, then time. Each finding has its animation (only when one run explains it), object,
interval (frames and presentation times), expected, observed, confidence and uncertainty,
alternatives, and an ordered frame strip: the real positions and times of the frames around it, and,
with --out, the images (`motion query` writes them) with their crops, bytes and what was omitted.
The review also reports the recording's viewport, scale, mode, capture and anchors, and the
animation coverage: declared, seen, interrupted and never triggered (unknown without a catalog and
a complete trace). No finding is not a clean bill: coverage and the detectors' limits apply.

--out DIR is new (anything there is refused, exit 2): review.json and evidence/F1/... are published
only when complete. --top, --max-images, --max-bytes bound the images (RM-05's ceilings apply).
Exit status: 0 reviewed, 1 unreadable input, 2 bad arguments, 3 invalid session.
docs/motion-contract.md, docs/motion-session.md (RM-06).
  retina gen --scenario motion-rm06 --seed 1 --out rm06
  retina motion review rm06/recordings/r03 --json
  retina motion review rm06/recordings/r03 --out review-r03 --max-images 8 --json";

const MOTION_COMPARE_HELP: &str = "Compares a before and an after recording of the same flow. Units (markers, inputs, animation runs)
are matched by kind, name and occurrence, only when both recordings have the same number of
instances, and runs only when their typed ids are equal; nothing is matched by guessing. Time is
each recording's own presentation timeline, relative to the unit's placed time: an engine clock
offset or a variable frame rate changes nothing. Reports differences of size, viewport, scale,
mode, capture, anchors, initial state and coverage; per unit the elapsed time, each shared region's
path (local geometry, and continuity apart) and the events of both recordings.

Outcomes per item and unit: fixed, unchanged, new_regression, insufficient_evidence (a window not
recorded, a capture gap, an unobserved region, partial lists, a missing event, no independent
check), incomparable (different size, viewport, scale, mode, capture, instance counts or run ids).
Overall: regression > insufficient_evidence > incomparable > fixed > unchanged.
Exit status: 0 fixed or unchanged, 10 a confirmed regression, 11 insufficient evidence,
12 incomparable, 1 unreadable input, 2 bad arguments, 3 invalid session.
--out DIR (new) writes compare.json and the before and after evidence strips.
docs/motion-contract.md (RM-06).
  retina gen --scenario motion-rm06 --seed 1 --out rm06
  retina motion compare rm06/recordings/r03 rm06/recordings/r01 --json
  retina motion compare rm06/recordings/r01 rm06/recordings/r03 --out cmp --json
  retina motion contract --json";

const MOTION_VALIDATE_HELP: &str = "Reads a session: session.json (or its directory), the media it names and its optional
events.jsonl, or a video on its own. Reports, without changing any file:
  media      the presentation timestamps as stored, in the media's own time base (the MP4
             timescale; the Matroska/WebM TimestampScale): first and last times, frame
             spacing (constant when it varies by at most one tick); --timeline lists every
             presented frame
  clock      simulation (fixed step) or a live clock, and where that was said
  trace      rows, engine frames, marked and unmarked gaps, whether it is complete
  animations runs per (id, run): completed, interrupted, ended, incomplete, start_unseen,
             each with how many runs of it were open when it started; declared,
             observed and never triggered
  inputs     press, release (up, tap or cancel) and consumption, each with its frame
  objects    per object: samples, and what a frame without a sample means
  alignment  not performed: what the anchors would allow
  claims     what this capture cannot establish (performance from a fixed step, causality)
Never triggered, complete coverage and inactivity are inferred only from a complete trace
(no rejected row, no gap) of a valid session; otherwise they are unknown. Engine frame ids
(f) are never video positions (pos). Missing values stay null. Evaluation labels (expected,
ground_truth, injected, ...) are refused at any depth and never printed. Long lists are cut
at 10,000 entries with their totals.

File references in the manifest are relative paths inside the session directory: absolute
paths, `..`, URLs and symbolic links leading out are refused. Nothing is downloaded or run.
--media pairs a video with a manifest that names none, without editing the manifest.

Exit status: 0 valid (warnings allowed), 3 invalid (see errors), 1 the input could not be
read, 2 bad arguments. With --json a failure is printed as {\"error\": ...}.

Examples:
  retina motion validate capture/session.json --json
  retina motion validate capture/ --media capture/recording.mp4 --json
  retina motion validate recording.mp4 --timeline --json";

const MOTION_OVERHEAD_HELP: &str = "Compares runs of one workload recorded without capture (--without) and with it (--with),
paired in the order given, on their render_frame telemetry: frame interval median and p95, and
the render rows' own value (frame work) when present. Reports with minus without per pair,
with the median, min and max over the pairs.

status: measured; mismatch (the runs differ by more than the recording: mode, clock, build,
viewport, animations, run count, render unit, target_rate, or both durations and frame
counts beyond 20 %); insufficient_evidence (an invalid session, no target_rate, no
render_frame channel, fewer than 31 render rows); not_applicable (a
fixed simulation step measures no realtime overhead).

Examples:
  retina gen --scenario motion-rm02 --seed 1 --out rm02
  retina motion overhead --without rm02/overhead-without --with rm02/overhead-with --json";

const MOTION_CADENCE_HELP: &str = "Reads a session (or a video on its own) like `motion validate`, decodes its video once,
and reports, apart:
  observations  the stored timestamps in their own ticks: spacing, whether one constant rate
                explains them within the tick quantization, the expected frame period of the
                recording and where it comes from (a declared step, the capture rows, a whole
                multiple of the render rows that the media's median interval confirms, the
                container when a constant rate confirms it), the render cadence apart (a recorder may keep one frame in k),
                timing gaps counted against the recording's period (an interval the
                quantization can explain is only a possible gap; against an unconfirmed
                container period only ambiguous counts), and holds (exact copies of
                the decoded samples) and pauses
  repeat_details  exact copies, near-identical changes and the stutter heuristic, as in
                `qa --repeat-details`
  alignment     engine time on the media from the manifest's anchors only: none, an offset
                (one moment, the intersection of its anchors; never a drift), or a fit with
                drift bounds, residuals and the time quantization; contradictory anchors are
                named or refused; the manifest's order never matters
  clock_quality drift and loss of sync (drift moving the clocks 40 ms apart, or a jump)
  capture_coverage  the engine's span on the media: uncovered head and tail, missing time
                (null, with the covered fraction, when no period lets gaps be counted)
  attribution   for each hold and timing gap: what the intent, render and capture telemetry
                say, and a cause only when they agree (intentional_hold, app_stall,
                recorder_gap), else unknown. An intended hold explains repeated pictures,
                never missing timestamps. A stop over part of an event is unknown. A video
                alone is always unknown. A fixed simulation step never establishes a
                realtime stall.
--repeat-events FILE: refused (exit 2) when it names the manifest, the trace, the video or an
image sequence's file, by any name; written only when the command succeeds and pictures were
compared (otherwise repeat_details.events_written is false, with events_why).
Telemetry roles (manifest telemetry[].role): render_frame (one row per frame the application
rendered), capture_frame (one row per frame the recorder captured), intent_motion (value 1:
motion intended from this row on, 0: a hold). Without intent rows, animation runs stand in.

Exit status: 0 valid session, 3 invalid (reported, nothing attributed), 1 unreadable input,
2 bad arguments. docs/motion-session.md, docs/retina-motion.md (RM-02).

Examples:
  retina gen --scenario motion-rm02 --seed 1 --out rm02
  retina motion cadence rm02/app-stall --json
  retina motion cadence rm02/coarse-ticks-drop/clip.mp4 --timing-only --json
  retina motion cadence capture/ --media capture/recording.webm";

const MOTION_REGIONS_HELP: &str = "Reads a session (or a video on its own) like `motion validate`, decodes its video once on the
CPU, and measures from pixels, for each pair of consecutive presented frames (pos, pos + 1):
  global      one translation and uniform scale (p -> s * p + t, media pixels) of the picture
              outside the target boxes: pan, scroll, zoom (also off-centre, with its zoom
              centre); its support, a competing motion, confidence; or unknown (low_texture,
              no_correspondence, low_support) or ambiguous (competing_motion: a second
              layer of 15 % of the points or more, parallax, a panel covering most of the
              picture; model_mismatch: rotation, shear, perspective), with reasons
  regions     each --target (and the --reference): its displacement (box centre), direction,
              velocity, scale when its evidence supports one, appearance_match, in-picture
              fraction and confidence; the global motion predicted at its centre and the
              residual (region minus predicted global) when both are measured; else
              ambiguous (partly_visible; model_mismatch: a coherent turn of 1 degree per pair
              or more) or unknown with reasons (not_visible, region_lost, low_texture,
              no_correspondence, ...)
  differential  target against reference, only when both are measured, confident and matched:
              the scale ratio when both scales are known, the displacement when nothing zooms;
              not_justified when neither is supported
A region is a box X,Y,W,H in media pixels at the first analysed frame (as `retina inspect
--crop` counts them), named NAME=X,Y,W,H, or the id of a manifest region given in bbox_px.
Manifest boxes in engine coordinates (bbox) are refused: they are never mapped to pixels. A box
follows its region's own measured motion; when the region is lost it is held, and taken up
again only when its appearance returns there.

Read the numbers with care:
  confidence   the share of matched points that follow the estimate: support, not accuracy.
               A wrong estimate can have confidence 1.0; use status and reasons.
  scale        reported only with evidence (scale_status fitted or unit_supported); a box under
               about 24 px gives scale null (unconstrained), and so do the residual and
               differential scale ratios and the segment scale. A box then follows a measured
               zoom as an explicit prior (box_scale global_prior), or else its own appearance
               (box_scale appearance): tracking estimates, never reported as the region's scale.
  appearance_match  how much of the region's appearance is found in its box: occlusion, leaving
               the picture, turning or a change of appearance all lower it; under 0.75 the
               estimate is ambiguous (partly_visible). It is not a measured visible area.
  layers       pixels alone do not tell which layer is the background: a second coherent
               motion of 15 % of the points or more makes the global motion ambiguous
               (competing_motion), however dominant the first, and it stays so while both
               layers persist; then no residual is given. A smaller still or moving layer is
               taken as foreground (a header over a scrolling page, or the strip of background
               beside a panel that covered the rest from the start). Layers under 0.2 working
               pixels apart can mix; a scale that two layers explain is never a zoom.
Pixels give motion, not its cause: no camera move is inferred. Brightness is reported apart.
Positions and timestamps stay absolute; velocities use each pair's own interval; nothing is
carried across a long interval (over 1.5 times the median).

--method: flow (pyramidal Lucas-Kanade; the default, chosen by the RM-03 comparison in
bench/motion/rm03) or block (normalized cross-correlation search, refined by a gradient step
at full resolution). Both start from a coarse
search of up to 48 working pixels. --frames FIRST..END analyses display positions [FIRST, END).
--max-side scales pictures down to that longer side (default 1920). Limits: 8 targets and one
reference, regions of 8x8 pixels at least, 2000 pairs and 200 segments listed (all counted in
the summary); memory holds two picture pyramids, a 64 MiB decoding queue and the listed report.

Exit status: 0 measured (unknowns allowed), 3 invalid session or unreadable media (nothing
measured), 1 missing or undecodable input, 2 bad arguments (a box outside the picture, an
unknown region, --frames out of range).
docs/motion-session.md, docs/retina-motion.md (RM-03).

Examples:
  retina gen --scenario motion-rm03 --seed 1 --out rm03
  retina motion regions rm03/pan --target r1 --json
  retina motion regions rm03/distinct-reference --target r1 --reference r2
  retina motion regions rm03/panel-button/clip.webm --target button=48,108,24,24
  retina motion regions rm03/pan-h264/clip.mp4 --frames 0..12 --method block --json";

const MOTION_TRACK_HELP: &str = "Reads a session (or a video on its own) like `motion validate`, decodes its video once on the
CPU, follows each region through the presented frames in order, and lists what changed:
  tracks      per region and frame: state (visible, partly_visible, hidden, outside,
              ambiguous_identity, identity_unverified, in_transition, unknown, ended), box,
              centre, appearance_match,
              velocity and acceleration from the stored timestamps; track pieces with why each
              starts (given, reacquired, continued) and ends (lost, cut, left_the_picture,
              identity_ambiguous, identity_unverified, transition, timing_gap_or_unmeasured_pair,
              relocated, unknown,
              end_of_analysis)
  events      candidates with frames [first, end), times, box, evidence and reasons:
              cut, dissolve, flash (of the picture or of one region; brighter or darker),
              position_jump and scale_jump (of the picture or of a region), transient_gap (a layer
              missing for 1 to 3 frames), disappearance, reappearance, content_change, occlusion,
              layer_lag (one region repeating another's motion later), timing_gap; fade and
              partial_blend are informational; undetermined entries say where the pixels cannot
              decide. Luma only: a change of colour alone is not seen
  trace       with a trace and two consistent anchors, within the anchors' span: the runs of a
              region's declared object each event overlaps (run, ambiguous, none, or uncertain
              when a run that cannot be placed may overlap it), declared runs checked against
              the pixels (claims: duration, curve, declared bbox_px positions), and each
              released control's return toward its state before the press (releases)
A region is a box X,Y,W,H in media pixels at the first analysed frame, NAME=X,Y,W,H, or a manifest
region id given in bbox_px (its `target` names the trace object it shows).

Read the output with care:
  measurement  an event says what the pixels show, not whether it was intended; its
               interpretations are hypotheses. A global change is never blamed on a region.
  identity     a track breaks wherever the region is not observed, at every cut and at every
               timing gap; nothing is filled in between. A region is taken up again only where
               its appearance returns at its last place, or is found once, and only once, nearby,
               and a scan of the whole picture finds nothing else that looks like it, at the loss
               and at the return. A look-alike makes it ambiguous_identity; a scan that cannot be
               made (each region's scan allowance, a saturated scan, no usable template) makes it
               identity_unverified, with the cause, and is tried again on later frames.
  trace        a trace is a declaration: without an alignment from two anchors nothing is
               associated, and claims are checked against the pixels.

--method flow (default) or block, --frames FIRST..END, --max-side as `motion regions`. Limits:
8 targets and one reference, 18000 frames per run, 2000 observations per region, 1000 events,
claims and releases listed and 16 runs per association (all counted), 200000 declared object
boxes kept, whole-picture scans within each region's allowance (it refills with the frames:
thresholds.rival_scan); memory holds two picture pyramids, a 64 MiB decoding
queue, 64 thumbnails (256 for a slow blend) and a few numbers per region and frame.

Exit status: 0 measured (unknowns allowed), 3 invalid session (nothing measured), 1 missing or
undecodable input, 2 bad arguments. docs/motion-session.md, bench/motion/rm04 (RM-04).

Examples:
  retina gen --scenario motion-rm04 --seed 1 --out rm04
  retina motion track rm04/gap-1f --target r1 --json
  retina motion track rm04/layer-delay --target r1 --target r2
  retina motion track rm04/release-return --target r1 --json
  retina motion track rm04/pos-jump/clip.webm --target card=50,70,40,40 --frames 0..40";

const MOTION_INDEX_HELP: &str = "Analyses a session (or a video on its own) once, on the CPU, and keeps what it found in a
local index file that `motion query` reads instead of decoding the video again:
  timeline    the presentation timestamps as stored (display order, the media's own ticks,
              key pictures): variable spacing, a late first frame and reordered pictures kept
  activity    per frame, how many pixels of a small luma picture changed since the frame
              before, and where; runs of changing frames are transitions
  alerts      the events of `motion track` (on the manifest's regions, or --target; on the whole
              picture's global events when no region is named) and the timing gaps and
              attributed holds of `motion cadence`, each with its frames [first, end) and box
  regions     the regions followed and their observed boxes
  trace       markers, inputs and animation runs with typed run ids (1 and \"1\" differ), placed
              on the media only through two or more consistent anchors, inside their span, with
              bounds; otherwise unplaced, with the reason
Lists the earlier stages cut (1000 events, 2000 observations per region) and frames they did
not analyse (motion track reads at most 18000) are recorded in `coverage`, never read as
nothing found.

The index is one file (default: .retina-motion-index beside session.json, or VIDEO.retina-motion-index
beside a video): a header line with the format, the body's length and SHA-256, then the body. It
is written to a temporary file beside it and renamed over the old one under an exclusive lock
(INDEX.lock, kept): readers see the old index or the new one, never a part, and a second writer
fails instead of interleaving. It records the SHA-256 of the media, the manifest and the trace,
the analysis settings (--method, --max-side, --target) and the format and algorithm versions;
any change makes it stale. A fresh index is reused unless --force is given. An existing file is
replaced only when it starts like a Retina index; anything else (and an --index that is a symbolic
link, a directory, an input, or anywhere inside an evidence directory) is refused with exit status 2 before
any lock or file is created. An existing index is replaced by an atomic swap that is undone if the
file swapped out is not the one checked; without such a swap, it is never replaced. Every stage
reads the sources from the files held open (Linux, macOS), and a source changed or replaced
while it was read fails the run. An invalid session is not indexed.

Exit status: 0 indexed (or reused), 3 invalid session, 1 unreadable input, a source changed while
read, a held lock or a failed write, 2 bad arguments or a path that may not be replaced.
docs/motion-session.md (RM-05).

Examples:
  retina gen --scenario motion-rm05 --seed 1 --out rm05
  retina motion index rm05/portfolio-run-02 --json
  retina motion index rm05/bare-vfr-reorder/clip.mp4 --index rm05/bare.index
  retina motion index rm05/quiet-gaps --target card --method block --force";

const MOTION_QUERY_HELP: &str = "Evidence for chosen moments of an indexed recording, within an image and a byte budget.
Reads the index, decodes on the CPU only the frames it shows (each from the key picture
before it), runs no detector, and writes a new directory:
  OUT/images/*.png   original-resolution crops (the overview: the whole picture scaled to
                     320 px), named eNN_fPOS_KIND.png in display order
  OUT/evidence.json  the report: each image's frame, timestamp, crop, and why it was chosen

Moments (one kind per query; each keeps its own key, so repeated or overlapping runs and actions
are never merged):
  --window A..B      media seconds: every frame on screen at some time inside [A, B]
  --frames A..B      display positions [A, B)
  --action NAME      a marker's name or an input's target, each occurrence (or --occurrence K),
                     with --relative-ms A..B around it (default -250..500), widened by the
                     alignment's bounds; unplaced without two consistent anchors
  --animation NAME   its runs (or --instance ID, typed: 1 is a number, '\"1\"' a string), from
                     start to end plus --relative-ms (default 0..0); a run without an end runs to
                     the end of the recording, and says so
  --object OBJ       the runs of a trace object, cropped to the region that declares it
  (none)             the whole recording
--region ID|X,Y,W,H crops to a region (the index's tracked boxes, or the box) and keeps its alerts.
--critical A..B (seconds, repeatable) protects every frame of a window: chosen first.

Order of choice (deterministic): critical windows, the overview, images reserved for transitions
that raised no alert (a third of what is left, at least one, when two or more images are left),
alerts (candidate region events, candidate global events, gaps and holds of motion cadence,
undetermined entries, possible timing gaps; each: its first frame, the frame before, the frame
after), ordered consecutive crops around each moment's anchor (0, +1, -1, +2, ...), the rest of
the reserve. --include limits it (default: all): scene_overview (the overview),
critical_transitions and ordered_crops (alerts and the reserve; ordered_crops also the crops
around each anchor), timing_gaps (timing-gap alerts). An image is written only when it fits both --max-images (default 6, at most 64)
and the bytes left of --max-bytes (default 2000000), measured on the encoded PNG; 0 writes none.
Everything not written is listed (`omitted`, with the reason), and `next_window` names the window
to inspect next. Coverage per moment counts the frames shown against the frames in the window,
and the transitions and alerts shown against those in it, and says whether the alert lists are
complete there. Candidates are counted exactly (candidates_total), the first 280 ranked and
listed. Each PNG is encoded only until it passes --max-bytes; at most 64 MiB of encoded images,
plus the one being encoded, are held in memory (the others are encoded again straight into their
files when written, and must equal the first encoding). evidence.json is metadata, not
counted in --max-bytes. Model tokens are never estimated: `tokens.measured` is false.

The index must be fresh: a missing, stale (another media, manifest, trace, setting or version),
partial, corrupt or incompatible index is refused with exit status 4 and the reasons, unless
--reindex rebuilds it first (the build cost is reported; only a file that starts like a Retina
index is replaced). The media is read through the descriptor that was hashed, and its picture
size, frame count and timestamps must equal the index's (exit status 1 otherwise). --method, --max-side and --target are
analysis settings: given here, they must equal the index's. A request file (--request) holds the
same choices as JSON: session (a path relative to the request file, kept inside its directory),
action, occurrence, animation, instance, object, region, window_s, frames,
window_ms_relative_to_action, critical_s, include, budget {max_images, max_bytes}, description;
a choice given in both is refused. --out must not exist; it is published by one move, only when
complete. Costs are reported by stage: input validation and hashing, index read, decode, encode,
detector (0), write.

Exit status: 0 evidence written (a moment may be unplaced), 4 the index cannot be used,
1 unreadable input or undecodable media, 2 bad arguments. docs/motion-session.md (RM-05).

Examples:
  retina gen --scenario motion-rm05 --seed 1 --out rm05
  retina motion index rm05/portfolio-run-02
  retina motion query --request rm05/request.json --out evidence --json
  retina motion query rm05/portfolio-run-02 --action reverse-scroll-1 --relative-ms -250..500 --region title --max-images 3 --max-bytes 750000 --out ev1
  retina motion query rm05/repeat-overlap --animation card.open --instance '\"1\"' --out ev2 --json
  retina motion query rm05/quiet-gaps --window 0..6.1 --max-images 4 --out ev3
  retina motion query rm05/bare-vfr-reorder/clip.mp4 --frames 40..48 --critical 1.6..1.7 --out ev4";

#[derive(Parser)]
#[command(name = "retina", version, about = ABOUT, long_about = LONG_ABOUT)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Find what changed in a video; write keyframes, native-resolution crops and manifest.json.
    #[command(after_help = ANALYZE_HELP)]
    Analyze {
        /// Video file (MP4, MOV, WebM or MKV).
        video: PathBuf,
        /// Directory for the images and manifest.json (created if missing).
        #[arg(long, default_value = "retina_out")]
        out: PathBuf,
        /// Upper limit for the images plus the manifest text, in estimated model tokens,
        /// used as given. Default: 4000 plus 60 per second of video, at most 12000, and no
        /// more than one frame per second of the video would cost (at least 800).
        #[arg(long)]
        budget_tokens: Option<u32>,
        /// Kind of video: auto, ui, talk, gameplay or general.
        #[arg(long, default_value = "auto")]
        profile: String,
        /// How much to read: auto (key frames only from 15 minutes on, unless --motion or
        /// --profile ui/gameplay; every frame below), full (every frame: events, exact cuts,
        /// stutters; minutes on a long video) or keys.
        #[arg(long, default_value = "auto")]
        scan: String,
        /// Use the motion estimator: slower, for moving-camera footage where the default
        /// selector sees the whole picture change.
        #[arg(long)]
        motion: bool,
        /// How the model prices images: pixel (Claude-like), fixed (Gemini-like), patch or qwen4.
        #[arg(long, default_value = "pixel")]
        cost_model: String,
        /// Also write the audio track as 16-bit PCM WAV (for speech-to-text).
        #[arg(long)]
        extract_wav: Option<PathBuf>,
        /// Print recommended file names, times, gap counts and warnings. The complete
        /// manifest remains in the output directory. Requires --json.
        #[arg(long, requires = "json")]
        brief: bool,
        /// Return the last displayed frame up to 1024 px and flag changes after settling.
        /// Writes only last.png. Requires --brief --json.
        #[arg(long,requires="brief",conflicts_with_all=["budget_tokens","motion","extract_wav"])]
        final_state: bool,
        #[command(flatten)]
        repeat: RepeatArgs,
        /// Print the manifest as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Measure the audio track (loudness, silences, active segments, peaks, clipping); write it as WAV.
    #[command(after_help = AUDIO_HELP)]
    Audio {
        /// Video or audio file (MP4, MOV, M4A, WAV, MP3, FLAC, OGG).
        input: PathBuf,
        /// Write the audio as 16-bit PCM WAV here.
        #[arg(long)]
        wav: Option<PathBuf>,
        /// Resample the WAV to this rate (16000 for Whisper).
        #[arg(long)]
        rate: Option<u32>,
        /// Mix the WAV down to one channel.
        #[arg(long)]
        mono: bool,
        /// Level below which audio counts as silence, dBFS.
        #[arg(long, default_value_t = -50.0, allow_hyphen_values = true)]
        silence_db: f64,
        /// Shortest silence reported, seconds.
        #[arg(long, default_value_t = 0.3)]
        min_silence: f64,
        /// Print the result as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Automated QA of a rendered or edited video: PASS, WARN or FAIL with timed issues.
    #[command(after_help = QA_HELP)]
    Qa {
        /// Video file (MP4, MOV, WebM or MKV).
        video: PathBuf,
        /// A missing audio track is a failure, not a warning.
        #[arg(long)]
        require_audio: bool,
        /// The video is meant to be silent: skip the audio checks.
        #[arg(long, conflicts_with = "require_audio")]
        no_audio: bool,
        /// Report timed issue codes, repeat frames, freezes, black and silence spans without images.
        #[arg(long, requires = "json")]
        brief: bool,
        #[command(flatten)]
        repeat: RepeatArgs,
        /// Print the verdict as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Cut a clip to the frame, copying video packets where possible.
    #[command(visible_alias = "clip", after_help = TRIM_HELP)]
    Trim {
        /// Input video (MP4, MOV, WebM or MKV).
        video: PathBuf,
        /// Start, seconds from the first frame.
        #[arg(long, default_value_t = 0.0)]
        start: f64,
        /// End, seconds from the first frame (default: the end).
        #[arg(long)]
        end: Option<f64>,
        /// Start on this frame number instead of a time (the first of a `frame_range`). Exact.
        #[arg(long, conflicts_with = "start")]
        start_frame: Option<usize>,
        /// Stop before this frame number instead of a time (the second of a `frame_range`).
        #[arg(long, conflicts_with = "end")]
        end_frame: Option<usize>,
        /// Start on the key frame at or before --start instead (no hidden frames).
        #[arg(long)]
        snap_keyframe: bool,
        /// Audio: auto copies a source track the cut keeps whole and otherwise writes FLAC (lossless
        /// for the decoded samples); flac always; opus (small, lossy) or pcm (16-bit, large, not played by Firefox) on request.
        #[arg(long, visible_alias = "audio-mode", default_value = "auto", value_parser = AUDIO_MODES)]
        audio: String,
        /// Output MP4.
        #[arg(short, long)]
        out: PathBuf,
        /// Print the result as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Join compatible clips on one video and audio timeline.
    #[command(after_help = CONCAT_HELP)]
    Concat {
        /// Two or more MP4 clips, in order.
        #[arg(required = true, num_args = 2..)]
        clips: Vec<PathBuf>,
        /// Audio: auto and flac write the joined sound once as FLAC (lossless for the decoded,
        /// placed samples); opus (small, lossy) or
        /// pcm (16-bit, large, not played by Firefox) on request.
        #[arg(long, visible_alias = "audio-mode", default_value = "auto", value_parser = AUDIO_MODES)]
        audio: String,
        /// Output MP4.
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Add, replace or remove the audio track; the video is copied.
    #[command(after_help = MUX_HELP)]
    Mux {
        /// Input video (MP4, MOV, WebM or MKV).
        video: PathBuf,
        /// Audio to put in: an MP4/M4A/MOV, WAV, MP3, FLAC or OGG file (see --audio-mode).
        #[arg(long)]
        audio: Option<PathBuf>,
        /// Remove the audio track.
        #[arg(long)]
        strip_audio: bool,
        /// How the audio is written: auto copies an MP4/MOV track that fits the video whole and
        /// otherwise writes FLAC (lossless for the decoded samples); flac always; opus (small,
        /// lossy) or pcm on request.
        #[arg(long, default_value = "auto", value_parser = AUDIO_MODES)]
        audio_mode: String,
        /// Opus bit rate in bits per second (6000-510000), with --audio-mode opus.
        #[arg(long, default_value_t = 128_000, value_parser = clap::value_parser!(i32).range(6_000..=510_000))]
        bitrate: i32,
        /// Output MP4.
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Re-encode: resize, change frame rate or speed; write H.264 MP4, GIF or WebP.
    #[command(after_help = CONVERT_HELP)]
    Convert {
        /// Input video (MP4, MOV, WebM or MKV).
        video: PathBuf,
        /// Output: .mp4, .gif or .webp.
        #[arg(short, long)]
        out: PathBuf,
        /// Output width in pixels (height follows the aspect ratio unless given).
        #[arg(long)]
        width: Option<u32>,
        #[arg(long)]
        height: Option<u32>,
        /// Output frame rate (default: the input's; at most 15 for GIF and WebP).
        #[arg(long)]
        fps: Option<f64>,
        /// Playback speed: 2 is twice as fast, 0.5 half as fast. The audio is dropped when it is not 1.
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// H.264 quantiser, 0-51: lower is better and bigger.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u8).range(0..=51))]
        qp: u8,
        /// Leave the audio out.
        #[arg(long)]
        no_audio: bool,
        /// Audio: auto copies a source track that fits the video whole and otherwise writes
        /// FLAC (lossless for the decoded samples); flac always; opus or pcm on request.
        #[arg(long, visible_alias = "audio-mode", default_value = "auto", value_parser = AUDIO_MODES, conflicts_with = "no_audio")]
        audio: String,
        #[arg(long)]
        json: bool,
    },
    /// Burn SRT subtitles and/or a text or PNG watermark into the picture (H.264 MP4 out).
    #[command(after_help = BURN_HELP)]
    Burn {
        /// Input video (MP4, MOV, WebM or MKV).
        video: PathBuf,
        /// SubRip subtitles to burn in.
        #[arg(long)]
        srt: Option<PathBuf>,
        /// Watermark: a PNG file, or text.
        #[arg(long)]
        watermark: Option<String>,
        /// Watermark position: tl, tr, bl, br or center.
        #[arg(long, default_value = "br")]
        position: String,
        /// Watermark opacity, 0-1.
        #[arg(long, default_value_t = 0.7)]
        opacity: f32,
        /// H.264 quantiser, 0-51: lower is better and bigger.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u8).range(0..=51))]
        qp: u8,
        /// Audio: auto copies a source track that fits the video whole and otherwise writes
        /// FLAC (lossless for the decoded samples); flac always; opus or pcm on request.
        #[arg(long, visible_alias = "audio-mode", default_value = "auto", value_parser = AUDIO_MODES)]
        audio: String,
        /// Output MP4.
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Export exact frames, or a region of them, at native resolution.
    #[command(after_help = INSPECT_HELP)]
    Inspect {
        /// Video file (MP4, MOV, WebM or MKV).
        video: PathBuf,
        /// A moment, in seconds from the first frame (a t_s or start_s that Retina printed
        /// selects the frame it was printed for).
        #[arg(long)]
        at: Option<f64>,
        /// A moment as a frame number (the `frame` fields; the first frame is 0). Exact.
        #[arg(long, conflicts_with = "at")]
        frame: Option<u32>,
        /// A time range in seconds, as <start>..<end>; every frame in it, up to --max-frames.
        #[arg(long)]
        window: Option<String>,
        /// A range of frame numbers, as <first>..<end> with the end excluded (the
        /// `frame_range` fields); every frame in it, up to --max-frames.
        #[arg(long, conflicts_with = "window")]
        frames: Option<String>,
        /// Region in source pixels as x,y,width,height (the manifest's bbox_xywh).
        #[arg(long)]
        crop: Option<String>,
        /// Directory for the images and inspect.json (created if missing).
        #[arg(long, default_value = "retina_inspect")]
        out: PathBuf,
        /// Enlarge (or shrink) the exported images; 2 doubles small text. Images are limited
        /// to 8000 px on the long edge.
        #[arg(long, default_value_t = 1.0)]
        scale: f64,
        /// Most frames exported from a --window; a longer window is sampled evenly in time.
        #[arg(long, default_value_t = 8)]
        max_frames: usize,
        /// Measure every frame of the --window and write no image: where the picture jumped,
        /// where a new colour appeared, which frames repeat. For finding a moment.
        #[arg(long)]
        stats_only: bool,
        /// With --stats-only: how many frames to single out.
        #[arg(long, default_value_t = 12)]
        top: usize,
        /// With --stats-only: also print the measurements of every frame.
        #[arg(long)]
        per_frame: bool,
        #[command(flatten)]
        repeat: RepeatArgs,
        /// How the model prices images: pixel, fixed, patch or qwen4.
        #[arg(long, default_value = "pixel")]
        cost_model: String,
        /// Print the index as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Many moments of a time range in one image, each tile with its time burned in.
    #[command(after_help = SHEET_HELP)]
    Sheet {
        /// Video file (MP4, MOV, WebM or MKV).
        video: PathBuf,
        /// The image to write (.png), or a directory to write sheet.png into.
        #[arg(long, default_value = "retina_sheet.png")]
        out: PathBuf,
        /// A time range in seconds, as <start>..<end> (default: the whole video).
        #[arg(long)]
        window: Option<String>,
        /// A range of frame numbers, as <first>..<end> with the end excluded.
        #[arg(long, conflicts_with = "window")]
        frames: Option<String>,
        /// Show only this region, as x,y,width,height in source pixels.
        #[arg(long)]
        crop: Option<String>,
        #[arg(long, default_value_t = 4)]
        cols: usize,
        #[arg(long, default_value_t = 3)]
        rows: usize,
        /// Number of tiles, evenly spaced in time (default: cols x rows; more adds rows).
        #[arg(long)]
        max_tiles: Option<usize>,
        /// How the model prices images: pixel, fixed, patch or qwen4.
        #[arg(long, default_value = "pixel")]
        cost_model: String,
        /// Print the tile times as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Duration, frame rate, size, codec, and what one frame per second would cost in tokens.
    #[command(after_help = INFO_HELP)]
    Info {
        /// Video file (MP4, MOV, WebM or MKV).
        video: PathBuf,
        /// How the model prices images: pixel, fixed, patch or qwen4.
        #[arg(long, default_value = "pixel")]
        cost_model: String,
        /// The budget to compare against (default: what `analyze` would use).
        #[arg(long)]
        budget_tokens: Option<u32>,
        /// List every audio silence and active span (default: the 8 longest of each, their
        /// counts and the silent share).
        #[arg(long)]
        audio_lists: bool,
        /// Print the facts as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Retina Motion (development preview, not released): sessions, timing and motion.
    #[command(after_help = MOTION_HELP)]
    Motion {
        #[command(subcommand)]
        cmd: MotionCmd,
    },
    /// Generate the video fixture used by the cross-platform smoke tests, the synthetic
    /// Retina Motion set (motion-rm01) or the repeat evidence controls (repeats-m05).
    #[command(hide = true)]
    Gen {
        #[arg(long, value_parser = ["g1", "motion-rm01", "motion-rm02", "motion-rm03", "motion-rm04", "motion-rm05", "motion-rm06", "repeats-m05"])]
        scenario: String,
        #[arg(long)]
        seed: u64,
        /// Where the files go. motion-rm03 to motion-rm06 need a new path: anything already there is refused
        /// (exit 2) and left as it was, and the set is published there only when complete.
        #[arg(long)]
        out: PathBuf,
    },
}

/// `--repeat-details` and its settings, shared by qa, analyze and inspect.
#[derive(clap::Args, Clone, Debug)]
struct RepeatArgs {
    /// Also report repeat evidence, kept apart (repeat_details): exact copies of the decoded
    /// samples, near-identical changes and the stutter heuristic, with frame ranges. Decodes on
    /// the CPU. The other outputs are unchanged.
    #[arg(long)]
    repeat_details: bool,
    /// With --repeat-details: look up to this many frames back for a picture that returns
    /// (exact recurrences, verified byte for byte).
    #[arg(long, requires = "repeat_details", value_name = "FRAMES")]
    repeat_search_window: Option<usize>,
    /// With --repeat-details: write every repeat event to this file as NDJSON while reading.
    #[arg(long, requires = "repeat_details", value_name = "FILE")]
    repeat_events: Option<PathBuf>,
}

impl RepeatArgs {
    fn request(&self) -> Option<retina::repeats::Request> {
        self.repeat_details.then(|| retina::repeats::Request { search_window: self.repeat_search_window, events: self.repeat_events.clone() })
    }
}

#[derive(Subcommand)]
enum MotionCmd {
    /// Timing and recording quality (RM-02): cadence, gaps, holds, alignment, drift, coverage and causes.
    #[command(after_help = MOTION_CADENCE_HELP)]
    Cadence {
        /// session.json, the directory that holds it, or a video on its own.
        input: PathBuf,
        /// Pair this video with a manifest that names no media (nothing is edited).
        #[arg(long)]
        media: Option<PathBuf>,
        /// Read the timestamps only: no decoding, so no exact copies or holds.
        #[arg(long)]
        timing_only: bool,
        /// Look up to this many frames back for pictures that return.
        #[arg(long, value_name = "FRAMES", conflicts_with = "timing_only")]
        repeat_search_window: Option<usize>,
        /// Write every repeat event to this file as NDJSON.
        #[arg(long, value_name = "FILE", conflicts_with = "timing_only")]
        repeat_events: Option<PathBuf>,
        /// Print the report as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Capture overhead (RM-02): matched runs without and with recording, from their render telemetry.
    #[command(after_help = MOTION_OVERHEAD_HELP)]
    Overhead {
        /// A session recorded without capture (repeatable; paired in order with --with).
        #[arg(long, required = true)]
        without: Vec<PathBuf>,
        /// A session of the same workload with capture (repeatable).
        #[arg(long, required = true)]
        with: Vec<PathBuf>,
        /// Print the report as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Global and regional motion (RM-03): camera-like motion apart from region motion, from pixels.
    #[command(after_help = MOTION_REGIONS_HELP)]
    Regions {
        /// session.json, the directory that holds it, or a video on its own.
        input: PathBuf,
        /// Pair this video with a manifest that names no media (nothing is edited).
        #[arg(long)]
        media: Option<PathBuf>,
        /// A target region: [NAME=]X,Y,W,H in media pixels at the first analysed frame, or a
        /// manifest region id (repeatable, at most 8).
        #[arg(long, value_name = "REGION", allow_hyphen_values = true)]
        target: Vec<String>,
        /// A reference region, measured apart and compared with each target.
        #[arg(long, value_name = "REGION", allow_hyphen_values = true)]
        reference: Option<String>,
        /// Display positions FIRST..END (END exclusive).
        #[arg(long, value_name = "FIRST..END")]
        frames: Option<String>,
        /// The point tracker: block or flow.
        #[arg(long, value_name = "block|flow")]
        method: Option<String>,
        /// Scale pictures down to this longer side, pixels.
        #[arg(long, value_name = "PIXELS")]
        max_side: Option<usize>,
        /// Print the report as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Region tracks and candidate discontinuities (RM-04): jumps, flashes, gaps, cuts, from pixels.
    #[command(after_help = MOTION_TRACK_HELP)]
    Track {
        /// session.json, the directory that holds it, or a video on its own.
        input: PathBuf,
        /// Pair this video with a manifest that names no media (nothing is edited).
        #[arg(long)]
        media: Option<PathBuf>,
        /// A target region: [NAME=]X,Y,W,H in media pixels at the first analysed frame, or a
        /// manifest region id (repeatable, at most 8).
        #[arg(long, value_name = "REGION", allow_hyphen_values = true)]
        target: Vec<String>,
        /// A reference region, followed like a target.
        #[arg(long, value_name = "REGION", allow_hyphen_values = true)]
        reference: Option<String>,
        /// Display positions FIRST..END (END exclusive).
        #[arg(long, value_name = "FIRST..END")]
        frames: Option<String>,
        /// The point tracker: block or flow.
        #[arg(long, value_name = "block|flow")]
        method: Option<String>,
        /// Scale pictures down to this longer side, pixels.
        #[arg(long, value_name = "PIXELS")]
        max_side: Option<usize>,
        /// Print the report as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Analyse a session (or a video) once into a local, versioned index for `motion query` (RM-05).
    #[command(after_help = MOTION_INDEX_HELP)]
    Index {
        /// session.json, the directory that holds it, or a video on its own.
        input: PathBuf,
        /// Pair this video with a manifest that names no media (nothing is edited).
        #[arg(long)]
        media: Option<PathBuf>,
        /// The index file (default: .retina-motion-index beside the manifest, VIDEO.retina-motion-index beside a video).
        #[arg(long)]
        index: Option<PathBuf>,
        /// A region to track: [NAME=]X,Y,W,H in media pixels or a manifest region id (repeatable,
        /// at most 8; default: the manifest's regions in bbox_px).
        #[arg(long, value_name = "REGION", allow_hyphen_values = true)]
        target: Vec<String>,
        /// The point tracker: block or flow.
        #[arg(long, value_name = "block|flow")]
        method: Option<String>,
        /// Scale pictures down to this longer side for tracking, pixels.
        #[arg(long, value_name = "PIXELS")]
        max_side: Option<usize>,
        /// Rebuild even when the index is fresh.
        #[arg(long)]
        force: bool,
        /// Print the report as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Ranked findings and an ordered frame strip for one recording (RM-06).
    #[command(after_help = MOTION_REVIEW_HELP)]
    Review {
        /// session.json, the directory that holds it, or a video on its own.
        input: PathBuf,
        /// Pair this video with a manifest that names no media (nothing is edited).
        #[arg(long)]
        media: Option<PathBuf>,
        /// The index file (default as `motion index`).
        #[arg(long)]
        index: Option<PathBuf>,
        /// Write review.json and the evidence images to this new directory.
        #[arg(long)]
        out: Option<PathBuf>,
        /// How many of the top findings get images (default 4, at most 16).
        #[arg(long, value_name = "N")]
        top: Option<usize>,
        /// Images in all (default 16, at most 64), shared among the top findings.
        #[arg(long, value_name = "N")]
        max_images: Option<usize>,
        /// Bytes of images in all (default 2000000), shared among the top findings.
        #[arg(long, value_name = "BYTES")]
        max_bytes: Option<u64>,
        /// Print the report as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// Compare a before and an after recording of the same flow (RM-06).
    #[command(after_help = MOTION_COMPARE_HELP)]
    Compare {
        /// The before recording: session.json, its directory, or a video.
        before: PathBuf,
        /// The after recording.
        after: PathBuf,
        /// Pair a video with the before manifest, which names no media.
        #[arg(long)]
        before_media: Option<PathBuf>,
        /// Pair a video with the after manifest, which names no media.
        #[arg(long)]
        after_media: Option<PathBuf>,
        /// The before index file (default as `motion index`).
        #[arg(long)]
        before_index: Option<PathBuf>,
        /// The after index file.
        #[arg(long)]
        after_index: Option<PathBuf>,
        /// The window around an action, in milliseconds relative to it (default -250..500).
        #[arg(long, value_name = "A..B", allow_hyphen_values = true)]
        relative_ms: Option<String>,
        /// Write compare.json and the before and after evidence images to this new directory.
        #[arg(long)]
        out: Option<PathBuf>,
        /// How many items get images (default 4, at most 16).
        #[arg(long, value_name = "N")]
        top: Option<usize>,
        /// Images in all (default 16, at most 64).
        #[arg(long, value_name = "N")]
        max_images: Option<usize>,
        /// Bytes of images in all (default 2000000).
        #[arg(long, value_name = "BYTES")]
        max_bytes: Option<u64>,
        /// Print the report as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// The versioned command line and JSON interface for a consumer (RM-06).
    Contract {
        /// Print the contract as JSON on stdout.
        #[arg(long)]
        json: bool,
    },
    /// Evidence for chosen moments within an image and byte budget, from the index (RM-05).
    #[command(after_help = MOTION_QUERY_HELP)]
    Query {
        /// session.json, the directory that holds it, or a video on its own (or `session` in --request).
        input: Option<PathBuf>,
        /// Pair this video with a manifest that names no media (nothing is edited).
        #[arg(long)]
        media: Option<PathBuf>,
        /// The index file (default as `motion index`).
        #[arg(long)]
        index: Option<PathBuf>,
        /// A JSON request: the same choices as the flags (see below).
        #[arg(long, value_name = "FILE")]
        request: Option<PathBuf>,
        /// Media seconds A..B.
        #[arg(long, value_name = "A..B", allow_hyphen_values = true)]
        window: Option<String>,
        /// Display positions FIRST..END (END exclusive).
        #[arg(long, value_name = "FIRST..END")]
        frames: Option<String>,
        /// A marker's name or an input's target in the trace.
        #[arg(long, value_name = "NAME")]
        action: Option<String>,
        /// Which occurrence of --action (1 for the first).
        #[arg(long, value_name = "K")]
        occurrence: Option<usize>,
        /// An animation id of the trace: its runs.
        #[arg(long, value_name = "NAME")]
        animation: Option<String>,
        /// A run id of --animation, typed: 1 is a number, '"1"' a string.
        #[arg(long, value_name = "RUN", allow_hyphen_values = true)]
        instance: Option<String>,
        /// A trace object: its runs, cropped to the region that declares it.
        #[arg(long, value_name = "OBJ")]
        object: Option<String>,
        /// Milliseconds A..B around an action (default -250..500) or a run (default 0..0).
        #[arg(long, value_name = "A..B", allow_hyphen_values = true)]
        relative_ms: Option<String>,
        /// Crop to a region: an id of the index, or [NAME=]X,Y,W,H in media pixels.
        #[arg(long, value_name = "REGION", allow_hyphen_values = true)]
        region: Option<String>,
        /// A critical window in media seconds A..B, whose frames are chosen first (repeatable).
        #[arg(long, value_name = "A..B", allow_hyphen_values = true)]
        critical: Vec<String>,
        /// What to include: scene_overview, critical_transitions, timing_gaps, ordered_crops (comma separated; default all).
        #[arg(long, value_name = "LIST")]
        include: Vec<String>,
        /// Most images written (default 6, at most 64).
        #[arg(long, value_name = "N")]
        max_images: Option<usize>,
        /// Most bytes of images written, measured on the encoded files (default 2000000).
        #[arg(long, value_name = "BYTES")]
        max_bytes: Option<u64>,
        /// A new directory for the evidence (refused if anything is there).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Rebuild a missing or unusable index first.
        #[arg(long)]
        reindex: bool,
        /// Analysis setting: must equal the index's (or is used by --reindex).
        #[arg(long, value_name = "REGION", allow_hyphen_values = true)]
        target: Vec<String>,
        /// Analysis setting: must equal the index's (or is used by --reindex).
        #[arg(long, value_name = "block|flow")]
        method: Option<String>,
        /// Analysis setting: must equal the index's (or is used by --reindex).
        #[arg(long, value_name = "PIXELS")]
        max_side: Option<usize>,
        /// Print the report as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
    /// A bounded synthetic render loop that writes a session, with or without recording it.
    #[command(hide = true)]
    Workload {
        /// A new or empty directory. Files are published without replacing anything; a name
        /// another writer created during the run fails it (exit 1), and that file is kept.
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 3.0)]
        seconds: f64,
        #[arg(long, default_value_t = 60)]
        fps: u32,
        #[arg(long, default_value = "1280x720")]
        size: String,
        /// Encode every frame (the recording) and log the captures.
        #[arg(long)]
        record: bool,
        #[arg(long, default_value = "workload")]
        build: String,
        #[arg(long)]
        json: bool,
    },
    /// Read a session (or a bare video) and report its timing, declarations, trace coverage and errors.
    #[command(after_help = MOTION_VALIDATE_HELP)]
    Validate {
        /// session.json, the directory that holds it, or a video on its own.
        input: PathBuf,
        /// Pair this video with a manifest that names no media (nothing is edited).
        #[arg(long)]
        media: Option<PathBuf>,
        /// List every frame's timestamps (pos, sample, pts, pts_s, cts, dur, key).
        #[arg(long)]
        timeline: bool,
        /// Print the report as JSON on stdout (errors as {"error": ...}).
        #[arg(long)]
        json: bool,
    },
}

fn cost_model(s: &str) -> Result<Profile> {
    Profile::parse(s).context("--cost-model must be pixel, fixed, patch or qwen4")
}

/// glibc gives each thread its own malloc arena, and frees a large block (a 12 MB 4K frame) by
/// giving its pages back to the kernel: every new frame then page-faults its memory in again
/// (2.4 million faults for 900 4K frames, 3.6 s of system time). One arena that keeps freed
/// blocks (up to 2 GiB), and serves blocks up to 32 MiB from its heap, reuses them (0.3 million).
fn tune_malloc() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: mallopt only sets allocator parameters; called before any thread starts.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 1);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 32 << 20);
        libc::mallopt(libc::M_TRIM_THRESHOLD, i32::MAX);
    }
}

fn main() {
    tune_malloc();
    if std::env::args_os().nth(1).is_some_and(|a| a == "--internal-av1-worker") {
        std::process::exit(retina::media::codec::run_av1_worker());
    }
    retina::media::codec::set_av1_worker_self();
    // The shared worker threads start now, while the process is small: started lazily after
    // large buffers, under an address-space limit (ulimit -v), creating them can fail, and
    // rayon then panics. Fewer threads are tried before none.
    // glibc reserves 64 MiB of address space for each thread's malloc arena: under a limit
    // that would leave nothing for the audio and video buffers, so the threads share one.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if retina::media::address_space_left().is_some() {
        // SAFETY: mallopt only changes allocator tuning; called before any other thread exists.
        unsafe { libc::mallopt(libc::M_ARENA_MAX, 1) };
    }
    let mut threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    while rayon::ThreadPoolBuilder::new().num_threads(threads).build_global().is_err() && threads > 1 {
        threads /= 2;
    }
    // FFmpeg-compatible front end: `retina -i in ... out`, `retina probe ...`, or the binary
    // called as `ffmpeg` / `ffprobe` (a symlink).
    let argv: Vec<String> = std::env::args().collect();
    let prog = std::path::Path::new(argv.first().map(String::as_str).unwrap_or("retina")).file_stem().and_then(|s| s.to_str()).unwrap_or("retina").to_string();
    let rest = &argv[1.min(argv.len())..];
    if prog == "ffprobe" {
        std::process::exit(retina::ff::probe::main(rest));
    }
    if prog == "ffmpeg" {
        std::process::exit(retina::ff::run::main(rest));
    }
    match rest.first().map(String::as_str) {
        Some("probe" | "ffprobe") => std::process::exit(retina::ff::probe::main(&rest[1..])),
        Some("ffmpeg") => std::process::exit(retina::ff::run::main(&rest[1..])),
        _ if retina::ff::is_ffmpeg_argv(rest) => std::process::exit(retina::ff::run::main(rest)),
        _ => {}
    }
    // With --json a caller parses stdout, so a failure is reported there as JSON too.
    let json = std::env::args().any(|a| a == "--json");
    if let Err(e) = run(parse(json)) {
        // A command line mistake found after parsing (exit status 2, as clap's own).
        if let Some(u) = e.downcast_ref::<retina::motion::validate::UsageError>() {
            if json {
                println!("{}", serde_json::json!({"error": u.0, "usage": true}));
            }
            eprintln!("error: {u}");
            std::process::exit(2);
        }
        if json {
            let mut v = serde_json::json!({"error": format!("{e:#}")});
            // A file this build cannot read natively: say what was found, so that an agent can
            // convert it instead of retrying.
            if let Some(u) = e.chain().find_map(|c| c.downcast_ref::<retina::media::mp4::Unsupported>()) {
                v["unsupported"] = serde_json::json!({"kind": u.what, "detected": u.detected});
            }
            // Text the burn font cannot draw: the first such character, and where it is.
            if let Some(g) = e.chain().find_map(|c| c.downcast_ref::<retina::edit::MissingGlyph>()) {
                let cp = format!("U+{:04X}", g.ch as u32);
                v["unsupported"] = serde_json::json!({
                    "kind": "glyph",
                    "detected": cp,
                    "code_point": cp,
                    "character": g.ch.to_string(),
                    "in": if g.cue.is_some() { "subtitle" } else { "watermark" },
                    "cue": g.cue.map(|c| c.0),
                    "cue_start_s": g.cue.map(|c| (c.1 * 1000.0).round() / 1000.0),
                });
            }
            println!("{v}");
        }
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

/// Parse the command line. A usage error is exit status 2; with `--json` it is also reported
/// on stdout as JSON, like every other failure. `--help` and `--version` print as usual.
fn parse(json: bool) -> Cli {
    use clap::error::ErrorKind;
    match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand) => e.exit(),
        Err(e) => {
            if json {
                let text = e.render().to_string();
                let first = text.lines().next().unwrap_or("invalid arguments").trim_start_matches("error: ").to_string();
                println!("{}", serde_json::json!({"error": first, "usage": true}));
            }
            e.exit()
        }
    }
}

/// Values of `--audio` / `--audio-mode` on the editing commands.
const AUDIO_MODES: [&str; 4] = retina::edit::AudioMode::NAMES;

fn print_edit(m: &serde_json::Value, json: bool) {
    if json {
        println!("{m}");
    } else {
        println!(
            "{}\n  {}x{} @ {} fps, {} s, {} frames, {} bytes{} ({} ms)",
            m["output"].as_str().unwrap_or(""),
            m["width"],
            m["height"],
            m["fps"],
            m["duration_s"],
            m["frames"],
            m["size_bytes"],
            match m["audio_mode"].as_str() {
                Some(a) => format!(", audio {a}"),
                None => String::new(),
            },
            m["elapsed_ms"]
        );
        for n in m["notes"].as_array().into_iter().flatten() {
            println!("  note: {}", n.as_str().unwrap_or(""));
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Sheet { video, out, window, frames, crop, cols, rows, max_tiles, cost_model: cm, json } => {
            let window = window.as_deref().map(product::parse_window).transpose()?;
            let frames = frames.as_deref().map(product::parse_frames).transpose()?;
            let crop = crop.as_deref().map(product::parse_crop).transpose()?;
            let m = product::sheet(&product::SheetOpts { video, out, window, frames, crop, cols, rows, max_tiles, cost: cost_model(&cm)? })?;
            if json {
                println!("{m}")
            } else {
                print!("{}", product::sheet_text(&m))
            }
        }
        Cmd::Analyze { video, out, budget_tokens, profile, scan, motion, cost_model: cm, extract_wav, brief, final_state, repeat, json } => {
            if final_state && repeat.repeat_details {
                return Err(retina::motion::validate::UsageError("--repeat-details reads every frame; --final-state reads only the end".into()).into());
            }
            let content = Content::parse(&profile).context("--profile must be auto, ui, talk, gameplay or general")?;
            let scan = retina::digest::ScanMode::parse(&scan).context("--scan must be auto, full or keys")?;
            let analyze = if final_state {
                retina::digest::analyze_final
            } else if brief {
                product::analyze_brief
            } else {
                product::analyze
            };
            let m = analyze(&product::AnalyzeOpts {
                video,
                out,
                budget: budget_tokens,
                content,
                motion,
                cost: cost_model(&cm)?,
                extract_wav,
                tuning: Default::default(),
                scan,
                repeat: repeat.request(),
            })?;
            if json {
                println!("{m}")
            } else {
                print!("{}", product::analyze_text(&m))
            }
        }
        Cmd::Inspect { video, at, frame, window, frames, crop, out, scale, max_frames, stats_only, top, per_frame, repeat, cost_model: cm, json } => {
            if repeat.repeat_details && !stats_only {
                return Err(retina::motion::validate::UsageError("--repeat-details needs --stats-only (with --window or --frames)".into()).into());
            }
            let window = window.as_deref().map(product::parse_window).transpose()?;
            let frames = frames.as_deref().map(product::parse_frames).transpose()?;
            let crop = crop.as_deref().map(product::parse_crop).transpose()?;
            let m = product::inspect(&product::InspectOpts {
                video,
                out,
                at,
                window,
                at_frame: frame,
                frames,
                crop,
                scale,
                max_frames,
                cost: cost_model(&cm)?,
                stats_only,
                top,
                per_frame,
                repeat: repeat.request(),
            })?;
            if json {
                println!("{m}")
            } else {
                print!("{}", product::inspect_text(&m))
            }
        }
        Cmd::Audio { input, wav, rate, mono, silence_db, min_silence, json } => {
            let m = product::audio(&product::AudioCmdOpts { input, wav, rate, mono, silence_db, min_silence_s: min_silence })?;
            if json {
                println!("{m}")
            } else {
                print!("{}", product::audio_text(&m))
            }
        }
        Cmd::Qa { video, require_audio, no_audio, brief, repeat, json } => {
            let qa = if brief { retina::qa::qa_brief } else { retina::qa::qa };
            let m = qa(&retina::qa::QaOpts { video, require_audio, no_audio, repeat: repeat.request() })?;
            if json {
                println!("{m}")
            } else {
                print!("{}", retina::qa::qa_text(&m))
            }
            let code = retina::qa::exit_code(&m);
            if code != 0 {
                std::process::exit(code);
            }
        }
        Cmd::Trim { video, start, end, start_frame, end_frame, snap_keyframe, audio, out, json } => {
            let audio = retina::edit::AudioMode::parse(&audio)?;
            let m = retina::edit::trim(&retina::edit::TrimOpts {
                input: video,
                out,
                start,
                end,
                start_frame,
                end_frame,
                snap: snap_keyframe,
                audio,
                edit_list_only: false,
            })?;
            print_edit(&m, json);
        }
        Cmd::Concat { clips, out, json, audio } => {
            let audio = retina::edit::AudioMode::parse(&audio)?;
            print_edit(&retina::edit::concat(&retina::edit::ConcatOpts { inputs: clips, out, audio })?, json)
        }
        Cmd::Mux { video, audio, strip_audio, audio_mode, bitrate, out, json } => {
            let audio_mode = retina::edit::AudioMode::parse(&audio_mode)?;
            print_edit(
                &retina::edit::mux_cmd(&retina::edit::MuxOpts {
                    video,
                    audio,
                    strip_audio,
                    out,
                    bitrate,
                    audio_mode,
                    whole_audio: false,
                    metadata: vec![],
                    mdta: false,
                })?,
                json,
            )
        }
        Cmd::Convert { video, out, width, height, fps, speed, qp, no_audio, audio, json } => {
            let audio = retina::edit::AudioMode::parse(&audio)?;
            print_edit(&retina::edit::convert(&retina::edit::ConvertOpts { input: video, out, width, height, fps, speed, qp, no_audio, audio })?, json)
        }
        Cmd::Burn { video, srt, watermark, position, opacity, qp, audio, out, json } => {
            let audio = retina::edit::AudioMode::parse(&audio)?;
            print_edit(&retina::edit::burn(&retina::edit::BurnOpts { input: video, out, srt, watermark, position, opacity, qp, audio })?, json)
        }
        Cmd::Info { video, cost_model: cm, budget_tokens, audio_lists, json } => {
            let m = product::info(&video, cost_model(&cm)?, budget_tokens, audio_lists)?;
            if json {
                println!("{m}")
            } else {
                print!("{}", product::info_text(&m))
            }
        }
        Cmd::Gen { scenario, seed, out } => {
            if scenario == retina::motion::fixtures::SCENARIO {
                anyhow::ensure!(seed == 1, "the {scenario} set has one seed: 1");
                retina::motion::fixtures::write_set(&out)?;
            } else if scenario == retina::motion::rm02::SCENARIO {
                anyhow::ensure!(seed == 1, "the {scenario} set has one seed: 1");
                retina::motion::rm02::write_set(&out)?;
            } else if scenario == retina::motion::rm03::SCENARIO {
                retina::motion::rm03::generate(&out, seed)?;
            } else if scenario == retina::motion::rm04::SCENARIO {
                retina::motion::rm04::generate(&out, seed)?;
            } else if scenario == retina::motion::rm05::SCENARIO {
                retina::motion::rm05::generate(&out, seed)?;
            } else if scenario == retina::motion::rm06::SCENARIO {
                retina::motion::rm06::generate(&out, seed)?;
            } else if scenario == retina::gen::repeats::SCENARIO {
                anyhow::ensure!(seed == 1, "the {scenario} set has one seed: 1");
                retina::gen::repeats::write_set(&out)?;
            } else {
                gen::generate(&scenario, seed, &out)?;
            }
        }
        Cmd::Motion { cmd: MotionCmd::Cadence { input, media, timing_only, repeat_search_window, repeat_events, json } } => {
            let (r, valid) = retina::motion::cadence::cadence(&retina::motion::cadence::Opts {
                input,
                media,
                timing_only,
                search_window: repeat_search_window,
                events: repeat_events,
                pinned: None,
            })?;
            if json {
                println!("{r}")
            } else {
                print!("{}", retina::motion::cadence::text(&r))
            }
            if !valid {
                std::process::exit(3);
            }
        }
        Cmd::Motion { cmd: MotionCmd::Regions { input, media, target, reference, frames, method, max_side, json } } => {
            let (r, valid) =
                retina::motion::regions::regions(&retina::motion::regions::Opts { input, media, targets: target, reference, frames, method, max_side })?;
            if json {
                println!("{r}")
            } else {
                print!("{}", retina::motion::regions::text(&r))
            }
            if !valid {
                std::process::exit(3);
            }
        }
        Cmd::Motion { cmd: MotionCmd::Track { input, media, target, reference, frames, method, max_side, json } } => {
            let (r, valid) = retina::motion::track::track(&retina::motion::track::Opts {
                input,
                media,
                targets: target,
                reference,
                frames,
                method,
                max_side,
                pinned: None,
            })?;
            if json {
                println!("{r}")
            } else {
                print!("{}", retina::motion::track::text(&r))
            }
            if !valid {
                std::process::exit(3);
            }
        }
        Cmd::Motion { cmd: MotionCmd::Index { input, media, index, target, method, max_side, force, json } } => {
            let (r, code) = retina::motion::index::index_cmd(&retina::motion::index::BuildOpts {
                input,
                media,
                index,
                targets: target,
                method,
                max_side,
                force,
                protect: Default::default(),
            })?;
            if json {
                println!("{r}")
            } else {
                print!("{}", retina::motion::index::text(&r))
            }
            if code != 0 {
                std::process::exit(code);
            }
        }
        Cmd::Motion {
            cmd:
                MotionCmd::Query {
                    input,
                    media,
                    index,
                    request,
                    window,
                    frames,
                    action,
                    occurrence,
                    animation,
                    instance,
                    object,
                    relative_ms,
                    region,
                    critical,
                    include,
                    max_images,
                    max_bytes,
                    out,
                    reindex,
                    target,
                    method,
                    max_side,
                    json,
                },
        } => {
            let o = retina::motion::query::Opts {
                input,
                media,
                index,
                request,
                window,
                frames,
                action,
                occurrence,
                animation,
                instance,
                object,
                relative_ms,
                region,
                critical,
                include,
                max_images,
                max_bytes,
                out,
                reindex,
                targets: target,
                method,
                max_side,
            };
            let (r, code) = retina::motion::query::query(&o)?;
            if json {
                println!("{r}")
            } else {
                print!("{}", retina::motion::query::text(&r))
            }
            if code != 0 {
                std::process::exit(code);
            }
        }
        Cmd::Motion { cmd: MotionCmd::Review { input, media, index, out, top, max_images, max_bytes, json } } => {
            let (r, code) = retina::motion::compare::review(&retina::motion::compare::ReviewOpts { input, media, index, out, top, max_images, max_bytes })?;
            if json {
                println!("{r}")
            } else {
                print!("{}", retina::motion::compare::review_text(&r))
            }
            if code != 0 {
                std::process::exit(code);
            }
        }
        Cmd::Motion {
            cmd: MotionCmd::Compare { before, after, before_media, after_media, before_index, after_index, relative_ms, out, top, max_images, max_bytes, json },
        } => {
            let (r, code) = retina::motion::compare::compare(&retina::motion::compare::CompareOpts {
                before,
                after,
                before_media,
                after_media,
                before_index,
                after_index,
                relative_ms,
                out,
                top,
                max_images,
                max_bytes,
            })?;
            if json {
                println!("{r}")
            } else {
                print!("{}", retina::motion::compare::compare_text(&r))
            }
            if code != 0 {
                std::process::exit(code);
            }
        }
        Cmd::Motion { cmd: MotionCmd::Contract { json } } => {
            let r = retina::motion::compare::contract();
            if json {
                println!("{r}")
            } else {
                print!("{}", retina::motion::compare::contract_text(&r))
            }
        }
        Cmd::Motion { cmd: MotionCmd::Overhead { without, with, json } } => {
            let r = retina::motion::overhead::overhead(&without, &with)?;
            if json {
                println!("{r}")
            } else {
                print!("{}", retina::motion::overhead::text(&r))
            }
        }
        Cmd::Motion { cmd: MotionCmd::Workload { out, seconds, fps, size, record, build, json } } => {
            let (w, h) = size
                .split_once('x')
                .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
                .ok_or_else(|| retina::motion::validate::UsageError("--size is WIDTHxHEIGHT".into()))?;
            let r = retina::motion::overhead::workload(&retina::motion::overhead::WorkloadOpts { out, seconds, fps, width: w, height: h, record, build })?;
            if json {
                println!("{r}")
            } else {
                println!("{}", r["out"].as_str().unwrap_or(""))
            }
        }
        Cmd::Motion { cmd: MotionCmd::Validate { input, media, timeline, json } } => {
            let (r, valid) = retina::motion::validate::validate(&retina::motion::validate::Opts { input, media, timeline, pinned: None })?;
            if json {
                println!("{r}")
            } else {
                print!("{}", retina::motion::validate::text(&r))
            }
            if !valid {
                std::process::exit(3);
            }
        }
    }
    Ok(())
}
