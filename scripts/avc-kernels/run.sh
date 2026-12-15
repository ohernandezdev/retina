#!/bin/bash
# Build Retina's libavc kernels with libavc's C references and compare them. Usage: run.sh [cases]
set -e
H=$(cd "$(dirname "$0")" && pwd)
T=$H/../../crates/retina/third_party
L=$T/libavc/common
O=${TMPDIR:-/tmp}/rt-avc-kernels
mkdir -p "$O"
cc -O2 -march=x86-64-v3 -I"$L" -I"$L/x86" -I"$T" -o "$O/test" "$H/test.c" "$T/retina_avc_simd.c" \
  "$L/ih264_deblk_edge_filters.c" "$L/x86/ih264_deblk_luma_ssse3.c" "$L/x86/ih264_deblk_chroma_ssse3.c" \
  "$L/ih264_inter_pred_filters.c" "$L/x86/ih264_inter_pred_filters_ssse3.c" "$L/x86/ih264_inter_pred_filters_avx2.c"
"$O/test" "$@"
