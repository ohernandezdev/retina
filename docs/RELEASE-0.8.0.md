# Retina 0.8.0

The first public release, and the first with FFmpeg's command line. Write the FFmpeg command
you know with `retina` for `ffmpeg` and `retina probe` for `ffprobe`: the same options,
filtergraphs and log lines, in one Rust binary that does not link, load or call FFmpeg.

```sh
retina -i in.mp4 -vf scale=1280:-2 -c:v libx264 -crf 23 out.mp4
retina probe -v error -show_entries format=duration -of csv=p=0 in.mp4
```

## What is in it

- **ffmpeg and ffprobe command lines.** About 90 filters (`scale`, `crop`, `select`, `tile`,
  `drawtext`, `overlay`, `xfade`, `subtitles`, `scdet`, `blackdetect`, `ebur128`, `loudnorm`,
  ...), the filtergraph syntax, FFmpeg's log lines and probe writers. Unknown FFmpeg
  options and filter names stop the command with exit status 69 and are named. Some unsupported
  values instead return 1. Options without effect on the file are accepted; those that steer an encoder Retina
  does not have (x264's `-tune`) print one warning line
  ([the list](REFERENCE.md#ffmpeg-command-line-options-without-effect-and-refused-ones)).
  `retina -filters`, `-encoders` and `-formats` list what the build has. Linked as `ffmpeg` and
  `ffprobe`, the binary answers to those names.
- **Inputs:** MP4, MOV, WebM, MKV, NUT (probe only), WAV, MP3, FLAC, Ogg, PNG and JPEG images and image
  sequences, `-f concat`, raw video; from files or standard input. H.264, HEVC, VP8, VP9 (with alpha) and AV1 video up to
  12 bits; AAC, MP3, Opus, Vorbis, FLAC, ALAC and PCM audio.
- **Outputs:** MP4 and MKV (H.264 with Cisco's OpenH264, not x264), WebM and MKV (VP8, VP9),
  M4A (AAC), Opus, FLAC, WAV, PNG, JPEG, BMP, GIF, WebP, `-f null`; `-c copy` into MP4 and M4A.
  Use `-y` to replace files, including `-progress` and `-retina_json` reports. Encoding and
  stream transfers finish before regular files are published. A failure during publication can
  leave earlier replacements in place. Inputs and auxiliary files are protected even with `-y`.
- **GPU decoding** with the default `-hwaccel auto`: NVDEC and VA-API on Linux, VideoToolbox
  on macOS, chosen by codec, thread count and estimated work; the CPU otherwise.
- **Decode planning:** `select`, `fps`, `trim` and `-frames:v` can skip groups of unused frames.
- **Retina's own agent commands** (`analyze`, `sheet`, `inspect`, `info`, `audio`, `qa`, and
  simple edits) are still in the binary.

The [measurements](BENCHMARK.md) compare it with FFmpeg 8.0.1:
the compatibility suite, the framemd5 check of every decoder, speed and memory on 4K clips,
and an agent benchmark.

## Limits on hostile input

Retina checks these sizes or processes them in small batches:

- picture sizes follow FFmpeg's rule (`(w + 128) * (h + 128) < 2^31 / 8`; 16000x16000 is
  accepted, 16384x16384 is not) for every input, image and filter output, before any frame is
  allocated;
- `drawtext` draws text up to 4096 pixels per em, and a text larger than a picture is refused;
- expressions nest at most 99 parentheses deep (as FFmpeg); long sums and products are fine;
- frame rates above FFmpeg's 1001000 fps saturate there; `fps`, `tpad`, `adelay`, `concat` and
  `apad` emit repeats and padding in small batches, only as far as the output wants;
- filter counts and sizes have limits (`split`, `hstack` and the like: 1024 pads; `tile`,
  `anullsrc` and `aresample`: FFmpeg's ranges), and so do subtitle files (64 MiB), text files
  (1 MiB), filter scripts (16 MiB) and concat lists (64 MiB);
- out-of-range `-crf`, GIF `-loop` and `-threads` values are errors, a concat list follows FFmpeg's
  `-safe 1` default, and an output that is also an input is refused.

Filters that must hold frames still use memory in proportion to them, as in FFmpeg: `reverse`
(refused above 8 GiB), `thumbnail=n=`, `loop=size=`, and any filter waiting for an input whose
timestamps are far behind the other's. Give generated inputs a duration: for example,
an unbounded source feeding `palettegen` and `paletteuse` can exhaust memory even
with `-frames:v 1`.

## Known differences from FFmpeg

- `-c:v libx264` is accepted but encodes with OpenH264 (Cisco): the bytes, and the quality
  at a given CRF, are not x264's. There is no AV1 or MP3 encoder.
- VP8 and VP9 encoding (libvpx) is in the Linux and Apple Silicon builds, not in the Windows
  and Intel macOS release binaries (they decode VP8 and VP9).
- `-c:a aac` uses VisualOn AAC-LC. `libfdk_aac` is refused. Dynamic `loudnorm` into AAC
  defaults to 96 kHz. Use `-ar 48000` to request 48 kHz.
- A file gets one video and one audio track, the first ones of its inputs; where FFmpeg would
  write more (other tracks, subtitles, covers), the command stops and names them
  ([streams](REFERENCE.md#streams)). `-c copy` does not write MKV or WebM.
- Text is drawn without shaping, and a character that the font lacks is an error
  ([text and fonts](REFERENCE.md#text-and-fonts)).
- The documented output differences are listed with their causes in
  [compat-fast.md](bench/compat-fast.md).

## Install

From source (Rust 1.100 or newer, a C/C++ compiler, `cmake`, `make`, `perl`, and NASM 2.14 or
newer on x86-64):

```sh
cargo install --locked --git https://github.com/ohernandezdev/retina retina
```

Prebuilt archives, when attached to the GitHub release: `retina-x86_64-unknown-linux-gnu.tar.gz`
(glibc 2.35+), `retina-aarch64-apple-darwin.tar.gz`, `retina-x86_64-apple-darwin.tar.gz` and
`retina-x86_64-pc-windows-msvc.zip`, each with `README.md`, `LICENSE`,
`THIRD_PARTY_LICENSES.txt` and the agent skill's `SKILL.md`, and `SHA256SUMS.txt` beside them.
The [installation guide](INSTALL.md) has shell and PowerShell commands for them.

## Licences

Retina's own code is under the MIT licence. The libraries it builds in and their licences are
listed in [`THIRD_PARTY_LICENSES.txt`](../THIRD_PARTY_LICENSES.txt) and
[`ACKNOWLEDGEMENTS.md`](../ACKNOWLEDGEMENTS.md).
