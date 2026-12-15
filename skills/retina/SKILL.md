---
name: retina
description: "FFmpeg for agents: write ffmpeg/ffprobe commands with `retina` / `retina probe` (same options, filters and log lines; one binary that does not link or call FFmpeg; faster on 4K). Use to look at, measure, cut, convert or QA video and audio."
---

# Retina: FFmpeg for agents

Write the ffmpeg command with `retina` for `ffmpeg` and `retina probe` for `ffprobe`: same
argv, filtergraphs and log lines. A missing option or filter exits 69 and names it: rewrite
the command, do not retry. A line `[retina] without effect here: -tune film` means that the
option changed nothing (it steers x264, which is not here). All filters: `retina -filters`.

## Supported
- probe: `-show_format -show_streams -show_entries -select_streams -count_frames
  -show_packets -show_frames -read_intervals`, `-of default|json|csv|compact|flat`.
- input: `-ss -t -to -sseof -copyts`, `-f concat`, `-framerate N -i img%04d.png`,
  `-f rawvideo -s WxH -i -`, any file on `-i -`, `-skip_frame nokey`, `-c:v libvpx-vp9 -i` (VP9/VP8 alpha: RGBA
  frames, `alphaextract`).
- output: mp4 (`libx264`), webm, m4a, flac, wav, png/jpg, gif, webp, `-f null -`; to a pipe
  (`-f webm -`) all but mp4; `-stream_loop -s -map -r -ar -ac -fs`.
- copy: `-c copy` into mp4/m4a (not mkv or webm), `-vn -c:a copy a.m4a`,
  `-map 0:v -map 1:a -c:v copy -c:a aac -shortest` (whole picture: no `-ss`/`-t` with it).
- one video and one audio track, the first of each file. Other tracks, subtitles and covers: exit
  69 names them; leave them out with `-map 0:v:0 -map 0:a:0`, `-sn`, `-vn`.
- text: `fontfile=` or an installed `font=`; no Arabic, Hebrew or Thai; for Chinese, Japanese or
  Korean name a font that has them.
- video: scale crop pad select fps trim setpts tile drawtext drawbox format transpose split
  blackdetect cropdetect scdet freezedetect signalstats metadata palettegen paletteuse ssim psnr
  overlay hstack vstack xstack concat fade xfade loop tpad rotate subtitles.
- audio: volumedetect silencedetect astats ebur128 loudnorm volume afade atempo amix pan
  sidechaincompress.

`select`, `fps`, `trim` and `-frames:v` skip unused frames: a sheet of a long 4K clip
takes seconds. Add `-y` to every command that writes a file.

## Recipes
Overview: duration, then one sheet with times (STEP = duration / 16):
```sh
retina probe -v error -show_entries format=duration -of csv=p=0 in.mp4
retina -y -v error -i in.mp4 -vf "select='isnan(prev_selected_t)+gte(t-prev_selected_t\,STEP)',scale=400:-2,drawtext=text='%{pts\:hms}':x=6:y=6:fontsize=20:fontcolor=white:box=1:boxcolor=black,tile=4x4" -frames:v 1 -update 1 sheet.png
```
Which (or the first) shot shows something: the overview with one tile per shot,
`select='eq(n\,0)+gt(scene\,0.1)'` and `tile=6x6`.

Exact time of a cut: scdet around the estimate (absolute with `-copyts`); sheets only
confirm the content:
```sh
retina -v error -ss T-3 -t 6 -copyts -an -i in.mp4 -vf "scale=480:-2,scdet=threshold=10,metadata=print:key=lavfi.scd.time:file=-" -f null -
```
When a gradual change (a fade, text, motion) starts: ONE fine sheet over the 2 s around
it. `drawtext` before `fps` labels each tile with its frame's own time; if the last tile
still shows the old state, move later:
```sh
retina -y -v error -ss T -t 2 -copyts -i in.mp4 -vf "scale=400:-2,drawtext=text='%{pts\:hms}':x=6:y=6:fontsize=20:fontcolor=white:box=1:boxcolor=black,fps=8,tile=4x4" -frames:v 1 -update 1 fine.png
```
Small text: at a frame where it is fully shown, crop it with a margin in fractions of the
frame read off the sheet (here 40% x 30% from 5%, 60%), enlarged 2x; never read it from a sheet.
If the crop misses the text, crop half the frame around it, then a smaller part:
```sh
retina -y -v error -ss T -i in.mp4 -frames:v 1 -vf "crop=iw*0.4:ih*0.3:iw*0.05:ih*0.6,scale=iw*2:-1" text.png
```
Flashes, black or white frames: mean luma of every frame (white about 235, black 16):
```sh
retina -v error -an -i in.mp4 -vf "scale=64:-2,signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-" -f null - | awk -F'[ :=]+' '/pts_time/{t=$NF}/YAVG/{print t,$NF}'
```
Cut times (one per line); black; silence and level; QA a render; cut; GIF; speech for STT:
```sh
retina -v error -an -i in.mp4 -vf "scale=480:-2,scdet=threshold=10,metadata=print:key=lavfi.scd.time:file=-" -f null - | awk -F= '/scd.time/{print $2}'
retina -hide_banner -an -i in.mp4 -vf "scale=480:-2,blackdetect=d=0.1" -f null -
retina -hide_banner -vn -i in.mp4 -af "silencedetect=n=-50dB:d=0.3,volumedetect" -f null -
retina -hide_banner -i out.mp4 -vf "blackdetect=d=0.1,freezedetect=n=-60dB:d=0.5" -af silencedetect=n=-50dB:d=1 -f null -
retina -y -ss 4 -i in.mp4 -t 2 -c:v libx264 -crf 16 clip.mp4
retina -y -i in.mp4 -t 3 -vf "fps=12,scale=480:-2,split[a][b];[a]palettegen[p];[b][p]paletteuse" out.gif
retina -y -i in.mp4 -vn -ar 16000 -ac 1 speech.wav
```
Several checks of a long 4K clip: do one pass with all the detectors in one `-vf`
(`scale=480:-2,scdet=threshold=10,blackdetect=d=0.1,freezedetect=n=-60dB:d=0.5`).
A long recording prints hundreds of silence lines: read their count and the longest instead:
```sh
retina -hide_banner -vn -i in.mp4 -af silencedetect=n=-50dB:d=0.3 -f null - 2>&1 | grep -o 'silence_end: [0-9.]* | silence_duration: [0-9.]*' | sort -t: -k3 -gr | awk 'NR<=5;{n++} END{print n" silences"}'
```
Loudness: `-af loudnorm=I=-16:TP=-1.5:LRA=11:print_format=json -f null -`. Music
under a voice: `[0:a][1:a]sidechaincompress=threshold=0.05:ratio=8[m];[m][1:a]amix=inputs=2`.

Not here: AV1 and MP3 encoders.
