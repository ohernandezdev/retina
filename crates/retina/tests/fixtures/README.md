# Test fixtures

Small files in the codecs Retina cannot encode itself, made once with FFmpeg 7 (libvpx,
libaom, libx265, libopus, libvorbis) from its synthetic `testsrc2` and `sine` sources, plus one
real Chrome recording. `tests/codecs.rs` holds FFmpeg's checksums and pixel grids of them, so
the tests compare Retina's decode with FFmpeg's without running it.

| File | Made with |
|---|---|
| `vp8_vorbis.webm` | `ffmpeg -f lavfi -i testsrc2=size=192x108:rate=24:duration=2 -f lavfi -i sine=frequency=440:sample_rate=48000:duration=2 -c:v libvpx -b:v 120k -g 24 -auto-alt-ref 1 -lag-in-frames 16 -cpu-used 4 -c:a libvorbis -ac 1 -b:a 48k vp8_vorbis.webm` (alt-ref frames, two key frames) |
| `av1_opus.webm` | same sources, `-c:v libaom-av1 -cpu-used 8 -crf 40 -g 24 -c:a libopus -b:a 32k` |
| `av1_long_gop.webm` | FFmpeg 8 `-f lavfi -i testsrc2=size=96x54:rate=24:duration=3 -c:v libaom-av1 -cpu-used 8 -crf 40 -g 300 -an` (72 pictures, one key frame) |
| `hevc_open_gop.mp4` | same sources, `-c:v libx265 -preset fast -crf 30 -x265-params keyint=12:min-keyint=12:open-gop=1:bframes=3 -tag:v hvc1 -c:a aac -b:a 48k`, then `-c copy -movflags +faststart` (CRA pictures followed by RASL pictures) |
| `hevc10_rot90.mov` | `testsrc2=size=128x72:rate=24:duration=1`, `-c:v libx265 -preset fast -crf 30 -pix_fmt yuv420p10le -tag:v hvc1` into a MOV, then `ffmpeg -display_rotation -90 -i in.mov -c copy hevc10_rot90.mov` (track matrix: 90° clockwise, as an iPhone writes a portrait clip) |
| `vp9_444_10bit.webm` | `testsrc2=size=96x54:rate=12:duration=1`, `-c:v libvpx-vp9 -profile:v 3 -pix_fmt yuv444p10le -crf 30 -b:v 0 -cpu-used 8` |
| `mediarecorder_vp9_opus.webm` | Chrome (headless shell 1255) `MediaRecorder` with `video/webm;codecs=vp9,opus`, 4 s of a canvas animation at 640x360 and a 440 Hz oscillator: unknown-size segment, no cues, no duration, 60 ms Opus packets |
| `vp9_opus_ts0.1.webm`, `vp9_opus_ts5.webm` | `testsrc2=size=160x120:rate=30:duration=2` and `aevalsrc='if(between(t,0.5,1.5),0.3*sin(2*PI*440*t),0)':s=48000:d=2` (a tone from 0.5 to 1.5 s), `-c:v libvpx-vp9 -b:v 150k -g 30 -cpu-used 8 -deadline realtime -c:a libopus -b:a 32k`, then `-c copy -output_ts_offset 0.1` (or `5`): every timestamp starts late, as in yt-dlp section downloads and live-stream captures |
| `mp3_lame_tag.mp3`, `mp3_no_tag.mp3` | FFmpeg 8 `-f lavfi -i "aevalsrc=if(between(t\,0.0020625\,0.0070625)+between(t\,0.25\,0.255)+between(t\,0.488\,0.493)\,0.5*sin(2*PI*997*t)\,0):s=48000:d=0.5" -c:a libmp3lame -b:a 64k`, the second with `-write_xing 0` (no Xing/Info tag, so no stated encoder delay or padding). FFmpeg's decode: 24,000 samples with the first and last above 0.1 at 99 and 23,661 (tagged); 25,344 samples, 1,204 and 24,766 (untagged) |
| `pcm/*.mov` | FFmpeg 8 MOV muxer, one 16x16 H.264 picture and 960 stereo frames of a deterministic tone, clicks and noise (left: 0.5·sin(2π·997 t) on the first 48 of every 480 samples, right: −0.3 on the first 3 of every 96, both plus Gaussian noise of 0.01 from NumPy's `default_rng(1616)`, clipped to ±0.99; 32-bit files add random low bits; raw samples muxed with `ffmpeg -i v.mp4 -f <fmt> -ar <rate> -ac 2 -i raw -map 0:v -map 1:a -c:v copy -c:a pcm_<fmt> -f mov`), as `pcm_s24le` (`in24` with `wave`/`enda`), `pcm_s32le` (`in32`), `pcm_f32le` (`fl32`), `pcm_f64be` (`fl64`), `pcm_s16le` (`sowt`) at 48 kHz and, at 96 kHz (version 2 `lpcm` with format flags), `pcm_s24be`, `pcm_f32le`, `pcm_s32be`. [The audio format tests](../audio_formats.rs) hold the SHA-256 of FFmpeg's decode rounded once to 24 bits (16 for `sowt`), as little-endian `i32` |
| `chrome_static_hold.webm` | Chrome 159 (headless) `canvas.captureStream(30)` + `MediaRecorder` VP9, 640x360: 24 moving pictures, the page left still for 3 s (no frame from 0.975 to 4.021 s), 24 more (recorded with a small Playwright script) |
| `mediarecorder_audio_gap.webm` | Chrome 159 `MediaRecorder` VP9 + Opus of a canvas and a Web Audio oscillator suspended for about 1.5 s while the picture went on (audio packets jump from 0.967 to 2.550 s), then resumed at another pitch (recorded with a small Playwright script) |
| `vp9_scaled_4x3.webm` | FFmpeg 8 `-f lavfi -i testsrc2=size=128x72:rate=10:duration=1 -vf scale=96:72 -c:v libvpx-vp9 -b:v 60k -g 10 -cpu-used 8 -deadline realtime -an`: 96x72 coded, DisplayWidth 128, DisplayHeight 72 (pixel aspect ratio 4:3) |
| `hevc_reschange_hev1.mp4` | FFmpeg 8 `-f lavfi -i testsrc2=size=192x108:rate=24:duration=1` and `testsrc2=size=160x90:rate=24:duration=1,hue=h=90`, each `-c:v libx265 -preset fast -crf 30 -x265-params keyint=24:bframes=3:repeat-headers=1 -tag:v hev1` into an MP4, then joined with the concat demuxer (`-c copy -tag:v hev1 -movflags +faststart`): one `hev1` sample entry for 192x108, the size changes at the second IDR picture, which carries its own VPS, SPS and PPS. FFmpeg's decode scales the second part to 192x108 (its automatic bicubic scale) |
| `h264_sar64x45.mkv` | FFmpeg 8 `-f lavfi -i testsrc2=size=64x48:rate=10:duration=1 -vf setsar=64/45 -c:v libx264 -preset veryfast -crf 30 -g 10 -an`: SPS and DisplayUnit 3 with 256:135 both give 64:45 |
| `h264_sar64x45_sps_only.mkv` | `h264_sar64x45.mkv` with its DisplayWidth, DisplayHeight and DisplayUnit elements overwritten by EBML Void elements of the same size: only the SPS states 64:45 |
| `h264_display16x15.mkv` | `h264_sar64x45.mkv` with DisplayHeight 180 instead of 135: the container's 256:180 (pixel aspect ratio 16:15, as FFmpeg reads it) overrides the SPS's 64:45 |
| `streams.mp4`, `streams.mkv` | FFmpeg 8 `testsrc2=s=64x48:r=10:d=1`, `testsrc2=s=128x72:r=10:d=1`, `sine` at 440, 550 and 660 Hz (16 kHz, 1 s) and two one-line SRT files, `-c:v libx264 -crf 40 -preset veryslow -c:a aac -b:a 16k -fflags +bitexact -flags +bitexact`, subtitles as `mov_text` and `srt`: streams 0-1 video (eng "Angle", deu), 2-4 audio (eng mono "Speech", spa stereo, fra mono), 5-6 subtitles (eng, spa), the file's title "Tour". `tests/ff_streams.rs` says what FFmpeg 8 selects from them |
| `cover.mp3` | FFmpeg 8 `sine=440:d=1:r=16000` with a 32x32 JPEG as an attached picture, `-c:a libmp3lame -b:a 16k`, tags title, artist, comment, track 3/9 |
| `hevc10_blur.mp4` | FFmpeg 8 `-f lavfi -i testsrc2=size=320x180:rate=25:duration=1 -vf format=yuv420p10le,gblur=sigma=2 -c:v libx265 -preset ultrafast -crf 20 -tag:v hvc1 -an -map_metadata -1 -fflags +bitexact` (Main 10; the blur gives samples that are not multiples of 4, so 8-bit rounding changes the scene scores). `tests/hwaccel.rs` holds FFmpeg's scene score of every frame |

Expected values: `ffmpeg -i <file> -map 0:v -pix_fmt yuv420p -f hash -hash sha256 -` for the
8-bit files; for the 10-bit ones, 8x8 block means of the first frame of
`ffmpeg -i <file> -map 0:v -frames:v 1 -pix_fmt yuv444p10le -f rawvideo -` (auto-rotated),
divided by 4.

## FFV1 QA fixtures

`ffv1-v1.mkv`, `ffv1-v3.mkv` and `ffv1-rgb.mkv` are four-frame synthetic
FFV1 streams generated from `testsrc2`. Version 3 has slice CRCs, and both
supported fixtures exercise non-key frames. The tests compare the native
decode against hashes of raw video decoded by FFmpeg.

```sh
ffmpeg -v error -filter_threads 2 -f lavfi -i 'testsrc2=size=32x24:rate=8:duration=0.5' -threads 2 -c:v ffv1 -g 3 -level 1 -pix_fmt yuv420p ffv1-v1.mkv
ffmpeg -v error -filter_threads 2 -f lavfi -i 'testsrc2=size=32x24:rate=8:duration=0.5' -threads 2 -c:v ffv1 -g 3 -level 3 -slicecrc 1 -pix_fmt yuv420p10le ffv1-v3.mkv
ffmpeg -v error -filter_threads 2 -f lavfi -i 'testsrc2=size=32x24:rate=8:duration=0.5' -threads 2 -c:v ffv1 -g 3 -level 3 -slicecrc 1 -pix_fmt bgra ffv1-rgb.mkv
```
