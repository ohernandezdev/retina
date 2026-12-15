/* Retina: a small C interface to dav1d (built and renamed by build.rs), so that the Rust side
 * never depends on dav1d's structure layouts. Part of Retina (MIT). */
#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "dav1d/dav1d.h"

typedef struct rtd_pic {
  const uint8_t *data[3];
  ptrdiff_t stride[2];
  int w, h, bpc, layout;
  int64_t tag;
  void *alloc_priv; /* what the allocator callback returned for this picture */
  void *handle;     /* for rtd_unref */
} rtd_pic;

/* Fill `data` and `stride` for a w x h picture (bpc bits, layout 0 = 4:0:0 .. 3 = 4:4:4) and
 * set `priv`; 0, or a negative errno. */
typedef int (*rtd_alloc_cb)(void *cookie, int w, int h, int bpc, int layout, uint8_t *data[3], ptrdiff_t stride[2], void **priv);
typedef void (*rtd_release_cb)(void *cookie, void *priv);

typedef struct rtd {
  Dav1dContext *c;
  Dav1dData pending;
  void *cookie;
  rtd_alloc_cb alloc;
  rtd_release_cb release;
} rtd;

static int pic_alloc(Dav1dPicture *p, void *cookie) {
  rtd *d = cookie;
  uint8_t *data[3] = { 0 };
  ptrdiff_t stride[2] = { 0 };
  void *priv = NULL;
  int r = d->alloc(d->cookie, p->p.w, p->p.h, p->p.bpc, (int)p->p.layout, data, stride, &priv);
  if (r < 0) return r;
  p->data[0] = data[0];
  p->data[1] = data[1];
  p->data[2] = data[2];
  p->stride[0] = stride[0];
  p->stride[1] = stride[1];
  p->allocator_data = priv;
  return 0;
}

static void pic_release(Dav1dPicture *p, void *cookie) {
  rtd *d = cookie;
  d->release(d->cookie, p->allocator_data);
}

int rtd_eagain(void) {
  return DAV1D_ERR(EAGAIN);
}

/* A decoder: `threads` (dav1d's n_threads), `max_frame_delay` (0: dav1d's choice), the largest
 * frame in pixels, and an optional picture allocator. NULL on failure. */
rtd *rtd_open(int threads, int max_frame_delay, unsigned frame_size_limit, void *cookie, rtd_alloc_cb alloc, rtd_release_cb release) {
  Dav1dSettings s;
  rtd *d = calloc(1, sizeof(*d));
  if (!d) return NULL;
  dav1d_default_settings(&s);
  s.n_threads = threads;
  s.max_frame_delay = max_frame_delay;
  s.frame_size_limit = frame_size_limit;
  if (alloc && release) {
    d->cookie = cookie;
    d->alloc = alloc;
    d->release = release;
    s.allocator.cookie = d;
    s.allocator.alloc_picture_callback = pic_alloc;
    s.allocator.release_picture_callback = pic_release;
  }
  if (dav1d_open(&d->c, &s) < 0) {
    free(d);
    return NULL;
  }
  return d;
}

/* A temporal unit to decode next (copied); replaces anything still pending. */
int rtd_data(rtd *d, const uint8_t *buf, size_t len, int64_t tag) {
  uint8_t *p;
  if (d->pending.sz) dav1d_data_unref(&d->pending);
  p = dav1d_data_create(&d->pending, len);
  if (!p) return DAV1D_ERR(ENOMEM);
  memcpy(p, buf, len);
  d->pending.m.timestamp = tag;
  return 0;
}

/* Hand the pending data to dav1d: 0, DAV1D_ERR(EAGAIN) (output first), or another error. */
int rtd_send(rtd *d) {
  return dav1d_send_data(d->c, &d->pending);
}

size_t rtd_pending(const rtd *d) {
  return d->pending.sz;
}

void rtd_drop_pending(rtd *d) {
  if (d->pending.sz) dav1d_data_unref(&d->pending);
}

/* The next picture: 0 and `out` filled, or a negative value (DAV1D_ERR(EAGAIN): none ready). */
int rtd_get(rtd *d, rtd_pic *out) {
  Dav1dPicture *p = calloc(1, sizeof(*p));
  int r;
  if (!p) return DAV1D_ERR(ENOMEM);
  r = dav1d_get_picture(d->c, p);
  if (r < 0) {
    free(p);
    return r;
  }
  out->data[0] = p->data[0];
  out->data[1] = p->data[1];
  out->data[2] = p->data[2];
  out->stride[0] = p->stride[0];
  out->stride[1] = p->stride[1];
  out->w = p->p.w;
  out->h = p->p.h;
  out->bpc = p->p.bpc;
  out->layout = (int)p->p.layout;
  out->tag = p->m.timestamp;
  out->alloc_priv = p->allocator_data;
  out->handle = p;
  return 0;
}

void rtd_unref(void *handle) {
  Dav1dPicture *p = handle;
  if (!p) return;
  dav1d_picture_unref(p);
  free(p);
}

void rtd_close(rtd *d) {
  if (!d) return;
  rtd_drop_pending(d);
  dav1d_close(&d->c);
  free(d);
}
