#!/usr/bin/env bash
# FFmpeg-compatibility suite: every corpus command run by ffmpeg/ffprobe (the oracle) and by
# retina, compared by the harness. Needs ffmpeg and ffprobe on PATH (the product never calls them).
#
#   scripts/compat.sh [--family A|B|C|D|all] [--fast|--release] [--only REGEX] [--fuzz N] [--fuzz-set core|compose] [--seed S] [--timing-gate]
#
# --fast (default): 6 s excerpts of the dev clips, one clip per row, 10 to 20 minutes.
# --release: every clip per row, plus the full-length clips.
# It needs the 15 development clips (docs/FOOTAGE.md with selection=dev) and stops, naming them,
# when a selected case has no input.
# Builds target/release/retina first. Prints a table (status, row, family, id, clip, speed ratio
# retina/ffmpeg, token proxy retina/ffmpeg, detail), then two results:
#   output: FAIL on any MISMATCH, ERROR, UNSUPPORTED, ORACLE_FAIL or HARNESS_ERROR row.
#   timing: the rows slower than FFmpeg or than the baseline (SLOW, REGRESSED), all listed.
# Exit status: 0 the output passes, slow rows or not; 1 the output fails; 2 it could not run;
# 3 with --timing-gate, when the output passes and the timing does not.
set -euo pipefail
cd "$(dirname "$0")/.."
args=()
while [ $# -gt 0 ]; do
  case "$1" in
    --fast) shift ;;
    --release) args+=(--release); shift ;;
    --family|--only|--fuzz|--fuzz-kind|--fuzz-set|--seed|--jobs|--cpus-per-job|--retina) args+=("$1" "$2"); shift 2 ;;
    *) args+=("$1"); shift ;;
  esac
done
# The reference tools, Python and its packages are checked by compat.py before anything runs.
command -v python3 >/dev/null || { echo "compat.sh needs Python 3.11 or later" >&2; exit 2; }
python3 tests/compat/compat.py --check-setup
cargo build --release --locked -j "${CARGO_JOBS:-8}" --bin retina >&2
exec python3 tests/compat/compat.py "${args[@]}"
