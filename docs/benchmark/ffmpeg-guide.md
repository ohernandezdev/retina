# FFmpeg expert guide: look inside, listen to and cut a video

You cannot watch a video. You can run `ffmpeg`, `ffprobe` and `python3` (with Pillow and numpy),
and you can open PNG/JPEG images with your Read tool. This guide gives you tested recipes that
are fast on 4K footage and cheap in tokens. All recipes are plain FFmpeg 8 / Python 3.

## Cost and speed rules

- An image you open costs about `width × height / 750` tokens (a 1600×900 sheet ≈ 1,900
  tokens). Keep images at most 1600 px on the long edge. One contact sheet of 12-20 tiles
  replaces 12-20 separate frames. Crop at native resolution when you need to read small text:
  a 600×300 crop of a 4K frame costs ~240 tokens and keeps every pixel.
- Measure with numbers first (scene scores, per-frame luma, audio levels), then open only the
  images that answer the question.
- Decoding 4K is the slow part. Always scale down **inside the same filter graph** right after
  decoding (`scale=480:-2`), use `-an` when you do not need audio, and `-ss` **before** `-i` to
  seek (fast and frame-accurate when decoding: ffmpeg decodes from the previous key frame and
  drops frames before the target).
- Add `-hide_banner -v error` (or `-v info` when a filter prints what you need) to keep output short.

## 1. Probe

```sh
ffprobe -v error -show_entries format=duration:stream=index,codec_type,codec_name,width,height,r_frame_rate,avg_frame_rate,sample_rate,channels -of json video.webm
# Every video frame's timestamp and key-frame flag (no decoding, fast). Frame n = n-th line (from 0).
ffprobe -v error -select_streams v:0 -show_entries packet=pts_time,flags -of csv=p=0 video.webm | sort -t, -k1,1g > frames.csv
# Key frames only:
grep ',K' frames.csv | cut -d, -f1
```

Times below are seconds from the first video frame. If the first frame's `pts_time` is not 0,
subtract it. Frame `n` of a constant-rate video starts at `n / fps`; for variable rate use
`frames.csv`.

## 2. Contact sheet with times burned in

```sh
# 16 tiles evenly spaced over a D-second video: one frame every STEP = D/16 seconds, 4x4, 400 px tiles.
# select keeps each frame's own timestamp, so the burned-in label is the true time of that frame.
ffmpeg -hide_banner -v error -an -i video.webm -vf "select='isnan(prev_selected_t)+gte(t-prev_selected_t\,STEP)',scale=400:-2,drawtext=text='%{pts\:hms}':x=6:y=6:fontsize=20:fontcolor=white:box=1:boxcolor=black@0.6,tile=4x4:padding=4:margin=4" -fps_mode vfr -frames:v 1 -update 1 sheet.png
# One tile per detected shot (see section 3) - pass the start times you found:
ffmpeg -hide_banner -v error -an -i video.webm -vf "select='gt(scene,0.25)+eq(n,0)',scale=400:-2,drawtext=text='%{pts\:hms} f%{n}':x=6:y=6:fontsize=20:fontcolor=white:box=1:boxcolor=black@0.6,tile=4x4:padding=4:margin=4" -fps_mode vfr -frames:v 1 -update 1 shots.png
# A window, every frame from frame A to B (inclusive) - for short events:
ffmpeg -hide_banner -v error -an -i video.webm -vf "select='between(n,A,B)',scale=480:-2,drawtext=text='%{pts\:hms} n=%{n}':x=6:y=6:fontsize=20:fontcolor=white:box=1:boxcolor=black@0.6,tile=4x2" -fps_mode vfr -frames:v 1 -update 1 window.png
```

Do not build labelled sheets with `fps=N/D`: the fps filter re-times frames, so its `pts` label
is the output slot, which can be up to half a step away from the frame actually shown.
Note `%{n}` inside a `select` chain counts *selected* frames; to label the source frame number,
compute it from the time (`t × fps`). Faster window: seek first, `-ss T0 -i video.webm -t DUR`,
then `pts` restarts at 0 unless you add `-copyts`.

## 3. Shots and scene changes

