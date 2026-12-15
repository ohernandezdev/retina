# Six details in 4K footage

[Fetch the six dev files](FOOTAGE.md) and run these commands in the download directory.
Every command is an FFmpeg command with `retina` in place of `ffmpeg`. The held-out split
played no part. Each image was checked at native size, frame by frame around the detail. Times are the stream's own timestamps (`-copyts`), as the labels on the tiles show.

Frames count from zero. The token figures are estimates for each image as Claude reads it:
width × height / 750, the rule that Anthropic publishes for vision input. They exclude the
text output, exploratory searches and the model's replies.

Two FFmpeg rules matter here, and Retina follows both:

- `-ss T` before `-i` starts at the frame that is on screen at time `T`. That frame can start
  a few milliseconds before `T`. Read the first label before you trust a range.
- `select` counts frames from the seek point, so `select='not(mod(n\,34))'` after `-ss`
  takes every 34th frame from the first one.

Only the jump in Segovia and the recipe cut came directly from a detector. For the other
examples the region and time were chosen after viewing the footage. These commands
reproduce the evidence. [`scripts/doc_commands.py`](../scripts/doc_commands.py)
runs the `retina` commands on this page and in the README.

## 1. Does the title drop out over Segovia?

**Only the background disappears.** The aqueduct is visible at 9.567 s. At 9.600 s the
background goes black behind “Segovia Invernal (Parte I)”. The square returns at 9.633 s.
An editor who checks a delivery can isolate that single frame before deciding to change the cut.

```sh
retina -hide_banner -an -t 15 -i Xx-5LK-nin8.webm -vf "scale=480:-2,scdet=threshold=10" -f null -
retina -y -v error -copyts -ss 9.55 -i Xx-5LK-nin8.webm -vf "scale=520:-2,drawtext=text='%{pts\:hms}':x=8:y=8:fontsize=22:fontcolor=white:box=1:boxcolor=black,tile=3x1" -frames:v 1 segovia.png
```

`scdet` prints four scores in the first 15 s: 44.5 at 0.1 s, **41.9 at 9.6 s**, 77.5 at
11.133 s and 28.3 at 11.167 s. It reports the jump to black. The return to the square at
9.633 s is not in that list. `scdet` scores how much the frame difference itself changes,
and the second jump is as large as the first.

![Snowy aqueduct, title on black, then aqueduct again](assets/segovia.png)

