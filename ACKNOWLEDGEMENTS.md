# Acknowledgements

Retina is MIT-licensed (see [`LICENSE`](LICENSE)). It stands on the work below. The licence
texts and copyright notices of everything compiled into the binary are in
[`THIRD_PARTY_LICENSES.txt`](THIRD_PARTY_LICENSES.txt), which ships in every release archive.
The notices for `vp8-decoder` and `vp9-mt` refer to `PROVENANCE.md` and `CHANGES.md`
in their respective upstream projects, not in Retina.

## FFmpeg

Retina exists because of [FFmpeg](https://ffmpeg.org/). FFmpeg is the project that Retina
learns from and measures itself against.

- **The design reference.** Retina's command line is FFmpeg's: the options, the filtergraph
  syntax, the filter names and options, the log lines, the probe output and the exit
  behaviour. Agents and tools already know that language, so they do not have to learn a new
  one. FFmpeg's documentation describes how each feature behaves.
- **The test oracle.** The compatibility suite (`tests/compat/`) runs each test command
  with FFmpeg 8.0.1 and with Retina on the same files, and compares the outputs. When the two
  differ, FFmpeg's output is the reference. A difference that stays is written down with its
  measured cause.

**Retina never links, loads or calls FFmpeg.** No FFmpeg library is in its build. It does not
load one at run time. It does not start an `ffmpeg` or `ffprobe` process. Only tools beside the
binary run FFmpeg: the compatibility suite and the timing script (`scripts/speed.py`), which
compare the two, and `scripts/speed_clips.sh`, which makes the timing clips.

**Retina's own code contains no FFmpeg code.** Filters that reproduce FFmpeg output were
written from behaviour specifications and black-box runs of the binary. The scaler's 64
dither values match FFmpeg's and were measured from its output. See [scope and limits of
this claim](docs/LICENSING.md).

**One dependency to note.** `rust_h265` 0.4.1 (a third-party Rust crate, MIT OR Apache-2.0),
which decodes HEVC on Windows and the HEVC streams libhevc does not take elsewhere (4:4:4,
12-bit), says in its source comments that parts of it were ported from, or mirror, FFmpeg's
HEVC decoder (for example `sps.rs`: "Ported from FFmpeg `ff_hevc_decode_short_term_rps`").
Retina uses it under the licence its author states.

## Libraries compiled into the binary

| Project | Licence | Used for |
|---|---|---|
| libavc, libhevc (Android Open Source Project, Ittiam Systems) | Apache-2.0 | H.264 and HEVC decoding (Linux and macOS, x86-64 and AArch64); vendored, Retina's changes marked `RETINA` |
| dav1d (VideoLAN) | BSD-2-Clause | AV1 decoding (x86-64 Linux) |
| rav1d (Prossimo, ISRG) | BSD-2-Clause | AV1 decoding and parsing |
| libvpx (WebM Project) | BSD-3-Clause + patent grant | VP8 and VP9 decoding and encoding (Linux and macOS); [`vp8ft`](crates/retina/third_party/vp8ft/) holds modified copies of three VP8 decoder files |
| OpenH264 (Cisco) | BSD-2-Clause | H.264 encoding, and H.264 decoding where libavc is not built (Windows) |
| libopus (Xiph.Org) | BSD-3-Clause | Opus |
| libwebp (Google) | BSD-3-Clause | WebP |
| vo-aacenc (VisualOn) | Apache-2.0 | AAC encoding |
| cros-codecs (ChromiumOS) | BSD-3-Clause | VA-API: bitstream parsers, and the decoding processes ported from its stateless decoders |
| Symphonia | MPL-2.0 | audio demuxing and decoding |
| vp8-decoder, rusty_vp9, vp9-mt (VP8 and VP9 where libvpx is not built), rust_h265 (HEVC on Windows and for 4:4:4 and 12-bit), encoding_rs, jpeg-encoder and the other Rust crates | see `THIRD_PARTY_LICENSES.txt` | |
| DejaVu Sans Mono, Liberation Sans | Bitstream Vera, SIL OFL 1.1 | embedded fonts |

Hardware decoding loads libva and the NVIDIA driver at run time; their structure declarations
follow libva and nv-codec-headers (MIT). macOS decoding uses Apple's VideoToolbox framework.

## Designs and published references

| Reference | Where Retina uses it |
|---|---|
| libebur128, Jan Kokemüller (MIT) | the R128 loudness meter (`loudnorm`): K-weighting design, 0.1 LU histograms |
| libass (ISC) | subtitle layout metrics and line wrapping (`subtitles`, `ass`) |
| ITU-R BS.1770-4, EBU Tech 3341 and 3342 | loudness, loudness range, true peak (`ebur128`, `loudnorm`) |
| R. Bristow-Johnson, "Cookbook formulae for audio EQ biquad filter coefficients" | the biquad filters |
| D. Giannoulis, M. Massberg, J. D. Reiss, "Digital Dynamic Range Compressor Design: A Tutorial and Analysis", JAES 60(6), 2012 | `sidechaincompress` |
| D. P. Mitchell, A. N. Netravali, "Reconstruction filters in computer graphics", 1988; R. Keys, 1981 | bicubic resampling |
| J. O. Smith, "Digital Audio Resampling Home Page" (CCRMA); J. F. Kaiser, 1974 | the windowed-sinc audio resampler |
| ITU-T H.264 and H.265 | deblocking kernels and VA-API decoding processes |
| ISO/IEC 14496-12 (ISOBMFF), Matroska, RIFF/WAVE, FLAC, PNG, NUT specifications | containers and image and audio formats |

