#!/usr/bin/env bash
# Make the 4K speed clips of docs/bench/speed-final.md from the
# footage corpus (docs/FOOTAGE.md), with FFmpeg 8 on PATH:
#
#   scripts/speed_clips.sh CORPUS_DIR OUT_DIR
#
# CORPUS_DIR holds aerial-alps2.webm, drone-spain18.webm and 4k-coast13.webm (fetch them with
# docs/FOOTAGE.md: the first two are in selection=held-out, 4k-coast13 in selection=dev).
# x264 and x265 versions change the encoded bytes, so re-made H.264 and HEVC clips are close to
# the measured ones, not identical; the VP8 and VP9 clips are stream copies and are identical.
set -euo pipefail
corpus=${1:?usage: scripts/speed_clips.sh CORPUS_DIR OUT_DIR}
out=${2:?usage: scripts/speed_clips.sh CORPUS_DIR OUT_DIR}
for f in aerial-alps2.webm drone-spain18.webm 4k-coast13.webm; do
  [ -f "$corpus/$f" ] || { echo "missing $corpus/$f (see docs/FOOTAGE.md)" >&2; exit 1; }
done
command -v ffmpeg > /dev/null || { echo "ffmpeg (8.x) is not on PATH" >&2; exit 1; }
mkdir -p "$out"
# Under a memory limit and a time limit (two hours: x265 at 4K is slow).
guard="$(cd "$(dirname "$0")" && pwd)/guard.py"
ff() { python3 "$guard" --timeout 7200 -- ffmpeg -hide_banner -v error -nostdin -y "$@"; }
# H.264 and HEVC: the first 60 s of aerial-alps2, x264 medium CRF 23 and x265 fast CRF 26.
ff -i "$corpus/aerial-alps2.webm" -t 60 -map 0:v:0 -c:v libx264 -preset medium -crf 23 -pix_fmt yuv420p "$out/h264_4k.mp4"
ff -i "$corpus/aerial-alps2.webm" -t 60 -map 0:v:0 -c:v libx265 -preset fast -crf 26 -pix_fmt yuv420p -tag:v hvc1 "$out/hevc_4k.mp4"
# A phone-like H.264: 30 s, x264 veryfast, a key frame every 60 frames.
ff -i "$corpus/aerial-alps2.webm" -t 30 -map 0:v:0 -c:v libx264 -preset veryfast -g 60 -pix_fmt yuv420p "$out/h264_4k_gop2s.mp4"
# VP8 and VP9: the first 30 s, stream copies.
ff -i "$corpus/drone-spain18.webm" -t 30 -map 0:v:0 -c copy "$out/vp8_4k.webm"
ff -i "$corpus/4k-coast13.webm" -t 30 -map 0:v:0 -c copy "$out/vp9_4k.webm"
ls -l "$out"