```sh
# scdet prints every cut with its time and score (score 0-100; threshold 10 is a good start)
ffmpeg -hide_banner -an -i video.webm -vf "scale=480:-2,scdet=threshold=10" -f null - 2>&1 | grep -o 'lavfi.scd.time: [0-9.]*\|lavfi.scd.score: [0-9.]*' | paste - -
# Same with select + showinfo (prints n, pts_time per cut)
ffmpeg -hide_banner -an -i video.webm -vf "scale=480:-2,select='gt(scene,0.3)',showinfo" -f null - 2>&1 | grep -o 'n: *[0-9]* .*pts_time:[0-9.]*'
```

Dissolves and fast camera motion give middling scores: look at a sheet before you trust a list.

## 4. Per-frame scan in Python (black, flash, freeze, jumps, brightness, motion)

The most precise tool you have: decode once at low resolution and measure every frame.

```python
import subprocess, numpy as np
src, W, H = "video.webm", 160, 90
pts = sorted(float(l.split(',')[0]) for l in subprocess.run(
    ["ffprobe","-v","error","-select_streams","v:0","-show_entries","packet=pts_time","-of","csv=p=0",src],
    capture_output=True, text=True).stdout.split() if l.split(',')[0] not in ("", "N/A"))
raw = subprocess.run(["ffmpeg","-v","error","-an","-i",src,"-vf",f"scale={W}:{H}:flags=area,format=rgb24",
                      "-fps_mode","passthrough","-f","rawvideo","-"], capture_output=True).stdout
f = np.frombuffer(raw, np.uint8).reshape(-1, H, W, 3).astype(np.float32)
t0 = pts[0]; t = np.array(pts[:len(f)]) - t0
luma = f.mean(axis=(1, 2, 3))                       # brightness per frame
diff = np.r_[0, np.abs(np.diff(f, axis=0)).mean(axis=(1, 2, 3))]   # change from previous frame
for i in np.argsort(-diff)[:15]: print(f"frame {i} t={t[i]:.3f}s diff={diff[i]:.1f} luma={luma[i]:.1f}")
print("black frames:", [i for i in range(len(f)) if luma[i] < 16][:50])
print("repeated frames:", [i for i in range(1, len(f)) if diff[i] < 0.05][:50])
```

- **Cut**: one frame with a large `diff` and normal frames around it.
- **Flash / single bad frame**: `diff[i]` and `diff[i+1]` both large while `|f[i+1]-f[i-1]|` is small.
- **Black**: luma below ~16 (on 0-255). **Freeze**: a run of `diff ≈ 0` while the rest moves.
- Restrict to a region with `f[:, y0:y1, x0:x1]` (scale your 4K coordinates by W/3840).
- Built-in filters do the same in one pass:
  `blackdetect=d=0.03:pix_th=0.1`, `freezedetect=n=-60dB:d=0.5`,
  `signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=yavg.txt`.

## 5. Look closer: native-resolution crops

```sh
ffmpeg -hide_banner -v error -ss 12.345 -i video.webm -frames:v 1 frame.png                         # full frame (4K: big - crop or scale it)
ffmpeg -hide_banner -v error -ss 12.345 -i video.webm -frames:v 1 -vf "crop=1200:600:2400:1400" crop.png   # w:h:x:y in source pixels
ffmpeg -hide_banner -v error -ss 12.345 -i video.webm -frames:v 1 -vf "scale=1600:-2" view.png      # whole picture, readable size
```

With Pillow you can tile several crops, enlarge (`Image.resize(..., Image.LANCZOS)`) or
annotate them before opening one image. For a count, crop the region and enlarge it rather than
counting on a downscaled frame.

## 6. Audio: levels, loudest moment, silence, speech start