## Footage

The README, the case studies and the benchmarks use Creative Commons footage. Thank you to the
authors who share their work under these licences. The 15 development clips:

| Clip | Author | Licence |
|---|---|---|
| [Easy Maldivian Dessert Recipe - Maldives Traditional Food](https://commons.wikimedia.org/wiki/File:Easy_Maldivian_Dessert_Recipe_-_Maldives_Traditional_Food.webm) (`food24`) | Shaai Sattar | [CC BY 3.0](https://creativecommons.org/licenses/by/3.0) |
| [Cinematic FPV Flight on Washington Coast - 4K](https://commons.wikimedia.org/wiki/File:Cinematic_FPV_Flight_on_Washington_Coast_-_4K.webm) (`4k-coast13`) | Holler FPV | [CC BY 3.0](https://creativecommons.org/licenses/by/3.0) |
| [Segovia Spain 4k Drone \| Winter Cinematic Aerial Film](https://www.youtube.com/watch?v=Xx-5LK-nin8) (`Xx-5LK-nin8`) | dr0nArt3 | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) |
| [007 Volcano eruption of Litli-Hrútur in Iceland in 2023 Video by Giles Laurent](https://commons.wikimedia.org/wiki/File:007_Volcano_eruption_of_Litli-Hr%C3%BAtur_in_Iceland_in_2023_Video_by_Giles_Laurent.webm) (`iceland`) | Giles Laurent | [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0) |
| [Dream Waves in El Salvador – Las Flores & Punta Mango Perfection (4K Surfing)](https://www.youtube.com/watch?v=o95i0rBLUsI) (`o95i0rBLUsI`) | Pineapple Surf | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) |
| [Kranjska Gora, Slovenia - Night skiing](https://commons.wikimedia.org/wiki/File:Kranjska_Gora,_Slovenia_-_Night_skiing.webm) (`skiing18`) | Kaincraft2006 | [CC BY 3.0](https://creativecommons.org/licenses/by/3.0) |
| [Christmas Surfing Drone 4K 2015](https://commons.wikimedia.org/wiki/File:Christmas_Surfing_Drone_4K_2015.webm) (`surf-2015`) | eldrone | [CC BY 3.0](https://creativecommons.org/licenses/by/3.0) |
| [WindSurf Madeira, Fevereiro 2023](https://commons.wikimedia.org/wiki/File:WindSurf_Madeira,_Fevereiro_2023.webm) (`surf25`) | Crónicas do António | [CC BY 3.0](https://creativecommons.org/licenses/by/3.0) |
| [Punta Roca Classic Perfection – El Salvador Surf 4K \| March 21](https://www.youtube.com/watch?v=wU0SakpKJDk) (`wU0SakpKJDk`) | Pineapple Surf | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) |
| [Aerial drone chase of a train](https://commons.wikimedia.org/wiki/File:Aerial_drone_chase_of_a_train.webm) (`drone1`) | Flykit production | [CC BY 3.0](https://creativecommons.org/licenses/by/3.0) |
| [Traffic signal outage in Crest Hill, Illinois during heavy winds - Video](https://commons.wikimedia.org/wiki/File:Traffic_signal_outage_in_Crest_Hill,_Illinois_during_heavy_winds_-_Video.webm) (`traffic42`) | Illinois_Roadbuff (Rogue Jr) | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0) |
| [DB-Lastzug-Fahrt in 4K UHD 60 FPS 21052019](https://commons.wikimedia.org/wiki/File:DB-Lastzug-Fahrt_in_4K_UHD_60_FPS_21052019.webm) (`train12`) | PantheraLeo1359531 | [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0) |
| [045 Greater flamingos courtship display in the Camargue during mating season (slow motion) Video by Giles Laurent](https://commons.wikimedia.org/wiki/File:045_Greater_flamingos_courtship_display_in_the_Camargue_during_mating_season_%28slow_motion%29_Video_by_Giles_Laurent.webm) (`flamingos`) | Giles Laurent | [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0) |
| [20240409 mallard hen canoe meadows](https://commons.wikimedia.org/wiki/File:20240409_mallard_hen_canoe_meadows.webm) (`wildlife2`) | Paul Danese | [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0) |
| [Aerial view of a kangaroo mob at Point Addis, Victoria, Australia](https://commons.wikimedia.org/wiki/File:Aerial_view_of_a_kangaroo_mob_at_Point_Addis,_Victoria,_Australia.webm) (`wildlife21`) | @shananphotos | [CC BY 3.0](https://creativecommons.org/licenses/by/3.0) |

The H.264, HEVC and VP8 speed clips are made from two held-out clips. They are used only for
timing and are not shown: [Aerial views of the Swiss Alps](https://commons.wikimedia.org/wiki/File:Aerial_views_of_the_Swiss_Alps.webm)
(`aerial-alps2`) by anotherview, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0), and
[Garañoko gaztelua](https://commons.wikimedia.org/wiki/File:Gara%C3%B1oko_gaztelua.webm)
(`drone-spain18`) by Xabier Cañas, [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0).

[`bench/footage.json`](bench/footage.json) gives the source page, the exact title, the
licence link and the SHA-256 of every clip, including the 29 held-out clips.
