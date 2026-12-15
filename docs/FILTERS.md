# Adding FFmpeg filters to Retina

Retina's FFmpeg-compatible command line (`retina -i in -vf ... out`, `retina probe ...`) lives
in `crates/retina/src/ff/`. This page is for whoever adds a filter family. Every filter is
proven against FFmpeg by the harness in `tests/compat/` before it counts as supported.

## The pieces

| File | What it holds |
|---|---|
| `ff/args.rs` | The ffmpeg argv: global, input and output options (`Job`, `Input`, `Output`). |
| `ff/graph.rs` | Filtergraph grammar and FFmpeg's two levels of escaping; `Opts` (key=value and shorthand). |
| `ff/expr.rs` | FFmpeg's expression language (`gt`, `between`, `if`, `st`/`ld`, SI suffixes, `dB`). |
| `ff/filter.rs` | Frames (`VFrame`, `AFrame`), pad formats (`VInfo`, `AInfo`), the `Filter` trait, `FilterDef`. |
| `ff/registry.rs` | `families()`: the list of `FILTERS` slices. Add yours here. |
| `ff/filters/` | `video.rs`, `detect.rs`, `audio.rs`; shared helpers in `mod.rs` (colours, text, conversions). |
| `ff/filters/` (audio) | `afx.rs` (volume, fades, delay, pad, pan, merge, biquads), `fade_curve.rs` (afade/acrossfade curves), `amix.rs`, `sidechain.rs` (sidechaincompress), `levels.rs` (volumedetect, silencedetect), `audiostats.rs` (astats), `waveform.rs` (showwavespic), `atempo.rs`, `loudnorm.rs`, `swr.rs` (libswresample's resampler and channel matrix). |
| `ff/audio_out.rs`, `ff/aac.rs` | WAV/FLAC/Ogg Opus files; the AAC encoder (vendored vo-aacenc) for `.aac` and MP4. |
| `ff/input.rs`, `ff/output.rs` | Demux/decode into frames; encode/mux out. |
| `ff/run.rs` | Builds the graph (simple `-vf`/`-af`, `-filter_complex`), hoists map filters, plans pushdown, runs. |
| `ff/probe.rs` | `retina probe` (ffprobe subset). |
| `ff/scale.rs` | swscale-like resampling (RGB, alpha, 10-bit sources) and YUV/RGB conversion. |
| `ff/scaler_cr.rs` | 8-bit 4:2:0 resampling that writes the same bytes as FFmpeg 8.0.1 on x86-64 (default flags) for bicubic, bilinear, lanczos, area and neighbor; checked against raw output from the binary. |

## Writing a filter

1. Implement `Filter`:
   - `inputs()` / `outputs()`: the media of each pad (the count may depend on options:
     `hstack=inputs=3`, `split=4`).
   - `configure(&[PadInfo]) -> Vec<PadInfo>`: given the input formats, return the outputs'
     (size, time base, frame rate, SAR, colour range and matrix). Fail here on bad options.
   - `push(pad, frame, ctx)`: emit frames with `ctx.emit(out_pad, frame)`, in presentation
     order per pad. Timestamps are in the pad's time base (`VInfo::tb`; audio `1/rate`).
   - `eof(pad, ctx)`: flush what you hold for that input. `finish(ctx)`: after every input
     ended (print summaries here, as `volumedetect` and `ebur128` do).
2. Add a `FilterDef` to your family's `pub static FILTERS: &[FilterDef]`: `name`, one-line
   `help`, `shorthand` (FFmpeg's positional option order), every accepted option name in
   `options` (others are refused with exit 69), `pads` ("V->V", "VV->V", "A->A") and `make`.
3. Add the family slice to `registry::families()` once.

### Log lines and JSON
Use `ctx.info("...")` for lines FFmpeg prints under the instance name (`[Parsed_showinfo_2 @
0x...]`) and `ctx.info_class(...)` for lines FFmpeg prints under the filter's class
(`[blackdetect @ 0x...]`, `[scdet @ ...]`, `[silencedetect @ ...]`). Copy FFmpeg's format
string exactly; `filter::ts_str` and `filter::g6` give `av_ts2timestr` / `%.6g`. Also report
detector results with `ctx.event(json!({...}))` for `-retina_json`.

### Speed hooks (optional, measured by the harness)
- `as_map()` + `MapFilter`: a stateless per-frame video transform (scale, crop, format,
  flips). Leading map filters run on the decoder's worker threads; `map_planes` can read the
  decoder's planes without a full-size copy.
- `one_to_one()`: one frame out per frame in at the same time. Lets an output's
  `-frames:v N` reach the decoder.
- `pushdown(&[(pts, key)]) -> Option<(keep, bypass)>`: for a filter fed straight by a video
  input, decide from the container index which frames it needs (`select` without `scene`,
  `fps`, `trim`). The decoder then skips GOPs with no needed frame. With `bypass` the filter
  must pass what it gets through unchanged (its decisions were made here).
- `done()`: the filter will emit nothing more; inputs feeding only it stop decoding.
- `closed(pad)`: that input wants nothing more (concat past a segment, xfade's first input
  after the transition, loop repeating forever); it stops decoding.
- `input_frames_for(pad, n)`: for a filter with several inputs, at most how many frames of
  `pad` its first `n` outputs read (overlay: main + 2, stacks: n + 2), so `-frames:v N`
  still reaches the decoders.

### Generators
A filter with no inputs (`color`, `anullsrc` inside `-filter_complex`) or one that emits
frames of its own (loop's repeats, tpad's padding) says when its next frame is due with
`pending() -> Option<seconds>`; the executor runs `pull(ctx)` (emit it; return whether more
follow) in timestamp order with the decoders' frames, and finishes the filter once its inputs
ended and `pending()` is None, or nothing downstream wants it.

### Audio
Frames hold interleaved f32; `AInfo::fmt` is the sample format FFmpeg would carry on the pad
(set from the decoder, changed by filters that work in float or double). Read it when FFmpeg's
result depends on it: astats prints s16 levels as integers, afade and the biquads truncate in
integer formats, atempo blends in them. Audio arrives in FFmpeg's frames (one per decoded
packet; PCM in packets of 2^k samples near 1/10 s), so per-frame filters (astats `reset`,
volume `eval=frame`, amix's dropout ramp) see FFmpeg's frame boundaries.
- Resampling and channel mixing: `swr::Resampler` (streaming, swr's Kaiser sinc, exact
  sample counts) and `swr::matrix` (swr's downmix; normalised unless the output is float).
  Multi-input filters convert their other inputs to the first one's rate and layout with
  `swr::Convert`, as lavfi's negotiation does.
- Filters that keep producing after their input ended (apad without a length) implement
  `Filter::pull`; the executor pulls them in time order while something wants frames.

### Colour
Frames are mostly `Img::Yuv` (8-bit 4:2:0). Respect `VInfo::full_range` and `VInfo::matrix`:
draw with `filters::Cs::of(&info).yuv(rgba)`, convert with `filters::convert`.

## Proving it

1. Add rows to `tests/compat/corpus.toml`: the FFmpeg command as an agent writes it, its
   task-table `row`, what to compare (`check = ["files"]`, `["stdout"]`, `["log:<name>"]`) and
   tolerances (`psnr`, `time`, `rel`, `max_err`, `frames`, `ignore_keys`, `floor`). Every
   generated source has a duration (`-f lavfi -i color=red:d=0.04`): `-frames:v 1` is no limit for
   a filter that waits for the end, such as `palettegen`. The suite does not start with a row
   that lacks it, unless `endless_source = "why"` says that the row needs a source without an end.
2. Run `scripts/compat.sh --only <regex>` (one clip per row, about a minute) and
   `scripts/compat.sh --release --only <regex>` (every clip). MISMATCH, ERROR and
   UNSUPPORTED fail the suite. A matching row that is slower than its limit is SLOW: it is
   listed, and fails only with `--timing-gate`. A known difference is written in the row
   (`deviation`, its measured cause) with a bound it must keep (`deviation_limit`).
3. Fuzz: `scripts/compat.sh --fuzz 40 --seed N` builds random chains of supported filters and
   saves any failure to `tests/compat/regressions.toml`, which then runs every time.
   Every command of the suite runs under a memory and a time limit (`--max-memory`, `--timeout`,
   [`scripts/guard.py`](../scripts/guard.py)); run FFmpeg by hand the same way:
   `scripts/guard.py -- ffmpeg ...`.
4. Keep `cargo test` green with no FFmpeg on PATH; the product never runs FFmpeg.
