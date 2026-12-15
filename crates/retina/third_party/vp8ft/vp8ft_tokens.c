/*
 *  Copyright (c) 2010 The WebM project authors. All Rights Reserved.
 *
 *  Use of this source code is governed by a BSD-style license
 *  that can be found in the LICENSE file in the root of the source
 *  tree. An additional intellectual property rights grant can be found
 *  in the file PATENTS.  All contributing project authors may
 *  be found in the AUTHORS file in the root of the source tree.
 */

/* Retina: a modified copy of libvpx 1.15.2's vp8/decoder/detokenize.c (BSD-3-Clause, see
 * LICENSE.libvpx and PATENTS.libvpx) for the frame-threaded decoder. Changes:
 * - the boolean decoder's state (value, count, range) lives in locals for a whole
 *   macroblock instead of being loaded from and stored to the BOOL_DECODER on every bit;
 *   it goes back to the struct only around a refill (vp8dx_bool_decoder_fill, unchanged)
 *   and at the end, so the bits read and the coefficients are exactly upstream's;
 * - the normalisation shift is computed with a count-leading-zeros instead of vp8_norm[]
 *   (equal for every range 1..255, the only values it sees);
 * - renamed rt_vp8ft_decode_mb_tokens.
 */

#include "vp8/common/blockd.h"
#include "onyxd_int.h"
#include "vpx_ports/mem.h"
#include "detokenize.h"
#include "vp8ft_frame.h"

static const uint8_t kBands[16 + 1] = { 0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0 };
static const uint8_t kCat3[] = { 173, 148, 140, 0 };
static const uint8_t kCat4[] = { 176, 155, 140, 135, 0 };
static const uint8_t kCat5[] = { 180, 157, 141, 134, 130, 0 };
static const uint8_t kCat6[] = { 254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129, 0 };
static const uint8_t *const kCat3456[] = { kCat3, kCat4, kCat5, kCat6 };
static const uint8_t kZigzag[16] = { 0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15 };

#define NUM_PROBAS 11
#define NUM_CTX 3
typedef const uint8_t (*ProbaArray)[NUM_CTX][NUM_PROBAS];

/* The decoder state carried in registers. */
typedef struct {
  VP8_BD_VALUE value;
  int count;
  unsigned int range;
} Bits;

static INLINE void refill(BOOL_DECODER *br, Bits *b) {
  br->value = b->value;
  br->count = b->count;
  vp8dx_bool_decoder_fill(br);
  b->value = br->value;
  b->count = br->count;
}

/* vp8dx_decode_bool with the state in *b. */
static INLINE VPX_NO_UNSIGNED_SHIFT_CHECK int get_bit(BOOL_DECODER *br, Bits *b, int probability) {
  const unsigned int split = 1 + (((b->range - 1) * (unsigned int)probability) >> 8);
  VP8_BD_VALUE bigsplit;
  unsigned int range = split;
  int bit = 0, shift;
  if (b->count < 0) refill(br, b);
  bigsplit = (VP8_BD_VALUE)split << (VP8_BD_VALUE_SIZE - 8);
  if (b->value >= bigsplit) {
    range = b->range - split;
    b->value -= bigsplit;
    bit = 1;
  }
  /* vp8_norm[r] for r in 1..255 is the number of leading zeros of r as a byte. */
  shift = __builtin_clz(range) - 24;
  b->range = range << shift;
  b->value <<= shift;
  b->count -= shift;
  return bit;
}

/* GetSigned with the state in *b (a split of one half: the shift is always 1). */
static INLINE VPX_NO_UNSIGNED_OVERFLOW_CHECK int get_signed(BOOL_DECODER *br, Bits *b, int v) {
  const unsigned int split = (b->range + 1) >> 1;
  VP8_BD_VALUE bigsplit = (VP8_BD_VALUE)split << (VP8_BD_VALUE_SIZE - 8);
  if (b->count < 0) refill(br, b);
  if (b->value < bigsplit) {
    b->range = split;
  } else {
    b->range = b->range - split;
    b->value = b->value - bigsplit;
    v = -v;
  }
  b->range += b->range;
  b->value += b->value;
  b->count--;
  return v;
}

