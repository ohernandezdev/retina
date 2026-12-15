/* Retina: the two halves of libvpx's vp8_decode_frame (vp8ft_frame.c), for frame threads
 * (rt_vp8ft.c). Part of Retina (MIT). */
#ifndef RT_VP8FT_FRAME_H
#define RT_VP8FT_FRAME_H

#include "vp8/decoder/onyxd_int.h"

typedef struct rt_vp8ft_hooks {
  /* Before inter macroblock `mi` of row `mb_row`: wait until its reference frame holds every
   * row its motion vectors reach. */
  void (*wait)(void *ctx, const MODE_INFO *mi, int mb_row);
  /* Rows 0 .. n - 1 of the frame are final (filtered, border extended); n = mb_rows + 1:
   * the whole frame with its top and bottom borders. */
  void (*done)(void *ctx, int n);
  void *ctx;
} rt_vp8ft_hooks;

void rt_vp8ft_init_de_quantizer(VP8D_COMP *pbi);
void rt_vp8ft_mb_init_dequantizer(VP8D_COMP *pbi, MACROBLOCKD *xd);
/* The frame header (up to the macroblock modes). 0, or -1 for an inter frame before any key
 * frame; errors longjmp (pbi->common.error). */
int rt_vp8ft_parse(VP8D_COMP *pbi, int *prev_ip);
/* Tokens, reconstruction, loop filter and borders of the parsed frame (a worker context).
 * Returns the corruption flag of the token partitions. */
int rt_vp8ft_rows(VP8D_COMP *pbi, const rt_vp8ft_hooks *hk);
/* vp8ft_modes.c: the frame-level part of the modes (with the header), then every
 * macroblock's modes and motion vectors into pbi->common.mi; segment ids not coded come
 * from `prev` (NULL: zero), and the frame's go to `out` when given. */
void rt_vp8ft_modes_init(VP8D_COMP *pbi);
void rt_vp8ft_modes(VP8D_COMP *pbi, const uint8_t *prev, uint8_t *out);
/* After the rows: key-frame bookkeeping (may longjmp) and the entropy restore. */
void rt_vp8ft_parse_end(VP8D_COMP *pbi, int corrupt_tokens, int prev_ip);
/* Tokens of one macroblock (vp8ft_tokens.c, a faster copy of vp8_decode_mb_tokens). */
int rt_vp8ft_decode_mb_tokens(VP8D_COMP *dx, MACROBLOCKD *x);

#endif