Time-labelled sheet from [Segovia Spain 4k Drone | Winter Cinematic Aerial Film](https://www.youtube.com/watch?v=Xx-5LK-nin8) by dr0nArt3 · [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

**607 tokens.** The detector finds the interruption. It cannot tell whether the edit was intentional.

## 2. Which frame shows the fins at Punta Roca?

For a surf highlight, choose **146.160 s** (frame 7308). At 145.480 s the surfer climbs the
wave. At 146.160 s the board turns nose down and the fins stand out against the spray. At
146.840 s the rider is crouched over the board again. The three views are 34 frames apart
in the 50 fps file.

```sh
retina -hide_banner -an -ss 145 -t 3 -copyts -i wU0SakpKJDk.webm -vf "scale=480:-2,scdet=threshold=10" -f null -
retina -y -v error -copyts -ss 145.47 -i wU0SakpKJDk.webm -vf "crop=2220:1010:1420:425,select='not(mod(n\,34))',scale=520:-2,drawtext=text='%{pts\:hms}':x=8:y=8:fontsize=22:fontcolor=white:box=1:boxcolor=black,tile=3x1" -frames:v 1 punta.png
retina -y -v error -ss 146.15 -i wU0SakpKJDk.webm -vf "crop=690:630:2220:570" -frames:v 1 punta-crop.png
```

![Surfer climbing the wave, pivoting above the crest and riding down through white water](assets/punta.png)

Time-labelled crop sequence from [Punta Roca Classic Perfection – El Salvador Surf 4K | March 21](https://www.youtube.com/watch?v=wU0SakpKJDk) by Pineapple Surf · [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

![Dark fins visible against the spray at the raised tail of the board](assets/punta-crop.png)

Native crop from [Punta Roca Classic Perfection – El Salvador Surf 4K | March 21](https://www.youtube.com/watch?v=wU0SakpKJDk) by Pineapple Surf · [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

**1,071 tokens** (491 + 580). `scdet` prints no score in these 3 s: a turn is not a cut.
The pose is almost the same one frame earlier. Either frame works for a still. The spray
hides the contact with the water, so the frames cannot show how long the board was airborne.

## 3. How long is the amber pulse above the truck cab?

In this maintenance recording, the right lamp is dark at 2.703 s, lit at 2.719, 2.736 and
2.753 s, and dark again at 2.769 s. **Three frames** at 59.94 fps give a pulse of about
50 ms. The larger view at 2.753 s places the lamp above the white cab.

```sh
retina -hide_banner -an -ss 2 -t 2 -copyts -i traffic42.webm -vf "scale=480:-2,scdet=threshold=10" -f null -
retina -y -v error -copyts -ss 2.70 -i traffic42.webm -vf "crop=470:300:2260:820,scale=312:-2,drawtext=text='%{pts\:hms}':x=4:y=4:fontsize=16:fontcolor=white:box=1:boxcolor=black,tile=5x1" -frames:v 1 beacon.png
retina -y -v error -ss 2.75 -i traffic42.webm -vf "crop=1140:800:1770:710" -frames:v 1 beacon-crop.png
```

![Five consecutive frames show off, on, on, on, off](assets/beacon.png)

Time-labelled sheet from [Traffic signal outage in Crest Hill, Illinois during heavy winds - Video.webm](https://commons.wikimedia.org/wiki/File:Traffic_signal_outage_in_Crest_Hill,_Illinois_during_heavy_winds_-_Video.webm) by Illinois_Roadbuff (Rogue Jr) · [CC BY 4.0](https://creativecommons.org/licenses/by/4.0).

![Amber light on the equipment above the white cab](assets/beacon-crop.png)

Native crop from [Traffic signal outage in Crest Hill, Illinois during heavy winds - Video.webm](https://commons.wikimedia.org/wiki/File:Traffic_signal_outage_in_Crest_Hill,_Illinois_during_heavy_winds_-_Video.webm) by Illinois_Roadbuff (Rogue Jr) · [CC BY 4.0](https://creativecommons.org/licenses/by/4.0).

**1,632 tokens** (416 + 1,216). `scdet` prints no score: a lamp this small does not change
the whole frame. The boom hides part of the sign. Only the last digit, 5, is clear, so these
frames cannot show the speed limit.

## 4. What quantity belongs in the recipe subtitles?

The lentils drain at 12.978 s. The next shot starts at **13.020 s**. Its lower right reads
**1/4 tsp cinnamon & cardamom powder**. The frame at 13.061 s confirms the label. The card
gives one measure for the mixture.

```sh
retina -hide_banner -an -t 20 -copyts -i food24.webm -vf "scale=480:-2,scdet=threshold=10" -f null -
retina -y -v error -t 20 -copyts -i food24.webm -vf "scale=480:-2,select='eq(n\,0)+gt(scene\,0.3)',scale=390:-2,drawtext=text='%{pts\:hms}':x=8:y=8:fontsize=22:fontcolor=white:box=1:boxcolor=black,tile=4x3" -frames:v 1 recipe.png
retina -y -v error -copyts -ss 12.96 -i food24.webm -vf "scale=520:-2,drawtext=text='%{pts\:hms}':x=8:y=8:fontsize=22:fontcolor=white:box=1:boxcolor=black,tile=3x1" -frames:v 1 lentils.png
retina -y -v error -ss 13.0 -i food24.webm -vf "crop=1160:740:2640:1160" -frames:v 1 lentils-crop.png
```

`scdet` prints 11 cuts in the first 20 s. One is **24.2 at 13.02 s**. The overview has one
tile for each shot, and the ninth tile is the ingredient card.

![Twelve shots, including the ingredient card at tile nine](assets/recipe.png)

Time-labelled sheet from [Easy Maldivian Dessert Recipe - Maldives Traditional Food.webm](https://commons.wikimedia.org/wiki/File:Easy_Maldivian_Dessert_Recipe_-_Maldives_Traditional_Food.webm) by Shaai Sattar · [CC BY 3.0](https://creativecommons.org/licenses/by/3.0).

![Cut from draining lentils to the labelled ingredients](assets/lentils.png)

Time-labelled sheet from [Easy Maldivian Dessert Recipe - Maldives Traditional Food.webm](https://commons.wikimedia.org/wiki/File:Easy_Maldivian_Dessert_Recipe_-_Maldives_Traditional_Food.webm) by Shaai Sattar · [CC BY 3.0](https://creativecommons.org/licenses/by/3.0).

![One quarter teaspoon cinnamon and cardamom powder](assets/lentils-crop.png)

Native crop from [Easy Maldivian Dessert Recipe - Maldives Traditional Food.webm](https://commons.wikimedia.org/wiki/File:Easy_Maldivian_Dessert_Recipe_-_Maldives_Traditional_Food.webm) by Shaai Sattar · [CC BY 3.0](https://creativecommons.org/licenses/by/3.0).

**3,125 tokens** for the three images (1,373 + 607 + 1,145). The sheet text is too small to
read the quantity with confidence. The native crop makes it clear.

## 5. Will a title cover the lava fountain in Iceland?

A title across the top 96 pixels would overlap the spray for **18 frames** in this shot.
At 1.168 s the bright lava is well below the top. At 3.170 s orange droplets reach the top
rows. By 5.172 s the fountain has gone down. The three tiles are 60 frames apart.

```sh
retina -hide_banner -an -t 6 -i iceland.webm -vf "scale=480:-2,scdet=threshold=10" -f null -
retina -y -v error -copyts -ss 1.16 -i iceland.webm -vf "crop=3320:1400:340:0,select='not(mod(n\,60))',scale=520:-2,drawtext=text='%{pts\:hms}':x=8:y=8:fontsize=22:fontcolor=white:box=1:boxcolor=black,tile=3x1" -frames:v 1 volcano.png
retina -y -v error -ss 3.16 -i iceland.webm -vf "crop=760:660:1730:0" -frames:v 1 volcano-crop.png
```

![Lava building, rising high above the crater and settling back into the pool](assets/volcano.png)

Time-labelled crop sequence from [007 Volcano eruption of Litli-Hrútur in Iceland in 2023](https://commons.wikimedia.org/wiki/File:007_Volcano_eruption_of_Litli-Hr%C3%BAtur_in_Iceland_in_2023_Video_by_Giles_Laurent.webm) © Giles Laurent · [gileslaurent.com](https://gileslaurent.com) · [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0).

![Orange fragments separating from the top of the lava jet against the smoke](assets/volcano-crop.png)

Native crop from [007 Volcano eruption of Litli-Hrútur in Iceland in 2023](https://commons.wikimedia.org/wiki/File:007_Volcano_eruption_of_Litli-Hr%C3%BAtur_in_Iceland_in_2023_Video_by_Giles_Laurent.webm) © Giles Laurent · [gileslaurent.com](https://gileslaurent.com) · [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0).

**1,127 tokens** (458 + 669). `scdet` prints no score. The sheet shows why placement matters,
but three samples cannot give the duration.

To check the boundary, export the title area of 121 frames from 1.168 s. Then count the frames
that have at least one orange pixel (8-bit RGB, R > 200, G < 170, B < 100). This colour rule
is specific to this shot. Frames 55 to 72 of the export match: 3.003 s to 3.570 s. The first
clear frame is at 3.604 s.

```sh
mkdir -p plume && retina -y -v error -ss 1.16 -i iceland.webm -vf "crop=3840:96:0:0" -frames:v 121 plume/%03d.png
```

## 6. What is hanging from the mallard’s bill?

For a wildlife caption, “lifting a green strand from the water” is supported by the frames at
4.538, 4.555 and **4.571 s**. At 4.571 s a dark stem is visible behind the translucent green
material. The crop cannot show its species or whether the bird swallows it.

```sh
retina -hide_banner -an -t 7 -i wildlife2.webm -vf "scale=480:-2,scdet=threshold=10" -f null -
retina -y -v error -copyts -ss 4.53 -i wildlife2.webm -vf "scale=520:-2,drawtext=text='%{pts\:hms}':x=8:y=8:fontsize=22:fontcolor=white:box=1:boxcolor=black,tile=3x1" -frames:v 1 mallard.png
retina -y -v error -ss 4.57 -i wildlife2.webm -vf "crop=900:720:840:760" -frames:v 1 mallard-crop.png
```

![Mallard lifting its bill over the pond](assets/mallard.png)

Time-labelled sheet from [20240409 mallard hen canoe meadows.webm](https://commons.wikimedia.org/wiki/File:20240409_mallard_hen_canoe_meadows.webm) by Paul Danese · [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0).

![Green strand between the bill and the pond](assets/mallard-crop.png)

Native crop from [20240409 mallard hen canoe meadows.webm](https://commons.wikimedia.org/wiki/File:20240409_mallard_hen_canoe_meadows.webm) by Paul Danese · [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0).

**1,471 tokens** (607 + 864). `scdet` prints no score for the gradual lift. The selected
frame shows the lift in progress.

## What the detectors missed

In four of the six examples, `scdet` printed nothing for the detail that mattered: a surf
turn, a 50 ms lamp, a lava jet and a slow head movement. A detector finds cuts and flashes.
It does not know your question. When the detail is small or gradual, look at a fine sheet
of the interval and crop one frame at full resolution.

## Use it like FFmpeg

For these additional examples, [fetch all 15 development clips](FOOTAGE.md)
(`selection=dev`). [`scripts/doc_commands.py`](../scripts/doc_commands.py) checks
that the commands print the lines shown below.

**A storyboard of a 3 min 23 s film**, 16 tiles, one every 12.7 s (duration / 16):

```sh
retina probe -v error -show_entries format=duration -of csv=p=0 Xx-5LK-nin8.webm
retina -y -v error -i Xx-5LK-nin8.webm -vf "select='isnan(prev_selected_t)+gte(t-prev_selected_t\,12.7)',scale=400:-2,drawtext=text='%{pts\:hms}':x=6:y=6:fontsize=20:fontcolor=white:box=1:boxcolor=black,tile=4x4" -frames:v 1 -update 1 -q:v 3 sheet.jpg
```

```text
203.500000
```

![Sixteen time-labelled tiles of Segovia in winter: the Alcázar, the cathedral and the aqueduct](assets/segovia-sheet.jpg)

<sub>Sheet from the same Segovia film by dr0nArt3 · [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Retina scaled and labelled the frames.</sub>

**A written log with exact times.** Cuts and black frames in the first 15 s:

```sh
retina -hide_banner -an -t 15 -i Xx-5LK-nin8.webm -vf "scale=480:-2,scdet=threshold=10,blackdetect=d=0:pix_th=0.1" -f null -
```

```text
[scdet @ 0x…] lavfi.scd.score: 44.535, lavfi.scd.time: 0.1
[scdet @ 0x…] lavfi.scd.score: 41.862, lavfi.scd.time: 9.6
[scdet @ 0x…] lavfi.scd.score: 77.464, lavfi.scd.time: 11.133
[scdet @ 0x…] lavfi.scd.score: 28.298, lavfi.scd.time: 11.167
[blackdetect @ 0x…] black_start:0.1 black_end:0.233 black_duration:0.133
[blackdetect @ 0x…] black_start:0.3 black_end:0.333 black_duration:0.033
```

The line at 9.6 s is the single frame of the title on black that the [first example](#1-does-the-title-drop-out-over-segovia) shows.

**A close-up at full resolution**, here the fins of a surfboard at 146.16 s
([the whole example](#2-which-frame-shows-the-fins-at-punta-roca)):

```sh
retina -y -v error -ss 146.15 -i wU0SakpKJDk.webm -vf "crop=690:630:2220:570" -frames:v 1 punta-crop.png
```

**Check a render** for black, frozen and silent parts:

```sh
retina -hide_banner -i 4k-coast13.webm -vf "blackdetect=d=0.1,freezedetect=n=-60dB:d=0.3" -af silencedetect=n=-50dB:d=1 -f null -
```

```text
[freezedetect @ 0x…] lavfi.freezedetect.freeze_start: 101.81
[blackdetect @ 0x…] black_start:101.81 black_end:103.228 black_duration:1.418
```

**Speech for a transcription model:**

```sh
retina -y -v error -i food24.webm -vn -ar 16000 -ac 1 speech.wav
```

**Encode rendered frames** (the step that HTML-to-video tools give to FFmpeg):

```sh
mkdir -p frames && retina -y -v error -t 2 -i iceland.webm -vf scale=1280:-2 frames/frame_%04d.png
retina -y -v error -framerate 30 -i frames/frame_%04d.png -c:v libx264 -crf 18 -pix_fmt yuv420p render.mp4
```

## Credits

Each sheet and crop above is released under the linked source licence, including ShareAlike
where indicated. Retina cropped, resized and labelled the frames. Single crops keep the
source pixel dimensions of the selected region.