/* The position of the last non-zero coefficient plus one (0 if there is none). */
static INLINE int get_coeffs(BOOL_DECODER *br, Bits *b, ProbaArray prob, int ctx, int n, int16_t *out) {
  const uint8_t *p = prob[n][ctx];
  if (!get_bit(br, b, p[0])) return 0; /* the first EOB is more a 'CBP' bit */
  while (1) {
    ++n;
    if (!get_bit(br, b, p[1])) {
      p = prob[kBands[n]][0];
    } else { /* a non-zero coefficient */
      int v;
      if (!get_bit(br, b, p[2])) {
        p = prob[kBands[n]][1];
        v = 1;
      } else {
        if (!get_bit(br, b, p[3])) {
          if (!get_bit(br, b, p[4])) {
            v = 2;
          } else {
            v = 3 + get_bit(br, b, p[5]);
          }
        } else {
          if (!get_bit(br, b, p[6])) {
            if (!get_bit(br, b, p[7])) {
              v = 5 + get_bit(br, b, 159);
            } else {
              v = 7 + 2 * get_bit(br, b, 165);
              v += get_bit(br, b, 145);
            }
          } else {
            const uint8_t *tab;
            const int bit1 = get_bit(br, b, p[8]);
            const int bit0 = get_bit(br, b, p[9 + bit1]);
            const int cat = 2 * bit1 + bit0;
            v = 0;
            for (tab = kCat3456[cat]; *tab; ++tab) v += v + get_bit(br, b, *tab);
            v += 3 + (8 << cat);
          }
        }
        p = prob[kBands[n]][2];
      }
      out[kZigzag[n - 1]] = (int16_t)get_signed(br, b, v);
      if (n == 16 || !get_bit(br, b, p[0])) return n; /* EOB */
    }
    if (n == 16) return 16;
  }
}

int rt_vp8ft_decode_mb_tokens(VP8D_COMP *dx, MACROBLOCKD *x) {
  BOOL_DECODER *bc = x->current_bc;
  const FRAME_CONTEXT *const fc = &dx->common.fc;
  char *eobs = x->eobs;
  int i, nonzeros, eobtotal = 0, skip_dc;
  short *qcoeff_ptr = &x->qcoeff[0];
  ProbaArray coef_probs;
  ENTROPY_CONTEXT *a_ctx = ((ENTROPY_CONTEXT *)x->above_context);
  ENTROPY_CONTEXT *l_ctx = ((ENTROPY_CONTEXT *)x->left_context);
  ENTROPY_CONTEXT *a, *l;
  Bits b;
  b.value = bc->value;
  b.count = bc->count;
  b.range = bc->range;

  if (!x->mode_info_context->mbmi.is_4x4) {
    a = a_ctx + 8;
    l = l_ctx + 8;
    coef_probs = fc->coef_probs[1];
    nonzeros = get_coeffs(bc, &b, coef_probs, (*a + *l), 0, qcoeff_ptr + 24 * 16);
    *a = *l = (nonzeros > 0);
    eobs[24] = nonzeros;
    eobtotal += nonzeros - 16;
    coef_probs = fc->coef_probs[0];
    skip_dc = 1;
  } else {
    coef_probs = fc->coef_probs[3];
    skip_dc = 0;
  }

  for (i = 0; i < 16; ++i) {
    a = a_ctx + (i & 3);
    l = l_ctx + ((i & 0xc) >> 2);
    nonzeros = get_coeffs(bc, &b, coef_probs, (*a + *l), skip_dc, qcoeff_ptr);
    *a = *l = (nonzeros > 0);
    nonzeros += skip_dc;
    eobs[i] = nonzeros;
    eobtotal += nonzeros;
    qcoeff_ptr += 16;
  }

  coef_probs = fc->coef_probs[2];
  a_ctx += 4;
  l_ctx += 4;
  for (i = 16; i < 24; ++i) {
    a = a_ctx + ((i > 19) << 1) + (i & 1);
    l = l_ctx + ((i > 19) << 1) + ((i & 3) > 1);
    nonzeros = get_coeffs(bc, &b, coef_probs, (*a + *l), 0, qcoeff_ptr);
    *a = *l = (nonzeros > 0);
    eobs[i] = nonzeros;
    eobtotal += nonzeros;
    qcoeff_ptr += 16;
  }

  bc->value = b.value;
  bc->count = b.count;
  bc->range = b.range;
  return eobtotal;
}
