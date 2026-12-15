/* Retina: frame-threaded VP8 decoder (rt_vp8ft.c). Part of Retina (MIT). */
#ifndef RT_VP8FT_H
#define RT_VP8FT_H

#include <stddef.h>
#include <stdint.h>

typedef struct rt_vp8ft rt_vp8ft;

typedef struct rt_vp8ft_pic {
  const uint8_t *y, *u, *v;
  unsigned w, h, sy, suv;
  uint64_t tag;
} rt_vp8ft_pic;

/* A decoded picture, valid during the call. */
typedef void (*rt_vp8ft_cb)(void *ctx, const rt_vp8ft_pic *p);

/* `threads` worker threads (1-16). NULL on failure. */
rt_vp8ft *rt_vp8ft_open(int threads);
/* Decode one packet; finished pictures go to `cb` in decoding order (shown frames only),
 * unless a sink is set. 0, or -1 when the packet could not be decoded. */
int rt_vp8ft_decode(rt_vp8ft *d, const uint8_t *data, size_t len, uint64_t tag, rt_vp8ft_cb cb, void *ctx);
/* Every frame in flight to `cb` (or the sink). */
void rt_vp8ft_flush(rt_vp8ft *d, rt_vp8ft_cb cb, void *ctx);
/* Hand pictures to `cb` from the worker threads as they finish (any order), or NULL to go
 * back to the caller's callback. Change it only with no frame in flight. */
void rt_vp8ft_set_sink(rt_vp8ft *d, rt_vp8ft_cb cb, void *ctx);
/* After a flush: decode the next packets (from a key frame) exactly as a new decoder. */
void rt_vp8ft_restart(rt_vp8ft *d);
void rt_vp8ft_close(rt_vp8ft *d);

#endif