```sh
# Silences (below -50 dBFS for >= 0.3 s): prints silence_start / silence_end
ffmpeg -hide_banner -vn -i video.webm -af silencedetect=n=-50dB:d=0.3 -f null - 2>&1 | grep silence_
# Overall level and peak
ffmpeg -hide_banner -vn -i video.webm -af volumedetect -f null - 2>&1 | grep -E 'mean_volume|max_volume'
# Loudness over time (momentary, every 100 ms) - find the loudest moment
ffmpeg -hide_banner -vn -i video.webm -af "ebur128=metadata=1,ametadata=print:key=lavfi.r128.M:file=loud.txt" -f null - 2>/dev/null
paste -d' ' - - < loud.txt | sed -E 's/.*pts_time:([0-9.]+).*=(.*)/\1 \2/' | sort -k2 -gr | head   # time, LUFS
# RMS and peak per 50 ms window (precise onsets: a hit, a shout, speech start)
ffmpeg -hide_banner -vn -i video.webm -af "asetnsamples=n=2400:p=0,astats=metadata=1:reset=1,ametadata=print:key=lavfi.astats.Overall.RMS_level:file=rms.txt" -f null - 2>/dev/null
# Speech band only (makes voice stand out against wind or music)
ffmpeg -hide_banner -vn -i video.webm -af "highpass=f=300,lowpass=f=3400,silencedetect=n=-45dB:d=0.3" -f null - 2>&1 | grep silence_
```

`asetnsamples=n=2400` is 50 ms at 48 kHz (use 2205 for 44.1 kHz). The audio track can be
longer or shorter than the video, and may start late: check `start_time` with `ffprobe -show_streams`.
The times above are on the audio's own timeline; subtract the video's first `pts_time` if it is not 0.
A track that decodes to digital silence has `max_volume: -91 dB` or `-inf`.

## 7. Cut, join, convert

```sh
# Fast, lossless, key-frame aligned (starts at the key frame at or before -ss):
ffmpeg -hide_banner -v error -ss 10 -i video.webm -t 5 -c copy -avoid_negative_ts make_zero cut.webm
# Frame-exact (re-encode): frames with time in [S, E). Seeking before -i is accurate when re-encoding.
ffmpeg -hide_banner -v error -ss S -i video.webm -t (E-S) -c:v libx264 -crf 16 -preset medium -pix_fmt yuv420p -c:a aac -b:a 192k cut.mp4
# Frame-exact by frame number: frames A .. B-1 (TA, TB = their start times in seconds, as numbers)
ffmpeg -hide_banner -v error -i video.webm -vf "trim=start_frame=A:end_frame=B,setpts=PTS-STARTPTS" -af "atrim=start=TA:end=TB,asetpts=PTS-STARTPTS" -c:v libx264 -crf 16 -pix_fmt yuv420p -c:a aac -b:a 192k cut.mp4
# Verify: count the frames and check the first and last frame
ffprobe -v error -count_frames -select_streams v:0 -show_entries stream=nb_read_frames,duration -of csv=p=0 cut.mp4
ffmpeg -v error -i cut.mp4 -vf "select='eq(n,0)',scale=640:-2" -frames:v 1 first.png
# Join clips with the same codec/size (concat demuxer, no re-encode)
printf "file '%s'\n" a.mp4 b.mp4 > list.txt && ffmpeg -v error -f concat -safe 0 -i list.txt -c copy joined.mp4
# GIF (good palette) and animated WebP
ffmpeg -v error -i cut.mp4 -vf "fps=12,scale=480:-2:flags=lanczos,split[a][b];[a]palettegen[p];[b][p]paletteuse" out.gif
ffmpeg -v error -i cut.mp4 -vf "fps=12,scale=480:-2" -c:v libwebp -loop 0 -q:v 75 out.webp
```

Seek with `-ss` before `-i` and give `-t`: ffmpeg starts on the first frame whose time is at or
after `S`. Always verify a cut by counting frames and looking at its first and last frame.

## 8. Recipes

- **When does X happen?** Contact sheet over the whole video → narrow the window → sheet of every
  frame in the window (section 2) → report the first frame where X is true, with its time.
- **Read text or a number:** find the moment on a sheet, then one native-resolution crop.
- **Count objects or events:** for objects, a native crop of one frame, enlarged; for events
  over time (cuts, flashes, jumps) the per-frame scan or scdet, then confirm on a sheet.
- **Glitch, flash, black frame, freeze:** per-frame scan (section 4) or blackdetect/freezedetect,
  then a sheet of every frame around each candidate.
- **Describe a shot:** scdet for the shot boundaries, then a sheet with 2-4 tiles per shot.
- **Audio:** section 6; match times to the picture with a sheet around the time.
- **Edit task:** frame-exact cut (section 7), then verify frame count, first and last frame.
