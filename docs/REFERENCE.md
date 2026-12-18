# Retina reference

Retina has two front ends:

- **The FFmpeg command line.** `retina` takes `ffmpeg`'s arguments and `retina probe` takes
  `ffprobe`'s. See [encode, cut and export](#ffmpeg-command-line-encode-cut-and-export),
  [compose, overlay and transitions](#ffmpeg-command-line-compose-overlay-and-transitions) and
  [audio](#ffmpeg-command-line-audio). The [agent skill](../skills/retina/SKILL.md) lists the
  filters with tested recipes, and `retina -filters` prints them.
- **The native commands** of Retina 0.7: `analyze`, `sheet`, `inspect`, `info`, `audio`, `qa`
  and the editing commands. The sections below document them first.

Commands, formats, output and limits. Run the examples in the [4K download directory](FOOTAGE.md). Every command also has `--help` with examples.
Exit status: 0 success, 1 the run failed, 2 the arguments were wrong, 3 `qa` found a FAIL.
With `--json` a failure is printed on stdout as `{"error": "..."}`. Status 2 is what the
argument parser refuses before anything runs: an unknown option, a missing argument (also the
video path, as in `retina info --json`), a value of the wrong type or outside a range the
option declares; its JSON has `"usage": true`. A value that only the command can judge (a
`--crop` outside the frame, a `--frame` past the end, a file that does not exist) is status 1.

## Input formats

| | |
|---|---|
| Containers | MP4, MOV, M4V (edit lists, fragments, `tkhd` rotation); WebM and MKV, including live recordings with unknown-size segments and clusters, no cues and no duration (Chrome MediaRecorder, Playwright `recordVideo`), laced audio, and files cut off mid-cluster |
| Video | H.264 (8-bit 4:2:0, any profile, B-frames, open GOPs); HEVC Main and Main 10 (4:2:0 and 4:4:4, open GOPs with RASL pictures); VP8 (alt-ref frames); VP9 profiles 0-3 (8/10/12-bit, 4:2:0 to 4:4:4); AV1 (8/10/12-bit, film grain applied) |
| Audio | AAC, MP3, Opus, Vorbis, FLAC, ALAC, PCM; `retina audio` also reads WAV, MP3, FLAC and Ogg files |

Decoders: libavc and libhevc (H.264 and HEVC, Android's C decoders, on Linux and macOS, x86-64 and AArch64; OpenH264 and `rust_h265` on Windows, and `rust_h265` for the HEVC streams libhevc does not take: 4:4:4 and 12-bit), libvpx (VP8 and VP9 on Linux and macOS built natively; `vp8-decoder`, `rusty_vp9` and `vp9-mt` on Windows and cross-compiled builds), dav1d (AV1 on x86-64 Linux) and `rav1d` (AV1 elsewhere, and AV1 parsing),
Symphonia (most audio) and libopus. VP8/VP9 with an alpha channel (Matroska AlphaMode 1): with
`-c:v libvpx-vp9` or `-c:v libvpx` before `-i`, as FFmpeg, the BlockAdditional stream is decoded
too and the frames carry alpha (RGBA inside Retina, FFmpeg's yuva420p; rawvideo and NUT outputs
write yuva420p, PNG writes RGBA; `alphaextract` gives the alpha as gray). Without `-c:v` the alpha
is ignored, as FFmpeg's native decoders do. The MP4 and Matroska demuxers and the MP4 muxer are
Retina's own. High bit depths and 4:2:2/4:4:4 are brought to 8-bit 4:2:0 for analysis. In FFmpeg
commands too a picture is 8-bit 4:2:0: an encoded output of a richer source prints one warning line, and
raw bytes (`rawvideo`, `framemd5`, `md5`, `nut`) need `-pix_fmt yuv420p`, or the command exits with
69.

[Decoder test fixtures](../crates/retina/tests/fixtures/README.md) cover high bit depths,
chroma conversion and frame timing.

Unsupported input (H.264 High 10, 4:2:2 or interlaced; HEVC 4:2:2; MPEG-4 Part 2; Theora;
G.711 audio; AVI; MPEG-TS) is reported as
`{"error": "...", "unsupported": {"kind": "video", "detected": "theora"}}`; text that `burn`
cannot draw as `"kind": "glyph"` (see **Burnt text**).

**Phone videos.** The rotation in the MP4/MOV track matrix (90°, 180° or 270°) is reported as
`rotation_deg` by `info` and applied to every frame: `analyze`, `inspect` and `sheet` show the
picture upright; `convert` and `burn` write an upright file; `trim`, `concat` and `mux` copy the
matrix with the packets. A mirrored matrix (some front cameras) is reported as `mirrored` and
flipped left to right. Matroska's `ProjectionPoseRoll` is ignored.

## `retina analyze <video> --out <dir>`

Finds what changed and writes overview sheets, crops and `manifest.json`. The overview depends
on the video: a contact sheet of the shots (`shots[]` is the cut list) for edited video, a
transcript of the scrollback for a terminal or chat that streams text, a tile per settled screen
for an app recording, or evenly spaced moments. Colour flashes (a magenta missing texture, a red
error banner) and objects that pop in mid-screen are their own event kinds.

| Option | Default | Meaning |
|---|---|---|
| `--budget-tokens <n>` | 4000 + 60 per second, at most 12000; on a short clip, no more than one frame per second costs | Upper limit for the images plus the manifest text, used as given. Minimum 800. |
| `--profile auto\|ui\|talk\|gameplay\|general` | auto | Kind of video. `auto` measures the video and chooses. `talk` (also `presentation`) is a talk with slides: see [Presentations](#presentations). |
| `--scan auto\|full\|keys` | auto | How much to read. `full` reads every frame (events, exact cuts, stutters); `keys` reads only the key frames (plus a frame now and then where they are far apart): seconds instead of minutes on a long video, with contact sheets of those frames and no events, exact cuts or stutters. `auto` is `keys` from 15 minutes on (unless `--motion`, `--profile ui` or `--profile gameplay`), `full` below. |
| `--motion` | off | Block-matching motion estimator with camera compensation: slower (3-7x), for moving-camera footage. |
| `--cost-model pixel\|fixed\|patch\|qwen4` | pixel | How your model prices images (`pixel` is proportional to pixels). |
| `--extract-wav <file>` | - | Also write the audio as a 16-bit WAV. |
| `--json` | off | Print the manifest on stdout. |
| `--brief` | off | With `--json`, print a compact first read. The full index stays in `manifest.json`. |

Use one `--out` directory per video and per run: a new run removes the images of the previous
one.

**First read.** Run `retina analyze food24.webm --out out --json --brief`. Open the
files in `read_first` relative to `out_dir`. The response includes `summary`, `profile`,
`duration_s`, `image_tokens` for the recommended images, `sheets_total`, and up to three
`top_events` with recommended images ranked first. `times_s` maps recommended sheet names to
tile or transcript times and `from_s` gives slide starts. When available, the response also
includes `title_window`, `coverage`, `uncovered`, the longest listed stutter and audio peak,
mute and clipping information. Coverage describes the full set of images. Read the full
index for other sheets, event boxes, exact frames, audio spans and warnings.

Under the pixel cost model a wide timeline with event crops can have a 1200 px preview.
The brief substitutes it for the full timeline and retains every recommended native crop.
The full index lists that alternative under `brief_preview`. The full payload estimate
covers the original sheet and the brief image estimate covers the preview. Each read
uses one copy. Transcripts stay at native size.

**The budget.** Without `--budget-tokens`, on a clip so short that one frame per second costs
less than the default, Retina holds its spending to that cost (800 tokens at least) and says so
in `notes`. `retina info` prints that figure as `retina_budget`: the limit `analyze` starts
with, worked out from the length and the frame size before the video is analyzed
(`retina_budget_source` is `default` or `given`, `retina_budget_basis` spells out the rule).
It is a starting point, not a promise: when the manifest text alone needs more than a default
limit, `analyze` raises it and says so in `notes`, and `tokens.budget_effective` in the
manifest is the limit that was used. A budget you give is used as given, also above that cost;
one under 800 is refused by `info` and `analyze` alike, and one too small for the manifest text
stops `analyze` with the budget to ask for. `tokens.budget` is the budget asked for (yours, or the
default); `tokens.budget_effective` is the one the run was fitted into, and
`estimated <= budget_effective` always holds. What does not fit is dropped in this order:
events without an image, the `units` key, crops, the lists of the `audio` section (their
`_total` counts stay), a shot list of more than 64 shots (moved to `shots.json` in the output
directory; `shots_total` and `shots_file` stay), all sheets but one. The last sheet is never
dropped: when it does not fit, one smaller sheet with fewer (down to 4) and narrower tiles,
evenly chosen from all the sheets, stands in for it. When the overview is cut down, a note
names the `--budget-tokens` that shows every tile. The saving never makes a clip impossible to analyze:
when the manifest text alone (a long shot list, say) needs more than the held default, the
effective budget grows to what it needs and a note says so. With a budget of your own that is
too small, the run fails with `could not fit this video into N tokens ... Run again with
--budget-tokens M`, and `M` is a budget that was fitted before it was printed.

The manifest lists at most 8 spans of `audio.silences` and of `audio.active_segments`, the
longest ones, in time order; `silences_total` / `active_segments_total` count them all,
`longest_silence_s` is the longest silence, and `retina audio <video> --json` lists them all.
`retina info --json` summarises them the same way; `--audio-lists` prints every span.

Selected fields from `out/manifest.json` for the recipe, keeping only shot 9.

```json
{
  "summary": "32 shots, 1 pop-in in 67.9 s. 105 runs of repeated frames (107 frames).",
  "profile": "gameplay",
  "tokens": {
    "budget": 8076,
    "budget_effective": 8076,
    "estimated": 6727,
    "ffmpeg_1fps": 125392,
    "ffmpeg_1fps_frames": 68,
    "images": 4507,
    "manifest": 2220
  },
  "read_first": [
    "sheet_01_shots.png",
    "sheet_03_shots.png",
    "000_crop_e1_51134ms.png"
  ],
  "shots": [
    {
      "end_s": 16.6,
      "frame_range": [
        312,
        398
      ],
      "id": 9,
      "rep_t": 14.222,
      "start_s": 13.013
    }
  ]
}
```

Image files are in `out_dir`; an event's `image` and an image's `file` are the same name.

**Times and frames.** Times are seconds from the first frame, rounded to the millisecond (the
tiles of a sheet, `tiles_t_s` and the labels burned into them, to 10 ms). `end_s` is exclusive:
the start of the first frame after the change. To account for rounding, a time within half a
millisecond of a frame start selects that frame. With that
rule each printed `t_s`, `start_s` and `end_s` selects the frame it was printed for in
`inspect --at`, `inspect --window`, `sheet --window` and `trim --start/--end`, as long as
frames are more than a millisecond apart. The same moments are also given as frame numbers,
which are exact at any spacing: `frame_range` is `[first, end)` (the end excluded, like
`end_s`), and `frame`, `panels_frames`, `tiles_frames`, `blocks_frames` are single frames,
counted from 0 in presentation order. They go into `inspect --frame <n>`,
`inspect --frames <first>..<end>`, `sheet --frames <first>..<end>` and
`trim --start-frame <first> --end-frame <end>`. A frame number stays a frame number all the way
to the decoder (it is never turned into a time and looked up again), so it selects that frame
also on a recording whose frames are a fraction of a millisecond apart. An event's
`start_s`..`end_s` is the interval in which the change was detected, which can be shorter than
the thing's life on screen.

**Every range is half-open.** `frame_range`, `--frames a..b`, an event's `start_s`..`end_s`,
`--window a..b` of `inspect` and `sheet`, and `trim --start/--end` all hold their start and
stop before their end: `--window 0.20..0.28` on a 25 fps clip is frames 5 and 6, the same two
frames as `--frames 5..7` and as `trim --start 0.20 --end 0.28`, and the `window` each command
prints (`start_s`, `end_s`, `frame_range`) can be passed to any of the others. `end_s` is where
the first frame after the range starts, or the end of the video. Two things differ at the
start, by design: a window starts with the frame on screen at its start time (`--window
0.21..0.28` still shows frame 5), while a cut starts with the first frame that begins at or
after it (`trim --start 0.21` begins on frame 6), because a cut cannot begin part-way through
a frame. A window of no length (`--window 1.5..1.5`) is the one frame on screen then.

**Optional keys.** `events[].image`, `where` and `score` are present only when an image was
written for the event; `bbox_xywh` is absent on
picture-wide events (`scene_change`, `global_motion`); `persistent`, `color` and `count` only
when they apply. `title_window` is present on a talk with a likely opening title card;
`coverage` and `uncovered` when something has no tile ([What has no picture](#what-has-no-picture)).
`shots` is present on video with cuts, `audio` only when the video has an
audio track (`retina info` prints `"audio": null` instead), and `units` unless a tight budget
dropped it. `tokens.manifest` estimates the manifest's own text, which the
model reads too; its two absolute paths (`out_dir`, `video.path`) count as 64 characters each,
so the directory you run in does not change the estimate or what is selected.

## `retina sheet <video> [--window <start>..<end> | --frames <first>..<end>] [--crop <x,y,w,h>] --out <file.png>`

Many moments of a time range, or of one region, in one image: tiles evenly spaced in time, each
with its time burned in. A window longer than its tiles is sampled, so a two-frame event can
fall between two tiles; `--frames` with a range no longer than the tiles shows every frame.

```sh
retina sheet Xx-5LK-nin8.webm --frames 287..290 --cols 3 --rows 1 --out segovia.png --json
retina sheet traffic42.webm --frames 162..167 --crop 2260,820,470,300 --cols 5 --rows 1 --out beacon.png --json
```

## `retina inspect <video> --at <seconds> | --frame <n> [--window <start>..<end> | --frames <first>..<end>] [--crop <x,y,w,h>] --out <dir>`

Exact frames, or one region of them, at native resolution. `--scale 2` enlarges small text. A
window reports which frames repeat the previous one. `--stats-only` measures every frame of the
window and writes no image: where the picture jumped, where a new colour appeared (with its
box), which frames repeat; each anomaly has its `t_s` and its `frame`.

```sh
retina inspect Xx-5LK-nin8.webm --frames 0..451 --stats-only --json
retina inspect food24.webm --frame 312 --crop 2640,1160,1160,740 --out lentils --json
```

## `retina info <video>`

Duration, frame rate, size, codec, key frames, what one frame per second would cost in tokens,
and the audio summary. It reads the container and decodes only the audio. `duration_s` here
(and in `analyze`, `inspect` and `qa`) is the start of the last frame plus one frame interval
at the nominal rate; on a clip that `trim` ended part-way through a frame it is therefore up
to one frame longer than the file's own timeline, which the editing commands report.

```text
$ retina info wildlife2.webm
  3840x2160 @ 59.94 fps, 34.168s, 2048 frames, vp9 (yuv420p)
  key frames: 16 (one per 128.0 frames)
  tokens (pixel cost model): ffmpeg fps=1 -> 35 frames, ~64540 tokens; retina starting budget 6050 (10.7x fewer)
  budget: default: 4000 + 60 per second, at most 12000 (one frame per second would cost 64540); `analyze` raises it, and says so in its notes, when the manifest text alone needs more
  audio: opus 48000 Hz, 2 ch, rms -29.1 dBFS, peak -10.3 dBFS, 0.0% silent
```

The one-frame-per-second token estimate rounds duration up. Actual frame counts
can differ with the sampler's rounding policy.

## `retina audio <video> [--wav <out.wav> --rate 16000 --mono]`

`rms_db`, `peak_db`, `silent_pct`, `is_muted`, `silences` (`[[start_s, end_s]]`, below -50 dBFS
for 0.3 s or more), `active_segments`, `peaks`, `clipping_count`.
Times count from the first video frame; `offset_s` says where the audio track starts against
it.

- **Loudness** is measured in 10 ms windows. `rms_db` and the silence test use the mean of the
  channels' energies (what FFmpeg's `astats` calls the overall RMS), not the level of their
  mono mix: a stereo track whose channels are in opposite phase is as loud as each channel,
  not silent. With 2 to 8 channels, `channel_rms_db` lists each channel and `mono_rms_db` the
  mix (far below `rms_db` when the channels cancel). `peak_db` is the largest sample of any
  channel.
- **Silences** are runs of windows below `--silence-db`, each end then placed to the sample
  (the quiet samples that end the window before the run and start the window after it belong
  to it), that last at least `--min-silence`, compared in samples: a gap of exactly 0.3 s
  counts wherever it starts, also between two window boundaries. A silence shorter than two
  windows (20 ms) that holds no whole window is found only when it crosses a window boundary.
- **`clipping_count`** counts runs of 3 or more consecutive samples of one channel at or above
  -0.5 dBFS. A run of 1 or 2 such samples is not counted; `clipping_at_s` gives the start of
  up to 20 of them.
- **Ogg Opus** files end at the final granule position of the stream: the padding of the last
  packet is not sound.
- **Memory.** The samples are not kept while measuring, but one RMS, one peak and two counts of
  quiet samples are, per 10 ms window: 100 windows a second at 16 bytes, about 5.8 MB per hour
  of audio. That is streaming with
  memory that grows slowly with the duration, not constant memory.
- **WAV.** `retina audio --wav out.wav` writes 16-bit PCM at the track's own rate and channel
  count; `--rate` resamples and `--mono` mixes down (`--rate 16000 --mono` for Whisper).
  `retina analyze --extract-wav out.wav` writes the track at its own rate and channel count and
  has no resampling options. For a 16 kHz mono file, use
  `retina audio food24.webm --wav recipe.wav --rate 16000 --mono`. Neither replaces the input, and audio that would not fit a
  WAV (4 GiB) is refused.

The same `audio` section is in `info` and in the `analyze` manifest (there with its two span
lists cut to their first 8 entries, and absent when there is no audio track).

## `retina qa <video>`

`status` is `PASS`, `WARN` or `FAIL`; `issues[]` names each problem with `start_s` and `end_s`:
black gaps (fail from 3 s), freezes and judder, one- or two-frame whole-picture flashes, missing,
muted or clipping audio, silent gaps, audio/video duration mismatch (fail from 1 s), and an
audio track that starts more than 40 ms before or after the first frame (`audio_offset`). Exit
status 3 on FAIL, so `retina qa wildlife2.webm && publish` works in a script. `--require-audio` makes a
missing track a failure; `--no-audio` skips the audio checks. `qa` is a render check: a local
2-frame glitch is `analyze`'s job.

`--repeat-details` (also on `analyze` reading every frame and `inspect --stats-only`) adds a
`repeat_details` object that tells exact copies of the decoded samples, pictures that return,
near-identical changes and the stutter heuristic apart, with frame ranges and uncapped totals.
Nothing else in the output changes. See [repeat-details.md](repeat-details.md).

## `retina motion validate <session.json | dir | video>`

Development preview of Retina Motion RM-01. No release includes it. The command reads a `motion/0.1` session or a video alone and reports the following without changing any file:

- the media's stored presentation timestamps and time base;
- the declared clock;
- trace coverage;
- animation runs and inputs;
- what stays unknown.

Exit status is 3 when the session is invalid. `--media` pairs a video with a manifest that names none. The format, report and error codes are in [motion-session.md](motion-session.md).

## `retina motion cadence`, `motion overhead` and `motion regions`

These are development previews of Retina Motion RM-02 and RM-03, and no release includes them.

- `retina motion cadence <session | dir | video>` reports timing and recording quality: gaps, holds, alignment from anchors, drift and the causes the telemetry supports.
- `retina motion overhead --without A --with B` compares matched runs with and without recording.
- `retina motion regions <session | dir | video> [--target REGION]... [--reference REGION]` measures, for each pair of consecutive presented frames, from pixels:
  - the global motion: one translation and uniform scale outside the target boxes;
  - each region's own motion and, when both are measured, its residual against the global motion;
  - a target-against-reference differential when it is supported.

  A region is `X,Y,W,H` in media pixels at the first analysed frame, or a manifest `bbox_px` region id. `--method` is `flow` (the default) or `block`. `--frames` and `--max-side` bound the work. `confidence` is support, not accuracy. A box under about 24 px has an unknown (`null`) scale, and so do the ratios derived from it; its box follows its appearance instead. A second coherent layer holding 15 % or more of the global points makes the global motion `ambiguous`, with no residual, since pixels alone do not tell which layer is the background. Exit status is 3 for an invalid session.

The reports, limits and exit statuses of all three are in [motion-session.md](motion-session.md).

## `retina motion index` and `motion query`

These are development previews of Retina Motion RM-05, and no release includes them.

- `retina motion index <session | dir | video>` analyses the recording once and keeps a local, versioned index: the stored timestamps, per-frame activity and transitions, the events of `motion track`, the timing gaps and holds of `motion cadence`, region boxes, and the trace's actions and typed runs placed on the media through anchors. Any change of the media, the manifest, the trace, the analysis settings or the versions makes the index stale.
- `retina motion query <session | dir | video> --out DIR` (or `--request FILE`) chooses moments by time, frames, action, animation run, object or region, and writes original-resolution PNG crops and a small overview within `--max-images` and `--max-bytes` (measured on the encoded files), with the frame, timestamp, crop and reason of each image, what was omitted and why, and the next window to inspect. It reads the index, decodes only the frames it shows, and runs no detector. It refuses a missing, stale, partial, corrupt or incompatible index with exit status 4, unless `--reindex` is given.

The index format, the choice of evidence, the budgets and the exit statuses are in [motion-session.md](motion-session.md).

## `retina motion review`, `motion compare` and `motion contract`

These are development previews of Retina Motion RM-06, and no release includes them. The full contract (JSON schemas `retina-motion-review/1`, `retina-motion-compare/1`, `retina-motion-contract/1`, field semantics, exit statuses and compatibility rules) is in [motion-contract.md](motion-contract.md); `retina motion contract --json` prints it from the binary.

- `retina motion review <session | dir | video> [--out DIR]` ranks the findings of one recording by severity, with animation, object, interval, expected, observed, confidence and an ordered frame strip; with `--out` it writes the evidence images within `--max-images` and `--max-bytes`. It also reports declared, seen, interrupted and never-triggered animations (unknown without a catalog).
- `retina motion compare BEFORE AFTER [--out DIR]` matches the actions, markers and runs of two recordings, compares elapsed time, action-relative geometry and continuity from real presentation times, and says `fixed`, `unchanged`, `new_regression`, `insufficient_evidence` or `incomparable` for each. Exit status: 0 fixed or unchanged, 10 a confirmed regression, 11 insufficient evidence, 12 incomparable, 1 operational error, 2 bad arguments, 3 an invalid session. A missing event, an unobserved window, a capture gap, poor alignment or an incomparable pair is never read as a fix.

## Editing: `trim`, `concat`, `mux`, `convert`, `burn`

| Command | What it does |
|---|---|
| `retina trim <in> --start S --end E -o out.mp4` (alias `clip`; or `--start-frame A --end-frame B`) | Frame-exact cut: the frames that start at or after `S` and before `E` (a time within half a millisecond of a frame's start means that frame; frame numbers are exact, the end excluded). An H.264 cut that needs hidden references re-encodes only the pictures outside its whole GOPs (smart cut, below). Other codecs can retain hidden references in an MP4 edit list. The audio starts on the sample of the first frame shown (audio modes below). `--snap-keyframe` starts on the key frame instead. WebM/MKV input is copied into MP4. |
| `retina concat a.mp4 b.mp4 ... -o out.mp4` | Copies compatible video packets when safe. H.264 clips with different parameter sets are copied into one `avc3` track; H.264 with hidden references uses one continuous encode. The sound of every clip is decoded onto one timeline and written once (audio modes below). VP8 and VP9 clips count as the same video settings when their profile, bit depth and chroma agree (a WebM and Retina's MP4 copy of it join). Clips with a different pixel aspect ratio are refused. The error names what differs. |
| `retina mux <in> --audio <file> -o out.mp4` / `--strip-audio` | Adds, replaces or removes the audio; the video is copied. An MP4/M4A/MOV track that fits the video whole is copied, except PCM and ALAC, which are always written as FLAC; anything else (a longer track, WAV/MP3/FLAC/OGG) is cut to the video and written as FLAC. A whole file that fits keeps every sample, its last one included. An MP3's encoder delay and end padding (its Xing/Info LAME tag, read where FFmpeg reads it: right after the ID3v2 tags) are removed before anything is measured or cut, as FFmpeg removes them (audio past the tag's frame count, as in files joined end to end, is kept); an MP3 without that tag keeps every decoded sample. A float sample that is not a number is refused as damage. `--audio-mode` chooses another mode, `--bitrate` the Opus rate. |
| `retina convert <in> -o out.{mp4,gif,webp} [--width W] [--height H] [--fps N] [--speed X]` | Re-encodes with OpenH264 (`--qp`, default 20), or writes an animated GIF or WebP. Non-square pixels become square pixels of the displayed shape. Audio kept at speed 1 (copied when the source track fits whole and is not PCM or ALAC, FLAC otherwise), dropped otherwise. |
| `retina burn <in> --srt subs.srt [--watermark <text or logo.png>] -o out.mp4` | Burns SubRip subtitles and a text or PNG watermark (`--position`, `--opacity`). Overlays are drawn for the time of each output frame, so a cue that starts and ends while a screen recording holds one picture is still shown. Text is drawn with the bundled DejaVu Sans Mono, left to right: see **Burnt text** below. Audio as in `convert`. |

Every editing command prints the result (`frames`, `duration_s`, size, `audio`); `--json` gives
it as JSON, with how it made the picture and the sound:

| Field | Values |
|---|---|
| `video_mode` | `copied` (packets copied), `smart` (H.264: the pictures at the edges encoded again, the whole GOPs between them copied; `reencoded_frames` and `copied_packets` count them) or `reencoded` (every picture encoded with OpenH264) |
| `audio_mode` | `copied` (the source track's packets, unchanged), `flac`, `opus`, `pcm`, or `none` (no audio track in the output; `notes` says why when the input had one) |
| `reencoded` | `true` unless every video packet was copied (`mux`: `reencoded_video`) |

**Video.** An H.264 cut whose pictures need references the cut excludes is a smart cut: the
pictures before its first whole GOP and after its last one are encoded with OpenH264 at QP 16
on the source's picture schedule (holds included), and the whole GOPs between them are copied.
A cut with no whole GOP is encoded entirely. The output is one `avc3` track: every key frame
carries its parameter sets, so the encoded (Constrained Baseline) and the copied pictures each
decode with their own. `concat` copies H.264 clips with different parameter sets the same way.
The display shape is kept: coded size, pixel aspect ratio (in the SPS and a `pasp` box) and
rotation matrix, with the track size in `tkhd` stated before the rotation, as ISO/IEC 14496-12
asks. Encoded pictures are lossy, take time, and have the same encoder size and memory limits
as `convert`. A copied cut of another codec can still contain hidden material. Do not use
packet copying for redaction.

**Pixel shape of WebM and MKV.** A Matroska track's shape is read from DisplayWidth and
DisplayHeight (in pixels, centimetres, inches or as an aspect ratio; an unknown DisplayUnit is
ignored), relative to the picture less its PixelCrop fields, as libavformat reads it. A track
that states neither takes the pixel aspect ratio of its H.264 parameters, as an MP4 track
without `pasp` does (libavformat reads such a Matroska track as square pixels; Matroska
writers, FFmpeg's included, state the display size whenever the pixels are not square); VP9
and AV1 state none (their render size is not used). `convert` and
`burn` write the displayed shape in square pixels; `trim`, `concat` and `mux` keep the ratio in
`pasp` (written as 1:1 when the container says square pixels and the stream does not), in the
encoded SPS and in `tkhd`, and `concat` refuses clips whose ratios differ.

**Burnt text.** Subtitles and text watermarks are drawn with DejaVu Sans Mono (bundled, 343 KB),
left to right, one glyph per character with no shaping. It covers Latin (not every
precomposed Vietnamese letter), Greek, Cyrillic, Armenian and Georgian, with common
punctuation, currency, arrow, maths and box-drawing symbols. Before anything is decoded,
`burn` checks every character: one the font does not have (Chinese, Japanese, Korean,
Devanagari, emoji, ...), one of a right-to-left script (Hebrew, Arabic, Syriac, Thaana, N'Ko)
or one whose marks must sit on its letters (combining accents such as e + U+0301, which must be
written precomposed as é; Thai; Lao) is refused, nothing is written, and the error names the first such character,
its code point and its cue:
`{"error": "...", "unsupported": {"kind": "glyph", "detected": "U+4F60", "code_point": "U+4F60", "character": "你", "in": "subtitle", "cue": 2, "cue_start_s": 1.0}}`
(`"in": "watermark"` and `cue` null for a watermark). There is no fallback font: CJK fonts
are 10 to 20 MB. Invisible formatting characters the font lacks (zero-width spaces and
joiners, direction marks, variation selectors) and control characters are left out. A
subtitle file that is not UTF-8 is read as Windows-1252.

**Audio modes** (`--audio` on `trim`, `concat`, `convert` and `burn`; `--audio-mode` on `mux`):

| Mode | What is written | Stereo 48 kHz, a minute |
|---|---|---|
| `auto` (default) | The source track's packets when the output plays that whole track unchanged (one stretch of sound from the output's start, no gap, nothing cut off, no other clip); `flac` otherwise. PCM and ALAC tracks are always written as FLAC | as the source, or as `flac` |
| `flac` | The sound decoded to one integer sample timeline (zeros for silence, every clip at the sample its ticks give) and encoded once as FLAC in MP4 (`fLaC`), lossless with respect to that timeline. The sources' rate and channel layout when they agree; otherwise the highest rate, resampled once, and stereo (mono and stereo sources) or a stereo downmix (more channels, below): those steps are not lossless. 16-bit from lossy sources and 16-bit PCM, 24-bit otherwise (32-bit integer and 64-bit float PCM are rounded once to 24 bits, half away from zero; 16-bit exports of them, `audio --wav` and `pcm`, are rounded from that 24-bit reading). STREAMINFO carries the MD5 of the samples. With `auto`, `notes` gives the bytes written and the `opus` alternative | 2.4 MB (two tones) to 6.2 MB (speech and music) |
| `opus` | The same timeline as 48 kHz mono or stereo Opus (`mux --bitrate`, 128 kb/s). Lossy. Audio of 648 samples or less is written as FLAC, with a note | 0.96 MB |
| `pcm` | The same timeline as 48 kHz 16-bit PCM (`ipcm`): exact for 48 kHz 16-bit sources, resampled and rounded otherwise; large, and Firefox does not play it | 11.52 MB |

Chromium 159 and Firefox 162 play FLAC in MP4. Safari supports FLAC in MP4 on paper, but this
release was not tested on Apple hardware (Linux WebKit is not Safari). Rates above 65535 Hz keep
their rate: the sample entry states the greatest whole division that fits (48000 for 96 kHz)
and STREAMINFO and the media timescale the real one, as the FLAC-in-ISOBMFF mapping asks.
Opus priming is stated in the edit list only: Chromium and Firefox discard `PreSkip` on top of
the edit, so `PreSkip` is 0, and Chromium, Firefox and FFmpeg all start on the first sample.

A jump of more than 0.1 s in an audio track's timestamps (a recorder whose sound stopped while
its picture went on, such as a suspended Web Audio source in MediaRecorder) is not kept when
the sound is decoded: the sound after it follows the sound before it, early against the
picture. `notes` says so, with how long and where (in the file's own timestamps). Only a
jump before the end of the cut is reported. A copied track keeps its timestamps.

`duration_s` is the length of the output's video timeline, from its edit list: a cut that ends
part-way through its last frame (`--end 0.3` at 24 fps: 8 frames) reports 0.3, not 8 frame
intervals. On variable-rate recordings, a picture holds through the next distinct
presentation time, subject to the cut and source edit boundaries. The final hold
counts toward the duration used by `convert` and `burn`, even for a one-picture cut.
`trim` also prints `frame_range`, the source frames it kept.

**One clock, 720,000 ticks a second.** That is the MP4 movie timescale Retina writes, and
every edit's length is a whole number of its ticks: 15 to a 48 kHz sample, 720 to a
millisecond, a whole number to a frame at 24, 25, 30, 50, 60 fps and their NTSC forms. A cut
therefore keeps every sample of its sound (one 24 fps frame of 48 kHz audio is 2,000 samples,
and a one-frame cut holds 2,000), a frame that lasts 0.4 ms keeps its 0.4 ms, and `concat`
counts ticks in one running total that both tracks are laid on: 100 clips of 1,999.667 ms end
with picture and sound the same length, to the sample. Lengths that are not a whole number of
ticks (44.1 kHz sound, unusual timescales) are rounded down by less than a tick (1.4 µs).
Two frames closer together than a tick cannot be told apart on such a timeline: a cut that
would have to end between them is refused (`the output would show N frames instead of ...`)
and nothing is written. MP4 `convert` and `burn` schedule frames at the output rate
and adjust the final frame's duration to end at the source duration divided by speed.
For example, a 45 ms cut converted at 25 fps holds its second picture for 5 ms.

`concat` uses 720,000 ticks per second for video media even when all inputs share
a coarse clock. It carries fractional movie ticks across joins and reserves separate
composition ranges for all packets, including hidden reference frames. It rounds decode and composition timestamps independently and checks the displayed
frame times and track ends after writing. It aligns the first displayed
picture of each independent edit relative to the first included packet in decode order.
Trimming across an existing join recomputes this alignment, including hidden references
around a long hold. The audio reader discards decoded padding
beyond the declared length of short MP4 AAC and Opus packets, including at internal joins.

QA warns about cumulative drift from readers rounding each video edit to media ticks
(`edit_clock_drift`). The optional [playback test](../crates/retina/tests/PLAYBACK.md) checks 100 short
cuts with FFmpeg and single-threaded GStreamer. Buffered decoders can stall on short edits.
GStreamer may emit duplicate buffers near edits. Chromium can increase its reported
duration when reading hidden packets. For example, two one-second cuts played
through the correct last picture at 1.96 s, while Chromium 159 reported 2 s at
load, 2.08 s after seeking and 3.20 s after linear playback. Use `convert` to
flatten edits when browser duration matters. This re-encodes the video.

**Why the audio is written again.** A copied compressed track that starts or ends inside a
packet, restarts its decoder at a join or starts with an empty edit depends on how each
reader handles priming and edit lists, and they differ: Firefox played 16-bit PCM joins as
silence, Chromium dropped the only sound after a leading mute, and both browsers skipped an
Opus opening twice. So only a whole, unchanged track is copied. Everything else is decoded
with each source's own priming and edit list, placed sample for sample (silence as zeros, no
empty edits, nothing past the cut) and encoded once. A FLAC track has no priming or padding:
it holds exactly the samples of the cut, and readers start and end on them. Opus and PCM use
the same timeline. Copying can work even when decoding cannot (some multichannel AAC
configurations, multichannel Opus, 32-bit FLAC): such a track can be copied whole, but a cut
or join that needs its sound fails before writing. Supply decodable sound with `mux --audio`, or explicitly
remove unwanted sound with `retina mux food24.webm --strip-audio -o silent.mp4` before joining.

**More than two channels.** FLAC keeps 3 to 8 channels when every source has the same layout
and it is one FLAC implies (WAVE order: 3.0, quad, 5.0, 5.1, 6.1, 7.1). Otherwise, and for
Opus and PCM, Retina uses the decoder’s speaker positions or the MOV PCM `chan` layout when
mixing to stereo, and to mono for `audio --mono --wav`.
Supported layouts include 2.1, 3.0, 3.1, quad, 4.1, 5.0, 5.1, 6.0, 6.1, 7.1, 7.1(wide) and octagonal. Front left and right
stay on their sides. Centre and surround gains are 0.707, back centre contributes 0.5 to
each side, and a known LFE is omitted. Gains are normalized to prevent clipping at full
scale. With unknown positions, Retina assumes the first two channels are left and right,
includes every remaining channel on both sides and warns in `notes`. Mono averages the
resulting pair. Packet copies preserve the original channels.

## FFmpeg command line: encode, cut and export

`retina <ffmpeg arguments>` writes files the way `ffmpeg` does. The rows below are proven
against FFmpeg 8 by `scripts/compat.sh --family C` (task rows 6 edit, 9 encode a render,
13 export).

**Inputs for renders.** `-framerate N -i f_%04d.png` (also `-start_number`,
`-pattern_type glob -i 'f_*.png'`), `-f image2pipe -vcodec png|mjpeg -i -` (concatenated
PNG or JPEG files on stdin, as HyperFrames streams them), and
`-f rawvideo -pix_fmt rgba|bgra|argb|rgb24|bgr24|gray|yuv420p -s WxH -framerate N -i -`.
Sequences are decoded on several threads. `image2pipe` also writes concatenated pictures.
Check `retina -formats` for input (D) and output (E) support. `retina -encoders` and
`retina -h encoder=NAME` describe the encoders in this build. `libx264rgb` is unavailable. NUT is an output
format here. Only `retina probe` reads it as input.

**H.264 (`-c:v libx264`, `h264`, `libopenh264`).** Retina encodes with OpenH264 (BSD):
Main profile with CABAC (`-profile:v baseline` gives CAVLC), no B-frames, one slice per
thread. `-crf N` is a constant quantiser N + 3 (the same PSNR as x264's CRF N on the test
clips), `-qp N` is N, `-b:v` with `-maxrate`/`-bufsize` is OpenH264's bit-rate control, `-g`
the key frame interval (default 250, as x264), `-preset` one of OpenH264's three efforts
(`veryfast` and faster, `faster` to `medium`, slower). `-force_key_frames`, `-level`, and the
`keyint` and colour keys of `-x264-params` are applied; `-tune` and x264's other knobs are not,
and the command says so ([options](#ffmpeg-command-line-options-without-effect-and-refused-ones)).
`-crf` must be finite and in the range from -1 to the maximum 32-bit float.
OpenH264's quantiser is limited to 0–51 after rounding. VP8 and VP9 reject CRF above 63.
Files always have the index in front (`-movflags +faststart` is the default).

**Tags.** The title, artist, comment and other tags of the first input are kept (read from MP4,
Matroska, MP3, FLAC and WAV), and so are each stream's language, title (Matroska), handler name
(MP4) and other tags (Matroska, Ogg). `-map_metadata -1` drops them, `-metadata key=value` sets
one and `-metadata key=` removes it. They are written to MP4, M4A, MKV, WebM, WAV (`LIST INFO`),
FLAC and Ogg under the keys each format has, the same as FFmpeg's: WAV has no place for an album
artist, MP4 tracks for a title. Track `creation_time` is not written. Chapters are not read
or written.

### Streams

Every stream of an input is known: `retina probe` lists them all, numbered as FFmpeg does. What an
output gets is FFmpeg's choice: without `-map`, the stream marked as default or else the largest
picture and the most channels; in MKV and WebM also a text subtitle; an unnamed output of
`-filter_complex` goes to the first file. With `-map`, the tracks come in the order of the maps.

Retina reads the first video and the first audio track of a file, and writes one of each. When
FFmpeg would write another one (`-map 0` on a file with two audio tracks, a subtitle in MKV, the
cover picture of an MP3 in FLAC or M4A), the command stops with exit 69 and names the stream.
Leave it out: `-map 0:v:0 -map 0:a:0`, `-vn`, `-an`, `-sn`. A track without samples is skipped.

Stream specifiers are the same in `-map`, in filtergraph labels and behind options (`-crf:v:0`,
`-metadata:s:1`): an index, a type (`v`, `V`, `a`, `s`, `d`, `t`), a type and an index, `u`, and
for inputs `m:language:eng`, `m:title:X` and `i:ID`. Programs, groups and dispositions are refused
with 69. An option whose specifier names no stream of the output is not applied, and a warning says
so. An unqualified `-c` applies only to the selected streams. For example, with `-an` or
`-map 0:v`, `-c libx264` selects only the video encoder.

### Stream copy

`-c copy` writes `.mp4`, `.m4a` and `.mov` from MP4, MOV, MKV and WebM: whole, cut with
`-ss`/`-sseof`/`-t`/`-to`, joined with `-f concat` or repeated with `-stream_loop N`, with or without
its sound, or the picture of one file with the sound of another. `-vn -c:a copy` copies the sound
alone. `-c:a copy` beside an encoded picture, and `-c:v copy` beside an encoded or filtered sound
(`-c:v copy -af loudnorm`, `-map 0:v -map 1:a -c:v copy -c:a aac -shortest`), copy that track.
A single command can copy one file and encode another, for example
`retina -i in.mp4 -c copy saved.mp4 -vn sound.m4a`. Reports list both outputs in order.

A cut keeps the intersection of the input and output time windows. An output seek
moves the start within the input window and cannot extend its end. For example,
`-t 2 -i in.mp4 -ss 1 -t 5 -c copy out.mp4` keeps the interval from 1 to 2 seconds. This also applies
to `-c:a copy` with encoded video. A negative output seek starts both tracks at the
input window's start and keeps the requested end. If `-t` and `-to` are both set
on the same input or output, `-t` wins.

On MKV and WebM, a copied picture can start at the requested cut rather than the next
key frame. Copying AAC alone from MKV can trim priming samples that FFmpeg retains.
Vorbis from WebM to MP4 can fail the read-back check and leave no output.

Retina exits with 69 for these combinations.

- Stream copy into formats other than MP4, M4A or MOV, or cutting or joining audio alone.
- Stream copy with both `-copyts` and a time cut. Omit `-copyts` or re-encode.
- `-shortest` with two copied streams or with `-c:a copy` beside encoded video.
- `-frames` or `-fs` on a fully copied output or with `-c:a copy` beside encoded video.
  With encoded video, use `-c:a aac` for these limits. A video frame limit alone
  can leave longer audio. Use `-frames:v 2 -c:a aac -shortest` to end both at two frames.
- `-c:v copy` beside encoded audio with a time cut, `-frames:v`, `-fs` or a soundtrack
  that ends before the copied picture when using `-shortest`.

### Where outputs go

Use `-y` to replace an existing file. With `-n` or neither flag, an existing file stops
the job. Supplying both flags in either order fails before outputs open. Repeating the
same flag is allowed. Overwrite protection includes numbered pictures, `stats_file=`,
`metadata=file=`, `-progress` and `-retina_json`. Choose distinct destinations. An output
cannot be any input, including
a filter script, subtitle, text file or font the graph uses, even through a symlink or hard link.
Numbered picture sequences require regular files. On Unix, aliases of a single pipe
also count as one destination.

Regular files are staged beside their destinations (`.NAME.retina-PID-N.EXT`). Encoding,
report generation and transfers to pipes and devices must succeed before files are published.
If a media output receives no frames or samples, the job fails and leaves previous
files and reports in place. The null muxer accepts an empty result.
With `-y`, each rename replaces one file, keeping its permissions and following symlinks.
Without `-y`, Retina uses a hard link to give the finished file its name. This requires
filesystem support for hard links and protects files created while the job was running.
If publication fails or is interrupted between files, earlier replacements remain.
Bytes sent to streams cannot be recalled. `kill -9` can leave temporary files.

`-progress file:progress.txt` writes a final block ending in `progress=end`. Use
`-progress pipe:1` for stdout. `-retina_json report.json` writes detector events, output
statistics, elapsed time and decoder notes. Both work with `-c copy`. For pure copy the
events list is empty. Stream copy and MP4 with `-shortest` use the finished index
for counts and duration. Null output counts all mapped video streams even when
Retina skips decoding. Numbered image output and image pipes report the combined
size of all pictures written by this job.

`-`, `pipe:1` and `pipe:` are standard output for every format but MP4, which FFmpeg does not write
to a pipe either; `file:NAME` is NAME; devices such as `/dev/null` are written as they are. `-i -`
reads a whole file from standard input: it is kept in the temporary directory until the command
ends (at most 16 GiB), except images, raw video and concat lists, which are read as they come.

Quality per byte against libx264 (`-preset medium`), BD-rate on four 1280x720 clips of the
test corpus (positive: more bits for the same quality):

| Encoder | PSNR | SSIM |
|---|---|---|
| x264 `-preset veryfast` | +10% to +19% | -1% to +14% |
| OpenH264, CABAC, 4 threads and slices (Retina's default) | +30% to +58% | +35% to +102% |
| OpenH264, CABAC, one slice | +27% to +56% | +34% to +99% |
| OpenH264, CAVLC, one slice (`-profile:v baseline`; Retina before) | +48% to +75% | +51% to +124% |

At the same size OpenH264 is about 2 dB PSNR below x264 medium (36.97 against 39.17 dB at
3.5 Mb/s on `wildlife2`). OpenH264's adaptive quantisation, complexity and reference-count
settings changed nothing in these tests. No other permissive H.264 encoder comes close to
x264; for smaller files at the same quality write WebM/VP9.

**WebM and Matroska.** `.webm` (or `-f webm`): VP9 (`libvpx-vp9`, default) or VP8
(`libvpx`) from libvpx (BSD) with Opus audio. VP8 and VP9 encoding is in builds made on
Linux and macOS for their own machine; the Windows binary and cross-compiled ones (the Intel
macOS release) do not have it. `.mkv`: H.264 (default) or VP8/VP9, Opus.
FFmpeg's libvpx options map onto the same library: `-crf` (with `-b:v 0`: constant quality;
no rate given: CRF 32 as FFmpeg), `-b:v`, `-minrate`, `-maxrate`, `-bufsize`, `-deadline`
(`good`, `realtime`, `best`), `-cpu-used`, `-g`, `-row-mt` (on by default), `-tile-columns`,
`-lag-in-frames`, `-auto-alt-ref`, `-qmin`, `-qmax`. Pictures with an alpha channel keep it (VP8 and
VP9, as FFmpeg's `yuva420p`). There is no Vorbis encoder: `-c:a libvorbis` exits with 69; without
`-c:a` the sound is Opus, where an FFmpeg with libvorbis writes Vorbis into `.mkv`. No AV1 encoder (`libaom-av1`, `libsvtav1`, `librav1e` exit with 69). `-c:a aac` in `.mkv` is
AAC (A_AAC with CodecDelay, as FFmpeg).

**Quality.** `ssim` and `psnr` compare their first input with the second (8-bit 4:2:0) as
FFmpeg computes them: the summary line at the end, `lavfi.ssim.*` / `lavfi.psnr.*` metadata
on each frame, `stats_file`. Frames pair by time; when one input ends
first, its last frame repeats (`eof_action`, `shortest`, `repeatlast`, as `overlay`).

**GIF and WebP.** `palettegen` (median cut; `max_colors`, `stats_mode` full or diff,
`reserve_transparent`) and `paletteuse` (`dither` sierra2_4a, bayer with `bayer_scale`,
floyd_steinberg, sierra2, sierra3, burkes, atkinson, heckbert, none; `diff_mode=rectangle`;
`alpha_threshold`), written with their exact colours; a palette for each frame
(`stats_mode=single`, `new=1`) is refused. Transparent pixels stay transparent through them, and in
`.webp`; `split[a][b];[a]palettegen[p];[b][p]paletteuse` works in
`-vf`. Without a palette, each GIF frame gets its own quantised palette.
GIF `-loop` takes -1 (play once), 0 (repeat forever, the default) or 1–65535 repeats. `.webp` is
animated lossy WebP (libwebp). Its `-loop` takes 0 (repeat forever) or 1–65535 (default 1).
For a single still filename, `-update 1` keeps the last picture. With `-update 0` (the
default), a second picture is an error. The boolean also accepts `true`/`false`,
`yes`/`no` and `on`/`off`. `thumbnail[=n]` picks the frame of each batch closest to the
batch's average histogram.

**Output options.** `-t`, `-to`, `-ss` on the output (the decoder stops at the output's
end), `-fs` (an approximate size limit for encoded output),
`-shortest` (see [stream copy restrictions](#stream-copy)), `-map` with specifiers (`0:v:0`, `1:a`, `0:a?`,
negative maps), `-metadata key=value` (MP4 iTunes tags; with
`-movflags +use_metadata_tags` any key, as FFmpeg; Matroska tags), `setparams` and
`scale=in_color_matrix=...:out_color_matrix=...:in_range=...:out_range=...` (what the output options
do not name stays as the picture had it; a change of matrix is within about 3 levels of swscale's,
which rounds through 8-bit RGB). `-copyts` with or without `-start_at_zero`.

**Exact cuts.** `-ss A -i in.mp4 -t D -c copy out.mp4` copies the packets from the key frame
at or before A and hides the pictures before A with the edit list, as FFmpeg does, but the
edit starts on the first frame at or after A, and the sound starts on that same frame
(FFmpeg starts it at A, 1 ms off on the test clip). The copy is lossless and as fast as
FFmpeg's. `retina trim` goes further: it re-encodes the hidden H.264 references at the
edges, so the cut is exact also in players that ignore edit lists. The concat demuxer
(`-f concat -safe 0 -i list.txt`) joins by copy or re-encodes with `-c:v libx264`.

## FFmpeg command line: options without effect, and refused ones

The following categories describe the options tested on the FFmpeg command line:

- **applied**: it does what FFmpeg's does;
- **no effect on the file**: threads, buffers, probing. Accepted without a word;
- **not applied, with a warning**: it steers an encoder that Retina does not have (x264's
  `-tune`) or a detail Retina keeps its own way. The command runs and prints one line at the
  default log level and at `-v warning`: `[retina] without effect here: -tune film, -refs 3`;
- **exit 69**: the requested feature is not implemented. Nothing is written. Unknown FFmpeg
  option and filter names are reported this way. An encoder asked for by name
  (`h264_nvenc`, `libvorbis`, `libaom-av1`) is never another one in silence; `libx264` is the one
  name that means OpenH264 here.

An input of a known format or codec that Retina does not read (AVI, MPEG-TS, GIF, WebP; MPEG-4
Part 2, ProRes, AC-3) exits with 69 too. A damaged file, or one that is no media file, exits
with 1. NUT input is probe-only: `-i` returns 1 and `probe -count_frames` omits `nb_read_frames`.

`-color_primaries` and `-color_trc` tag the stream as asked; FFmpeg 8 ignores them when its
filtergraph says otherwise.

<!-- options table: generated by ff/options.rs -->
| Option | What Retina does | Why |
|---|---|---|
| `-threads` | no effect on the file | threads to use (RETINA_THREADS too); the file does not depend on it |
| `-filter_threads` | no effect on the file | threads; the file does not depend on it |
| `-filter_complex_threads` | no effect on the file | threads; the file does not depend on it |
| `-max_muxing_queue_size` | no effect on the file | a buffer Retina does not have |
| `-thread_queue_size` | no effect on the file | a buffer Retina does not have |
| `-probesize` | no effect on the file | how much FFmpeg reads to guess the streams; Retina reads the index |
| `-analyzeduration` | no effect on the file | as probesize |
| `-stats_period` | no effect on the file | how often progress is printed |
| `-max_interleave_delta` | no effect on the file | interleaving of packets, not their contents |
| `-max_delay` | no effect on the file | MPEG-TS and RTP muxing, which Retina does not write |
| `-muxdelay` | no effect on the file | MPEG-PS/TS muxing, which Retina does not write |
| `-muxpreload` | no effect on the file | MPEG-PS/TS muxing, which Retina does not write |
| `-dts_delta_threshold` | no effect on the file | only for streams whose timestamps jump |
| `-metadata_header_padding` | no effect on the file | padding after the tags, for later edits |
| `-strict` | by value | permission for experimental encoders: very, strict, normal, unofficial and experimental change nothing here |
| `-write_tmcd` | no effect on the file | Retina never writes a timecode track |
| `-pred` | no effect on the file | PNG row prediction: the same pixels in fewer or more bytes |
| `-chroma_sample_location` | no effect on the file | FFmpeg 8 writes the same file with H.264, VP8 and VP9 (measured) |
| `-sc_threshold` | no effect on the file | scene-cut key frames, which Retina does not insert: key frames come every -g frames |
| `-keyint_min` | no effect on the file | the least distance between scene-cut key frames, which Retina does not insert |
| `-err_detect` | by value | how strict decoders are; `explode` is refused |
| `-fflags` | by value | genpts, discardcorrupt, nobuffer, fastseek, autobsf, flush_packets and bitexact change nothing here; the others are refused |
| `-flags` | by value | global_header, bitexact, cgop (key frames start closed groups here), low_delay and output_corrupt change nothing here; the others (interlaced coding, gray, qpel...) are refused |
| `-flags2` | by value | fast and local_header change nothing here; the others are refused |
| `-seek_timestamp` | by value | -ss as an absolute timestamp is refused (0, the default, is accepted) |
| `-use_editlist` | by value | 1, the default, is what Retina writes; 0 is refused |
| `-frag_duration` | exit 69 | fragmented MP4 is refused |
| `-dither_method` | by value | dither of the resampler is refused |
| `-disposition` | by value | Retina marks the streams it writes as default, like FFmpeg with one stream of each kind; other dispositions are refused |
| `-avoid_negative_ts` | not applied, with a warning | shifts the timestamps of the whole file so that none is negative; Retina keeps them and hides what comes before 0 with an edit list, so the file starts at 0 in players (make_zero starts FFmpeg's video one audio frame late) |
| `-enc_time_base` | not applied, with a warning | the encoder's clock; Retina keeps each frame's time to 1/90000 s or better |
| `-async` | not applied, with a warning | stretches audio to its timestamps; Retina writes gaps as silence or an edit list and does not stretch |
| `-map_metadata` | by value | tags are copied from the first input (title, artist, comment, language...); -1 drops them; another input or a single stream is refused |
| `-map_chapters` | by value | Retina does not write chapters: -1 is what it does; copying them is refused |
| `-tag` | applied | the codec's name in the MP4 (hvc1, hev1, avc1, avc3) |
| `-brand` | applied | the MP4's major brand |
| `-video_track_timescale` | applied | the MP4 video track's clock |
| `-colorspace` | applied | converts the picture to this matrix and tags it |
| `-color_range` | applied | converts the picture to this range and tags it |
| `-color_primaries` | applied | tags the stream (the picture is not converted) |
| `-color_trc` | applied | tags the stream (the picture is not converted) |
| `-force_key_frames` | applied | key frames at times, by expression or where the source has them |
| `-level` | applied or warned, by encoder | written in the H.264 stream; libvpx chooses its own |
| `-profile` | by value | H.264 baseline is written without CABAC, main and high as Main; VP9 profile 0 and AAC-LC only |
| `-x264-params` | by value | keyint and the colour tags are applied, scenecut and min-keyint change nothing here; the rest is x264's own |
| `-x264opts` | by value | as x264-params |
| `-tune` | by value | x264's and libvpx's tunings: not applied, with a warning; a name they do not have is refused |
| `-bf` | not applied, with a warning | B-frames; OpenH264 writes none |
| `-refs` | not applied, with a warning | reference frames; OpenH264 uses one |
| `-trellis` | not applied, with a warning | x264's quantiser search |
| `-subq` | not applied, with a warning | x264's motion search |
| `-me_method` | not applied, with a warning | x264's motion search |
| `-partitions` | not applied, with a warning | x264's macroblock partitions |
| `-rc_lookahead` | not applied, with a warning | x264's and libvpx's look-ahead under this name |
| `-aq-mode` | applied or warned, by encoder | adaptive quantisation: applied with VP9 |
| `-bufsize` | applied or warned, by encoder | the rate control's buffer: applied with VP8 and VP9 |
| `-maxrate` | applied | the highest rate: applied with -b:v; with -crf OpenH264 has no cap, and the command warns |
| `-minrate` | applied or warned, by encoder | the lowest rate: applied with VP8 and VP9 |
| `-qmin` | applied or warned, by encoder | the lowest quantiser |
| `-qmax` | applied or warned, by encoder | the highest quantiser |
| `-deadline` | applied | libvpx: applied |
| `-quality` | applied | libvpx's deadline; for WebP the quality: applied |
| `-cpu-used` | applied | libvpx: applied |
| `-speed` | applied | libvpx: applied |
| `-row-mt` | applied | libvpx: applied |
| `-tile-columns` | applied | libvpx: applied |
| `-lag-in-frames` | applied | libvpx: applied |
| `-auto-alt-ref` | applied | libvpx: applied |
| `-frame-parallel` | applied | VP9: applied |
| `-lossless` | applied | VP9 and WebP: applied |
| `-compression_level` | applied | PNG, WebP and Opus: applied; FLAC: the same sound in fewer or more bytes |
| `-cutoff` | not applied, with a warning | the encoder's low-pass; the encoders here choose their own |
| `-application` | applied | Opus: applied |
| `-vbr` | applied | Opus: applied |
| `-frame_duration` | by value | Opus packets are 20 ms, the default; other lengths are refused |
| `-nostdin` | no effect on the file | Retina never reads the keyboard |
| `-stdin` | no effect on the file | Retina never reads the keyboard |
| `-accurate_seek` | no effect on the file | the default |
| `-noaccurate_seek` | not applied, with a warning | Retina always seeks to the exact frame |
| `-re` | no effect on the file | reads at the speed of the source; the file is the same |
| `-ignore_unknown` | no effect on the file | Retina maps audio and video streams only |
| `-copy_unknown` | no effect on the file | Retina maps audio and video streams only |
| `-xerror` | no effect on the file | a file that cannot be decoded fails anyway; a damaged stretch does not stop the command (docs/REFERENCE.md) |
| `-autorotate` | no effect on the file | the default |
| `-noautorotate` | exit 69 | pictures are always turned upright |
| `-autoscale` | no effect on the file | the default |
| `-noautoscale` | no effect on the file | an input keeps one size in Retina |
<!-- end of the options table -->

`-movflags` accepts `faststart`, `use_metadata_tags` and flags that change nothing here
(`disable_chpl`, `default_base_moof`, `negative_cts_offsets`, `write_colr`, `prefer_icc`);
fragmented MP4 (`frag_keyframe`, `empty_moov`, `dash`...) exits with 69. In `ffprobe` commands,
`-show_chapters`, `-show_programs` and `-show_stream_groups` print a warning (Retina does not
read them), and `-pretty` and its parts exit with 69.

## Presentations

A talk is a row of pictures that hold still: a title card, a slide, the speaker, a demo.
Auto routing can recognize a talk from at least four changes including a cut,
with at least 60% of presentation time below half a grey level of motion and half
the time in holds of four seconds or longer. Frequent local steps can disqualify
this path. Pages without cuts, nearly static pages and small corner counters can
instead qualify through repeated heading and body layouts. A stationary text page
with sustained motion in a corner can also qualify. Use `--profile talk` to force
this layout or `--profile ui` or `--profile general` to turn it off.

- **Pictures.** A new picture starts at a cut or at a *step*: a part of the frame that had
  been still for half a second changes at once (or over a transition of up to 1.5 s), then
  does not move from 0.4 s to 0.9 s after it, and shows something else than before. That is a slide changing beside
  a speaker, which is not a cut. Motion goes on and a flash goes back, so neither is a step.
- **Tiles.** Each picture is shown on the last frame on which it settled, or, if it never did,
  on the first frame after which nothing moved for a quarter of a second (half a second in
  when there is none). A picture that stays long and keeps changing gets more tiles, at least
  `max(8 s, duration / 40)` apart (3 s apart in the first minute). Frames of one picture that
  look the same are merged. Across a step within a shot, a later slide can stand for an
  earlier one when the same lines remain in place and little else changes, as when a speaker
  shifts or another bullet appears.
- **Overview.** The first `slides` sheet (`part: "overview"`) shows up to sixteen settled
  pictures across the recording. When possible, each picture held for three seconds gets a
  tile before long pictures get extra tiles. If space runs out, shorter pictures lose their
  tiles first and a neighbour inherits their time. Opening tiles count double. Up to three
  additional sheets (`part: "more"`) show other pictures in time order. Use `tiles_t_s` to
  combine them chronologically. `tiles_from_s` gives the start of each tile's picture,
  and `tile_scale` gives the tile width divided by the video width.
- **Title.** Retina checks the first screen with a prominent line in the opening
  (`clamp(0.4 × duration, 60 s, 180 s)`). A prominent line is at least 1/70 of the frame
  high and 1/8 wide. If no settled screen qualifies, Retina samples the first minute twice
  per second. It reports `title_window` only for a likely card with at most five lines and
  the first prominent line starting below the top fifth. This test uses layout alone.
  Content headings can qualify too. Check the tile before quoting a title. If the opening looks like a content slide,
  Retina leaves the field out instead of searching later headings.
- **Recommended images.** `read_first` includes the overview, with an enlarged title first
  when needed and affordable. Sparse lower titles get extra room for bylines. On dark
  cards, the title crop lifts weak colour channels to help readers distinguish saturated
  text. Use the overview or `inspect` for original colours. The crop targets 10 px letters
  and costs at most 400 tokens. For up to sixteen shots, the pixel model reserves 30% of
  a 4×4 sheet of 390 px tiles for the brief text. This is a target, not a text limit.
  For more shots the image allowance is one such sheet per sixteen shots, up to four.
  Additional pages precede event crops when they fit. `tokens.read_first` counts only these
  recommended images. `tokens.estimated` includes all images and the manifest. For small
  text, use `inspect --frame` with the tile's frame number.

Recordings with more than 64 steady states in the `states` layout also get an overview
and the same image allowance. The first sheet spans the recording through its final
steady state. Other sheets show additional samples in time order.

## FFmpeg command line: compose, overlay and transitions

`retina <ffmpeg arguments>` runs these filters as FFmpeg 8 does. The rows are proven against
FFmpeg by `scripts/compat.sh --family D` (task rows 7 aspect, 8 overlay, 10 compose, 11
transitions and pace) and fuzzed with `--fuzz N --fuzz-set compose`.

| Filter | Options | Notes |
|---|---|---|
| `overlay` | `x`, `y` (expressions: `W H w h main_w overlay_w t n`), `enable`, `eof_action=repeat\|endall\|pass`, `shortest`, `repeatlast`, `eval` | FFmpeg's frame synchroniser: one output per main frame; the overlay shows its latest frame, nothing before its first, its last one after its end (`repeat`). Positions are cut to even numbers. An RGBA PNG blends with its alpha (straight), also through `format=yuva420p`. `format=auto` and `rgb` blend in RGB; a first input with alpha keeps it. |
| `hstack`, `vstack`, `xstack` | `inputs`, `shortest`; xstack `layout=0_0\|w0_0\|0_h0\|w0_h0`, `grid=2x2`, `fill` | Heights (hstack) or widths (vstack) must match. An output at each new input frame; ended inputs keep their last frame. Without `fill`, holes in an xstack layout are undefined in FFmpeg (Retina: luma 0). |
| `concat` | `n`, `v`, `a` | Segments must have the same size and SAR (`scale=W:H,setsar=1` first) and audio the same rate and layout. Short audio is padded with silence to the segment's end. |
| `fade` | `t=in\|out`, `st`, `d` or `start_frame`/`s`, `nb_frames`/`n`, `color`, `alpha` | Black is luma 16 (FFmpeg's studio black, also on full-range streams). Other colours fade in RGB. |
| `xfade` | `transition`, `duration`, `offset` | fade, fadeblack, fadewhite, wipe{left,right,up,down}, slide{left,right,up,down}, dissolve, circleopen, circleclose, circlecrop, rectcrop, smooth{left,right,up,down}. Both inputs need the same size and time base (`fps=30` on each). Output: the first input until `offset`, the transition, then the rest of the second. |
| `rotate` | `angle`/`a` (radians, `t`, `n`), `ow`, `oh` (`rotw(a)`, `roth(a)`), `fillcolor`/`c`, `bilinear` | FFmpeg's fixed-point rotation; multiples of PI/2 with swapped sizes are exact. `c=none` leaves those pixels undefined in FFmpeg (Retina: black). |
| `pad` | `w`, `h`, `x`, `y`, `color`, `aspect` (expressions: `iw ih ow oh a sar dar`) | A negative position, or one that would push the input out, is centred. |
| `transpose`, `hflip`, `vflip`, `setsar`, `setdar` | as FFmpeg | |
| `drawbox` | `x`, `y`, `w`, `h`, `color`, `t`, `enable` | `color=invert` and `replace=1` are refused. |
| `drawtext` | `text`, `textfile`, `expansion`, `fontfile`, `font`, `fontsize` (an expression too), `fontcolor`, `alpha`, `x`, `y`, `box*`, `border*`, `shadow*`, `line_spacing`, `text_align`, `tabsize`, `start_number`, `fix_bounds`, `enable` | See [text and fonts](#text-and-fonts). `timecode` and `fontcolor_expr` are refused. |
| `subtitles`, `ass` | `filename`, `force_style=FontSize=24,Outline=2,MarginV=20,PrimaryColour=&H00FFFF&,Alignment=8` | SRT and ASS, drawn as libass places them (size = ascender + descender, scaled by height / PlayResY). Style fields: font, size, colours, outline, shadow, box (`BorderStyle=3`), bold, italic, spacing, margins, alignment. Tags: italic, bold, `\an`, `\pos`, and for a whole cue size, colours, font, border and shadow. Another field or tag that would show (an angle, a fade, karaoke) exits with 69. See [text and fonts](#text-and-fonts). |
| `cropdetect` | `limit`, `round`, `reset`/`reset_count`, `skip`, `max_outliers`, `mode=black` | FFmpeg 8's lines (`x1:.. x2:.. y1:.. y2:.. w:.. h:.. x:.. y:.. pts:.. t:.. limit:.. crop=w:h:x:y`) and `lavfi.cropdetect.*` metadata. `mode=mvedges` (motion vectors) is refused. |
| `alphaextract` | | The alpha channel as gray (an input with alpha). |
| `loop`, `tpad`, `reverse` | `loop`, `size`, `start`; `start`, `stop`, `*_mode`, `*_duration`, `color` | `reverse` holds every frame (at most 8 GiB): trim first. |
| `color`, `anullsrc` | `color`, `size`, `rate`, `duration`; `channel_layout`, `sample_rate`, `duration` | Sources inside `-filter_complex`, also `-f lavfi -i color=...`. Stills: `-loop 1 -i still.png -t 5`. `-f lavfi` also takes `sine` (`frequency`, `sample_rate`, `duration`; within 1/32768 of FFmpeg's samples) and `testsrc`, `testsrc2`, `smptebars`, `rgbtestsrc`: a moving test card of Retina's own, with a warning. One source, without filters after it. |

### Text and fonts

`drawtext`, `subtitles` and `ass` draw with Liberation Sans, which is in the binary and stands for
Arial, Helvetica and Sans. `drawtext=fontfile=X.ttf`, `drawtext=font=NAME`,
`force_style='FontName=NAME'` and `fontsdir=DIR` choose another: a file, or an installed family by its
own name (`fc-list : family`). A font that is not found is an error; only a font that an ASS script
itself names is replaced, with a warning, as libass does.

Each character is drawn on its own, left to right. A character that the font does not have, and text
that needs shaping (Arabic, Hebrew, Thai, combining accents), stop the command with exit 69 instead of
drawing boxes. For Chinese, Japanese or Korean, name a font that has the characters. Subtitle files
are UTF-8, or `charenc=latin1` or `windows-1252`.

### Filter options

`retina -h filter=NAME` lists the options of a filter and those that change nothing here.
Not all unsupported values return 69: `transpose=5`, `drawtext` with `%{localtime}`,
`overlay` at `NAN` and `equalizer` with `c=FL` can return 1. Retina also accepts some commands FFmpeg rejects,
including `scale=w=64`, `pan=stereo|c0<c0+c0` and `-fps_mode drop` to MP4.
Translucent `drawbox` colours can differ on 4:2:0 video; `drawtext` shadows lack
the text border. `adelay=1.5s` means seconds here, not milliseconds, and numeric
`equalizer` channel selectors can affect a different channel.
Other partial matches include swscale's
rounding switches (`accurate_rnd`, `full_chroma_int`, `bitexact`), because Retina has one rounding,
and FFmpeg's `aselect`, which in 8.0.1 lets every frame through where Retina follows the expression.

**Frame rate of the output.** As FFmpeg, video to MP4, MOV, Matroska, WebM, GIF and NUT goes
through the output frame sync: variable frame rate by default (each frame on the encoder's 1/rate tick; frames that would
share a tick are dropped, so `setpts=0.5*PTS` keeps every other frame at the input rate) and
constant with `-r N` or `-fps_mode cfr` (frames dropped or repeated). Numbered pictures and raw
samples hold no times, so they are always constant. `-fps_mode passthrough` keeps every frame
but can assign different times from FFmpeg when frames share a tick. Frame counts or times
with `-r` after `tile` or `thumbnail` can also differ. Speed changes with sound pair
`setpts=PTS/2` with `atempo=2`.

**Speed and memory.** `-frames:v N` reaches the decoders through overlay and the stacks
(when their inputs start together), so an N-frame composite decodes about N frames of each
input. concat reads a segment only when the previous one ended, xfade its second input from
the offset one frame at a time, and loop no input while it repeats: memory does not grow with
the length of the clips.

## What has no picture

When the overview is made of shots, steady states or a talk's pictures and some of them have no
tile (more shots than tiles, a sheet that did not fit the budget, a thinned burst), the
manifest says so: `coverage` is `{"unit": "shots" | "states" | "pictures", "pictured": n,
"total": m}`, `uncovered` lists the eight longest stretches without a tile (`start_s`, `end_s`
and how many units), and a note counts all of them. With complete coverage, `coverage` remains
and `uncovered` disappears. The authoritative pointer to the gap lists is
`coverage.file`. Check `coverage.recommended` separately for the files in `read_first`.
A zero count refers to detected units only and gives no guarantee of continuous coverage.
Timeline and transcript overviews have no such units.

## How `analyze` works

1. **One decode pass** at 480p. Each frame is compared with a rolling background on an 8-pixel
   grid. In the same pass, the chroma planes show colour that was not there a frame earlier,
   frame-to-frame differences find cuts, pauses after activity mark steady states, and parts
   of the picture that change at once and then rest mark slide changes.
2. **Changed cells become regions**, linked over time into events, scored by how strong the
   change is and how unusual that place is: a spinner ranks low, a one-off flash high.
3. **The best events are cropped from the source at native resolution**, at the sharpest frame
   near the strongest change, with the frames before and after when that helps.
4. **Everything is fitted to the budget**, the manifest text included.

Key frames are not mistaken for changes; detection resumes right after a cut; a short change
ends on the exact frame it disappears; repeated frames are reported as stutter.

## FFmpeg command line: audio

`retina` takes FFmpeg's argv (`retina -i in.mp4 -af loudnorm out.wav`). The audio filters and
outputs below are checked against FFmpeg 8 by `scripts/compat.sh` (rows 4, 5, 11 and 12 of
the task table): on lossless sources the samples match to one 16-bit step and the log lines,
JSON and `lavfi.*` metadata to the printed digit; on Opus and AAC sources the decoders differ
by about 1e-4 (FFmpeg's own Opus decoder against libopus), and the rows allow that.

| Filter | Options | Notes |
|---|---|---|
| `aresample`, `-ar`, `-ac`, `aformat` | `sample_rate`, `ochl`/`ocl`, `osf`, `filter_size`, `phase_shift`, `linear_interp`, `exact_rational`, `cutoff` | libswresample's resampler (Kaiser sinc, exact sample counts) and channel matrix. `async=1` (with `first_pts`) fills gaps in the timestamps with silence and cuts overlaps; stretching (`async` above 1 on a drifting sound), `resampler=soxr` and `dither_method` are refused. |
| `volume` | `volume` (number, `-6dB`, expression), `eval=once\|frame`, `precision` | Expressions see `t n pts nb_samples sample_rate startt`. |
| `afade` | `t=in\|out`, `st`, `d`, `ss`, `ns`, `curve` (all 23), `silence`, `unity` | |
| `acrossfade` | `d`, `ns`, `o`, `c1`, `c2` | Two inputs. |
| `adelay` | `delays=500\|500` (ms, `S` samples, `s` seconds), `all` | The delayed tail is kept. |
| `apad` | `pad_dur`, `whole_dur`, `pad_len`, `whole_len`, `packet_size` | Without a length it pads until `-shortest` or `-t` ends the output (an error if nothing does). |
| `pan` | `pan=mono\|c0=0.5*c0+0.5*c1`, `<` normalises | Channel names (`FL`, `FC`, ...) or `cN`. |
| `amerge`, `amix` | `inputs`; amix `duration`, `weights`, `normalize`, `dropout_transition` | Other inputs are converted to the first one's rate and layout. |
| `highpass`, `lowpass`, `bandpass`, `bandreject`, `allpass`, `equalizer`, `bass`, `treble`, `lowshelf`, `highshelf` | `f`, `t`, `w`, `g`, `m`, `c`, `n`; `p=1` for `lowpass` and `highpass` | Direct form I; other `transform`, `precision` and `blocksize` values are refused. |
| `sidechaincompress` | `threshold`, `ratio`, `attack`, `release`, `makeup`, `knee`, `link`, `detection`, `level_in`, `level_sc`, `mix` | Ducking: `[music][voice]sidechaincompress`. |
| `atempo` | `tempo` 0.5 to 100 | FFmpeg's WSOLA, pitch kept; chain it for more (`atempo=2,atempo=2`). |
| `loudnorm` | `I`, `LRA`, `TP`, `measured_I/LRA/TP/thresh`, `offset`, `linear`, `dual_mono`, `print_format=json\|summary` | One pass (dynamic, output at 192 kHz, automatically converted to 96 kHz for AAC unless you set `-ar`) or two passes (linear). |
| `ebur128` | `peak=sample\|true`, `metadata=1`, `target`, `dualmono`, `panlaw` | Any sample rate; `lavfi.r128.*` frame metadata. |
| `astats` | `metadata`, `reset`, `length`, `measure_perchannel`, `measure_overall` | FFmpeg's full set (noise floor, entropy, bit depth, ...). |
| `silencedetect`, `volumedetect` | `n`, `d`, `m` | |
| `showwavespic` | `s`, `split_channels`, `colors`, `scale=lin\|log`, `draw`, `filter=average\|peak` | A PNG of the waveform, pixel for pixel FFmpeg's. |

Outputs: `.wav` (`-c:a pcm_s16le` default, `pcm_u8`, `pcm_s24le`, `pcm_s32le`, `pcm_f32le`,
`pcm_f64le`; `-sample_fmt`), `.flac` (16-bit from 16-bit sources, else 24-bit), `.opus`/`.ogg`
(libopus, 96 kb/s by default), `.aac` (ADTS), headerless PCM (`-f s16le`, `s24le`, `s32le`,
`f32le`, `f64le`, `u8`; to a file or `-`) and `.m4a`/`.mp4` audio (`-c:a aac`, the
default in MP4; `-c:a libopus` and `-c:a flac` also). The AAC encoder is VisualOn's
(vo-aacenc, one or two channels). `-c:a libfdk_aac` exits with 69. When the filter
output exceeds 96 kHz, AAC uses 96 kHz by default, including `-c:v copy -af loudnorm out.mp4`.
Set `-ar 48000` for 48 kHz. Explicit unsupported rates such as `-ar 192000` fail.
Measured against the source on two 8 s clips, its segmental
SNR is 2.6 dB above FFmpeg's AAC encoder at 96 kb/s, 1 to 1.3 dB above at 128 kb/s and within
0.7 dB (one clip above, one below) at 192 kb/s; it runs about three times faster. SNR is not a
listening test.

Not here: MP3 output (the encoders, LAME and shine, are LGPL), more than two channels in AAC
or Opus output, `sofalizer`/`afir`/`arnndn` and the other filters outside `retina -filters`.
When a downmix feeds a filter that only takes 16-bit samples (showwavespic, volumedetect),
FFmpeg's format negotiation can normalise the mix where Retina keeps the float gains.

## Limits

- Retina detects change, not meaning. It does not know your question.
- Gradual motion and small overlays can escape detection. See the [case studies](CASE_STUDIES.md).
- On a video where nothing relevant happened, the crops still show whatever changed.
- A detail that is wrong but static is not an event: use `retina inspect` on a whole frame.
- Continuous whole-picture motion (sports, hand-held, driving) is reported as such, and little
  is isolated inside it.
- Audio is measured, not understood: transcribe the WAV.
- HDR (PQ/HLG, BT.2020) is decoded but not tone-mapped.
- `qa` checks where the audio track starts, not lip sync.
- The editing commands write MP4 (`convert` also writes GIF and WebP). `convert` and `burn`
  encode H.264 Constrained Baseline at a constant quantiser: files are larger than x264's at the
  same quality. `convert --speed` drops the audio.
- Token counts are estimates for stylised cost models, not any vendor's bill. The one frame per
  second figure (`ffmpeg_1fps_frames`) rounds the duration up: FFmpeg's `fps=1` filter gives one
  frame fewer on some files (38, not 39, for a 38.2 s clip).
- The transcript assumes text that scrolls vertically.

**Damaged and hostile files.** In the regression suite, malformed media return a structured
JSON error on stdout (`{"error": ...}` with `--json`, exit 1) and invalid arguments one with
exit 2, not a crash; a decoder that panics on damaged data (Symphonia, rav1d and the Rust video
decoders) ends that stream as if the file were cut there, so a damaged file can also give a
partial result (fewer frames, shorter audio) with exit 0. This describes the inputs that were
tested; it is not a guarantee for every file. Bounds that the code enforces on any file:

| What | Bound |
|---|---|
| MP4 index (`moov`, `moof`) | 256 MiB, 256 tracks, 256 sample descriptions per track, 2^20 (1,048,576) movie fragments (each charged 64 bytes besides its body), and each count checked against the bytes that hold it |
| Samples per file | MP4: 2^24 (16.7 million) across all tracks (fixed-size PCM frames are grouped first). Matroska has no fixed sample cap: it is bounded by the file size (no more frames than the file has bytes, see below) |
| One sample (frame or audio packet) | 256 MiB |
| Edit list | 65,536 entries; non-1.0 media rates and repeated/overlapping media ranges are refused |
| Video frames shown out of decoding order | A group of pictures whose frames an edit list shows in another order is decoded once and its frames are held until they are due, up to 750 MB of frames per decoder run; past that it is decoded again. A plan that would decode more than 8 times the samples of a single pass is made again with the runs that hold frames also taking the groups they meet for the first time (a montage that keeps returning to one long take between short inserts is then decoded once, while it fits the 750 MB); a file that still needs more than 8 times is refused. Small frames do not rule a refusal out: what counts is how often the edit list returns to a group that no longer fits |
| Matroska tracks and frames | 256 tracks; 4,096 children per metadata/block container; no more frames than the file has bytes; laces must add up to their block |
| Audio | 1 to 64 channels, 1,000 to 768,000 Hz (Opus: mono/stereo, mapping family 0). Written FLAC: up to 8 channels at the source rate; Opus and PCM: 48 kHz mono or stereo |
| Silence or out-of-order edit buffering | 600 s of silence or replay beyond decoded audio; 60 s held for out-of-order edits |
| Audio held in memory (`audio --wav`, and the decoded timeline of every edit that writes audio again) | 2^30 interleaved samples (4 GiB of `f32`) per collection, including the full timeline of a join. A cut decodes only its own stretch of a long track. An edit holds the decoded stretches of its clips (FLAC is encoded block by block from them; Opus and PCM also hold the whole timeline), and checks that estimate against the process's address-space limit (`ulimit -v`, Linux) before decoding: past it the edit stops with a JSON error. Decoders and other commands, including `qa`, can still fail on an allocation under a tight limit |
| `convert` / `burn` output | 500,000 frames, 512 MiB encoded H.264 stream, 0.1 to 240 fps (up to 50 fps for GIF) |
| Subtitles | 16 MiB per SRT file; 16 lines per cue, cut to the frame |
| PNG watermark | 8192 pixels a side, 64 MiB decoded |
| AV1 frame | 8192 x 8192 pixel area (67,108,864 pixels total) |

Outputs (MP4, WAV, GIF, WebP, PNG, JSON) are written to a new temporary file in the output's
directory, created exclusively (never an existing file, link or input), and renamed into place
when complete; a failed write leaves nothing behind and never replaces an existing output with
an unreadable file.

## Platforms

The five platform checks cover lint (rustfmt and clippy),
the test suite on Linux x86-64, a release build on the oldest
supported glibc (2.35), the test suite on macOS (Apple Silicon) and the test suite on Windows
x86-64. On macOS the tests that bound memory with `RLIMIT_AS` and read `/proc` do not run; on
Windows the Unix-only robustness tests (symlinks, Unix process control) do not run.

## GPU decoding

Retina supports NVDEC and VA-API on Linux and VideoToolbox on macOS. On Windows NVDEC is built in
but has not run on a GPU yet. Every platform falls back to the CPU.

Both FFmpeg and Retina accept `-hwaccel auto`. Retina uses it by default. It estimates
work from the codec, thread count, compressed bytes and pixels in the ranges to decode.
Use `-hwaccel none` before `-i` or `RETINA_HWDEC=none` to keep decoding on the CPU.
Use `-v verbose` or `-retina_json file.json` to see the decoder and fallback notes.

- Outside macOS, VP8 and VP9 stay on the CPU from 4 threads. A plain decode stays
  on the CPU from 8 threads for AV1 and 16 for H.264. Scans and sheets can use
  the GPU even when plain decoding would not. Key-frame scans normally use the CPU,
  except for HEVC above 1080p with fewer than 6 threads.
- On macOS, `auto` keeps VP9 on the CPU. The M2 has no AV1 engine; AV1 hardware
  decoding has not been measured on a supported Mac.
- `RETINA_HWDEC_MIN_BYTES` and `RETINA_HWDEC_MIN_PIXELS` override the thresholds;
  `RETINA_HWDEC_JOBS` limits concurrent hardware decoders. See the
  [GPU measurements](bench/hwdec.md) and [Mac results](bench/macos-arm.md).

## Development

```sh
cargo test --release                  # the suite: no FFmpeg, no model calls
```

The suite passes with a `PATH` that holds only the Rust and C toolchain, and the CLI tests start
the binary with an empty `PATH`. H.264 fixtures are encoded by Retina itself; the HEVC, VP8, VP9
and AV1 fixtures (367 KB) were made once with FFmpeg, and the tests compare Retina's decode with
FFmpeg's checksums written into them. One test checks that no source starts an FFmpeg tool and
that the repository holds no Python, shell or JavaScript outside the standalone documentation
site (`site/`), the filter measurement fixtures and the developer tools in `tests/compat/` and `scripts/`.

See [adding a filter](FILTERS.md), the [case studies](CASE_STUDIES.md), [footage index](FOOTAGE.md)
and [examples](../examples/README.md).
