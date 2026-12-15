#!/bin/bash
# Bit-exactness of Retina's libavc/libhevc wrappers on another architecture (AArch64 NEON),
# against FFmpeg's framemd5. Builds the static libraries with cargo for TARGET, links
# harness.c against them and runs it (through qemu-aarch64 when the host is not AArch64).
#
#   scripts/ittiam-check/check.sh aarch64-unknown-linux-gnu clip.mp4 [clip.mp4...]
#
# Needs: aarch64-linux-gnu-gcc (and qemu-aarch64 on x86 hosts), ffmpeg, ffprobe, python3.
# Each clip runs as: libavc 1 thread NEON and generic C, libavc frame threads (4, 8) NEON;
# HEVC clips as libhevc 1, 4 and 8 threads (8: frame threads), NEON and generic.
set -euo pipefail
target=$1; shift
here=$(cd "$(dirname "$0")" && pwd); repo=$(cd "$here/../.." && pwd)
work=${WORK:-$(mktemp -d)}
# Every program below runs under a memory limit and a time limit.
limited() { python3 "$repo/scripts/guard.py" -- "$@"; }
ffmpeg() { limited ffmpeg "$@"; }
ffprobe() { limited ffprobe "$@"; }
export CC_aarch64_unknown_linux_gnu=${CC_aarch64_unknown_linux_gnu:-aarch64-linux-gnu-gcc}
export CXX_aarch64_unknown_linux_gnu=${CXX_aarch64_unknown_linux_gnu:-aarch64-linux-gnu-g++}
export AR_aarch64_unknown_linux_gnu=${AR_aarch64_unknown_linux_gnu:-aarch64-linux-gnu-ar}
(cd "$repo" && CARGO_TARGET_DIR="$work/target" cargo check --release --locked --target "$target" -p retina >/dev/null 2>&1)
avc=$(ls -t $(find "$work/target/$target/release/build" -name libretina_libavc_generic.a) | head -1)
hevc=$(dirname "$avc")/libretina_libhevc_generic.a
"$CC_aarch64_unknown_linux_gnu" -O2 -DARMV8 -I"$repo/crates/retina/third_party" -o "$work/harness" "$here/harness.c" "$avc" "$hevc" -lpthread -static
run=""; [ "$(uname -m)" = aarch64 ] || run="qemu-aarch64"
for clip in "$@"; do
  codec=$(ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,pix_fmt -of csv=p=0 "$clip")
  wh=$(ffprobe -v error -select_streams v:0 -show_entries stream=width,height -of csv=p=0:s=x "$clip" | tr x ' ')
  px=1; pf=yuv420p; case $codec in *10le*) px=2; pf=yuv420p10le;; esac
  ffmpeg -v error -noautorotate -i "$clip" -map 0:v:0 -pix_fmt $pf -f framemd5 - | grep -v '^#' | awk -F, '{print $6}' | tr -d ' ' > "$work/ref.md5"
  case $codec in
    h264*) ffmpeg -v error -y -i "$clip" -map 0:v:0 -c copy -bsf:v h264_mp4toannexb,h264_metadata=aud=insert -f h264 "$work/s.bin"; modes=("avc 4 1" "avc 0 1" "avcmt 4 4" "avcmt 4 8");;
    hevc*) ffmpeg -v error -y -i "$clip" -map 0:v:0 -c copy -bsf:v hevc_mp4toannexb,hevc_metadata=aud=insert -f hevc "$work/s.bin"; modes=("hevc 4 1" "hevc 4 4" "hevc 4 8" "hevc 0 1");;
    *) echo "skip $clip ($codec)"; continue;;
  esac
  for m in "${modes[@]}"; do
    limited $run "$work/harness" $m "$work/s.bin" 2>/dev/null | python3 "$here/md5frames.py" $wh $px > "$work/got.md5"
    echo "$(basename "$clip") $m: $(wc -l < "$work/got.md5")/$(wc -l < "$work/ref.md5") frames, $(diff "$work/ref.md5" "$work/got.md5" | grep -c '^<' || true) differ"
  done
done
