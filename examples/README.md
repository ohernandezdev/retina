# Two ways to check an edit

[Fetch the six development files](../docs/FOOTAGE.md), put `retina` on PATH and change to
the download directory. The commands write new files.

## Check a title over moving footage

Look for cuts in the first 15 s of dr0nArt3's Segovia film, then look at the frames around the
one at 9.6 s and cut them out for a review.

```sh
retina -hide_banner -an -t 15 -i Xx-5LK-nin8.webm -vf "scale=480:-2,scdet=threshold=10" -f null -
retina -y -v error -copyts -ss 9.55 -i Xx-5LK-nin8.webm -vf "scale=520:-2,drawtext=text='%{pts\:hms}':x=8:y=8:fontsize=22:fontcolor=white:box=1:boxcolor=black,tile=3x1" -frames:v 1 segovia.png
retina -y -v error -ss 9.55 -i Xx-5LK-nin8.webm -frames:v 3 -c:v libx264 -crf 16 check.mp4
```

Open `segovia.png`. The middle frame (9.600 s) keeps the white title while the background goes
black. `check.mp4` holds the same three frames.

## Read an ingredient label

```sh
retina -y -v error -t 20 -copyts -i food24.webm -vf "scale=480:-2,select='eq(n\,0)+gt(scene\,0.3)',scale=390:-2,drawtext=text='%{pts\:hms}':x=8:y=8:fontsize=22:fontcolor=white:box=1:boxcolor=black,tile=4x3" -frames:v 1 recipe.png
retina -y -v error -ss 13.0 -i food24.webm -vf "crop=1160:740:2640:1160" -frames:v 1 lentils-crop.png
```

Open `recipe.png`. Tile 9 (13.020 s) shows the ingredient card. The crop of that frame at full
resolution reads "1/4 tsp cinnamon & cardamom powder".

[See the output, the credits and four more examples](../docs/CASE_STUDIES.md).
