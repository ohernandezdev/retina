# Fetch the 4K footage

The [manifest](../bench/footage.json) pins 44 original downloads. The 15 dev clips
are available for examples. Leave the other 29 (66%) sealed for the next benchmark.
The split was fixed by source ID before inspecting frames. No agent in the benchmark has
seen a held-out clip. `aerial-alps2` and `drone-spain18` come from the held-out set. The decoder
speed work was timed on them (they are the sources of the H.264, HEVC and VP8 speed clips), so
they are not held out for speed; no agent run and no compatibility case has used them. The agent
skill's recipes were tuned on the development clips.

From the repository root, use Bash, jq, curl, yt-dlp and GNU sha256sum.
No Rust toolchain or transcoder is needed. The default selection is the six
[worked examples](CASE_STUDIES.md). Set `selection=dev` for all development
clips or `selection=held-out` only when staging the evaluation data.
On macOS with no GNU coreutils, substitute `shasum -a 256` for `sha256sum`.

```bash
(
  set -euo pipefail
  dir="${RETINA_CORPUS:-$HOME/Videos/retina-real-corpus}"
  mkdir -p "$dir"
  jq -r --arg s "${selection:-examples}" '
    .[0].corpus[] |
    select(if $s == "examples" then
      (.id | IN("Xx-5LK-nin8","wU0SakpKJDk","traffic42","food24","iceland","wildlife2"))
    else .split == $s end) |
    [.file, .sha256, (.format_id // "-"), .url] | @tsv
  ' bench/footage.json |
  while IFS=$'\t' read -r file hash format url; do
    dest="$dir/$file"
    if [[ -f "$dest" ]]; then
      printf '%s  %s\n' "$hash" "$dest" | sha256sum -c -
      continue
    fi
    if [[ "$format" == "-" ]]; then
      curl -fSL --retry 3 -A "RetinaCorpus/1.0 (https://github.com/ohernandezdev/retina)" \
        "$url" -o "$dest.download"
    else
      licence=$(yt-dlp --no-playlist --print license "$url" </dev/null)
      [[ "$licence" == "Creative Commons Attribution license (reuse allowed)" ]] || exit 1
      yt-dlp --no-playlist -f "$format" -o "$dest.download" "$url" </dev/null
    fi
    printf '%s  %s\n' "$hash" "$dest.download" | sha256sum -c -
    mv "$dest.download" "$dest"
  done
)
```

A changed hash or missing format needs investigation. Keep the pinned hashes frozen.
YouTube can replace a stream at the same URL. Its three entries use the original
video-only VP9 format IDs, with no audio merge. Commons URLs point to the uploaded
WebM files. Both sources use compressed media. No file was re-encoded for this corpus.

## Reading the index

Use `jq '.[0].corpus' bench/footage.json` for the complete study array.
Only those inner records belong to this benchmark. The CLI does not need the manifest.

- `duration_s` measures the video from its first to last timestamp plus one average
  frame interval. `container_duration_s` can include trailing audio.
- `fps` is the average packet rate from video timestamps. 23.976 is the fractional
  24 fps rate. `pts_step_ms` gives the smallest and largest timestamp steps.
  A 16–17 ms spread is normal for a 60 fps WebM. The conference recordings
  have larger variations. `bitrate_bps` is the average for the file including audio.
- All files measure 3840×2160. The two desktop captures compress to under 1.5 Mb/s.
  The moving camera footage has much higher rates. Metadata alone cannot establish
  visual quality. Held-out checks were limited to provenance, file integrity and
  stream metadata.

## Rights and reuse

Each entry includes a source page, author, attribution, licence link and SHA-256.
The licence information comes from the [Commons file pages](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia)
or the [YouTube Creative Commons field](https://support.google.com/youtube/answer/2797468?hl=en).
Retain the title, author, source and licence with any reused frames and describe changes.
Publish adaptations of ShareAlike material under the corresponding ShareAlike licence.
The software's MIT licence does not cover the footage. Check the source page for
third-party credits and any additional rights relevant to your use.
