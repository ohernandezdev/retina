/* Retina: frame-threaded VP8 decoding over libvpx's VP8 decoder. Part of Retina (MIT).
 *
 * libvpx threads a VP8 frame only across its token partitions; a stream with one partition
 * (the common case) decodes on one core. Here frames decode in parallel instead:
 *
 * - the front (the caller's thread) parses each frame in decoding order: its header and the
 *   modes and motion vectors of every macroblock (rt_vp8ft_parse, the first part of libvpx's
 *   vp8_decode_frame), into a mode array of the frame's own. It keeps the state that carries
 *   from frame to frame (entropy contexts, segmentation, loop-filter deltas, the segment
 *   map, the reference buffers), so that part runs exactly as in libvpx;
 * - a worker then decodes the frame's tokens, reconstructs, loop filters and extends the
 *   borders (rt_vp8ft_rows) on a decoder context of its own, holding a copy of the front's
 *   state for that frame. Before each macroblock row it waits until the reference frames
 *   have the rows its motion vectors reach; after each row it publishes the rows that are
 *   final. Frames therefore overlap like a wavefront, as in FFmpeg's frame threads;
 * - buffers come from a pool with reference counts (reference slots, frames reading them,
 *   the frame being decoded into one, a picture not yet delivered).
 *
 * Every frame is decoded by the same code on the same state as in libvpx, so the output is
 * the same bytes. */
#include <pthread.h>
#include <setjmp.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#include <time.h>

#include "vpx_config.h"
#include "vp8/common/alloccommon.h"
#include "vp8/common/loopfilter.h"
#include "vp8/common/onyxc_int.h"
#include "vp8/common/onyxd.h"
#include "vp8/decoder/onyxd_int.h"
#include "vp8_rtcd.h"
#include "vpx_dsp_rtcd.h"
#include "vpx_scale_rtcd.h"
#include "vpx_mem/vpx_mem.h"
#include "vpx_scale/yv12config.h"
#include "vp8ft_frame.h"
#include "rt_vp8ft.h"

#define MAX_THREADS 16
#define MAX_BUFS (MAX_THREADS * 2 + 8)

enum { J_FREE = 0, J_QUEUED, J_RUN, J_DONE };

typedef struct buf {
  YV12_BUFFER_CONFIG fb;
  int refs;     /* under mu */
  int progress; /* rows final; mb_rows + 1: complete. Atomic. */
  /* Threads waiting for this buffer's rows (under mu), woken by its own condition only. */
  int waiters;
  pthread_cond_t cv;
} buf;

/* A segment map (one id per macroblock): written by the frame that codes it, then shared by
 * the frames that inherit it. NULL stands for all zero. */
typedef struct segmap {
  uint8_t *ids;
  int refs;  /* under mu */
  int ready; /* atomic: the writer has read every id */
} segmap;

typedef struct job {
  VP8_COMMON pc; /* the front's state for this frame */
  MACROBLOCKD xd;
  vp8_reader mbc[MAX_PARTITIONS];
  uint8_t *data;
  size_t cap, len;
  uint64_t seq, tag;
  buf *dst, *ref[MAX_REF_FRAMES];
  segmap *map_in, *map_out; /* the map inherited, or the one this frame codes */
  vp8_prob prob_skip_false, prob_intra, prob_last, prob_gf;
  int mode_err;
  int state; /* under mu */
  int show;
  int corrupt;
  int delivered; /* under mu: the parallel sink had the picture */
  int dropped;   /* not shown after all (an error) */
  int no_sink;   /* delivered by the front only (its fate is decided after the rows) */
} job;

typedef struct worker {
  struct rt_vp8ft *d;
  VP8D_COMP *pbi;
  ENTROPY_CONTEXT_PLANES *above;
  int above_cols;
  /* The modes of the frame this worker decodes: one array per worker, so the 2.5 MB of a 4K
   * frame stay in its core's caches instead of moving between cores with the frame slots. */
  MODE_INFO *mip;
  int mi_rows, mi_cols;
  job *cur;
  int have[MAX_REF_FRAMES]; /* rows of each reference known final, for `cur` */
  pthread_t th;
} worker;

struct rt_vp8ft {
  int k;
  struct frame_buffers fbs;
  VP8D_COMP *front;
  int w, h, mb_rows, mb_cols;
  segmap *map; /* the segment map after the last frame (libvpx keeps it in its mode array) */
  buf *bufs[MAX_BUFS];
  int nbufs;
  buf *lst, *gld, *alt;
  /* Read in place of a reference slot no key frame has filled (damaged streams): zeroed. */
  buf *blank;
  /* The front's copy of the new frame's buffer description: the header code writes its
   * `corrupted` flag, which the frame's worker must not see change under it. */
  YV12_BUFFER_CONFIG front_fb;
  /* The mode array the front's header code points at (it only sets the first entry). */
  MODE_INFO *front_mip;
  job **jobs; /* ring of nj */
  int nj;
  uint64_t next;     /* seq of the next frame */
  uint64_t dispatch; /* next seq a worker takes */
  uint64_t out;      /* next seq to deliver (ordered output) or to retire */
  pthread_mutex_t mu;
  pthread_cond_t cv_work, cv_done, cv_prog;
  int prog_waiters;
  int stop;
  worker wk[MAX_THREADS];
  int nthreads;
  rt_vp8ft_cb sink;
  void *sink_ctx;
};

/* RETINA_VP8FT_STATS=1: where the time goes, on stderr at close (developer measurements). */
static int stats_on(void) {
  static int on = -1;
  if (on < 0) {
    const char *e = getenv("RETINA_VP8FT_STATS");
    on = e && *e && *e != '0';
  }
  return on;
}

static double now_s(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec * 1e-9;
}

static double st_parse, st_front_wait, st_rows, st_row_wait, st_deliver;
static long st_frames, st_waits;
/* Bitstream features seen (frames): segmentation on, segment map coded, several token
 * partitions, hidden, golden/altref copied, entropy not kept, bilinear (version > 0). */
static long st_seg, st_segmap, st_parts, st_hidden, st_copy, st_noentropy, st_bilin, st_key;

static void st_add(double *v, double x) {
  __atomic_fetch_add((long *)v, 0, __ATOMIC_RELAXED); /* keep the type punning visible */
  {
    double old, nw;
    long *p = (long *)v;
    long o = __atomic_load_n(p, __ATOMIC_RELAXED), n;
    do {
      memcpy(&old, &o, sizeof(old));
      nw = old + x;
      memcpy(&n, &nw, sizeof(n));
    } while (!__atomic_compare_exchange_n(p, &o, n, 0, __ATOMIC_RELAXED, __ATOMIC_RELAXED));
  }
}

/* ---- buffers ---- */

static void buf_ref(buf *b) {
  if (b) b->refs++;
}

static void buf_unref(rt_vp8ft *d, buf *b) {
  if (b && --b->refs == 0) pthread_cond_broadcast(&d->cv_done);
}

static void map_unref(segmap *m) {
  if (m && --m->refs == 0) {
    vpx_free(m->ids);
    vpx_free(m);
  }
}

/* The reference counting of libvpx's swap_frame_buffers, on pool buffers. */
static void slot_set(buf **slot, buf *b, rt_vp8ft *d) {
  buf *old = *slot;
  buf_ref(b);
  *slot = b;
  buf_unref(d, old);
}

static int progress_of(buf *b) {
  return __atomic_load_n(&b->progress, __ATOMIC_ACQUIRE);
}

static void wait_progress(rt_vp8ft *d, buf *b, int need) {
  double t0 = 0;
  if (progress_of(b) >= need) return;
  if (stats_on()) {
    t0 = now_s();
    __atomic_fetch_add(&st_waits, 1, __ATOMIC_RELAXED);
  }
  pthread_mutex_lock(&d->mu);
  __atomic_fetch_add(&b->waiters, 1, __ATOMIC_SEQ_CST);
  while (__atomic_load_n(&b->progress, __ATOMIC_SEQ_CST) < need) pthread_cond_wait(&b->cv, &d->mu);
  __atomic_fetch_sub(&b->waiters, 1, __ATOMIC_SEQ_CST);
  pthread_mutex_unlock(&d->mu);
  if (stats_on()) st_add(&st_row_wait, now_s() - t0);
}

/* Rows 0 .. n - 1 of `b` are final. The lock is taken only when someone waits on `b`: a
 * waiter registers under the lock before it checks the progress again, and the progress is
 * stored before `waiters` is read, so no wake-up is lost. */
static void publish(rt_vp8ft *d, buf *b, int n) {
  __atomic_store_n(&b->progress, n, __ATOMIC_SEQ_CST);
  if (__atomic_load_n(&b->waiters, __ATOMIC_SEQ_CST)) {
    pthread_mutex_lock(&d->mu);
    pthread_cond_broadcast(&b->cv);
    pthread_mutex_unlock(&d->mu);
  }
}

/* ---- worker hooks ---- */

/* How many rows of its reference frame inter macroblock `mi` (row `mb_row`) reads at most:
 * its 16 rows moved by the largest downward vector (1/8 pel; luma vectors are even), plus
 * the 3 rows the six-tap filter reads below, plus room for chroma (a chroma vector is half
 * the luma one, rounded away from zero, and its filter reads 3 chroma rows below). Clamping
 * only moves a vector back toward the frame, so the real reach is never larger. */
static int mb_need(const MODE_INFO *mi, int mb_row, int mb_rows) {
  int dy = 0, i, px, rows;
  if (mi->mbmi.mode == SPLITMV) {
    for (i = 0; i < 16; ++i) {
      if (mi->bmi[i].mv.as_mv.row > dy) dy = mi->bmi[i].mv.as_mv.row;
    }
  } else if (mi->mbmi.mv.as_mv.row > dy) {
    dy = mi->mbmi.mv.as_mv.row;
  }
  /* 16 rows + the vector + 3 filter rows + 8 more for chroma, in whole pixels. */
  px = mb_row * 16 + 16 + ((dy + 7) >> 3) + 3 + 8;
  rows = (px + 15) >> 4;
  return rows >= mb_rows ? mb_rows + 1 : rows; /* near the bottom: the border too */
}

static void hook_wait(void *ctx, const MODE_INFO *mi, int mb_row) {
  worker *w = (worker *)ctx;
  job *j = w->cur;
  const int ref = mi->mbmi.ref_frame;
  int rows;
  if (ref < LAST_FRAME || ref >= MAX_REF_FRAMES) return;
  rows = mb_need(mi, mb_row, w->d->mb_rows);
  /* What this frame already waited for. */
  if (rows <= w->have[ref]) return;
  wait_progress(w->d, j->ref[ref], rows);
  w->have[ref] = rows;
}

static void hook_done(void *ctx, int n) {
  worker *w = (worker *)ctx;
  publish(w->d, w->cur->dst, n);
}

static void deliver(rt_vp8ft *d, job *j, rt_vp8ft_cb cb, void *ctx) {
  rt_vp8ft_pic p;
  const YV12_BUFFER_CONFIG *fb = &j->dst->fb;
  p.y = fb->y_buffer;
  p.u = fb->u_buffer;
  p.v = fb->v_buffer;
  p.w = (unsigned)j->pc.Width;
  p.h = (unsigned)j->pc.Height;
  p.sy = (unsigned)fb->y_stride;
  p.suv = (unsigned)fb->uv_stride;
  p.tag = j->tag;
  (void)d;
  cb(ctx, &p);
}

static void decode_job(worker *w, job *j) {
  VP8D_COMP *pbi = w->pbi;
  VP8_COMMON *pc = &pbi->common;
  MACROBLOCKD *xd = &pbi->mb;
  rt_vp8ft_hooks hk;
  int i;
  /* The front's state for this frame, with this context's own pointers. */
  memcpy(pc, &j->pc, sizeof(*pc));
  memcpy(xd, &j->xd, sizeof(*xd));
  memcpy(pbi->mbc, j->mbc, sizeof(j->mbc));
  if (w->above_cols < pc->mb_cols) {
    vpx_free(w->above);
    w->above = vpx_calloc(sizeof(ENTROPY_CONTEXT_PLANES), pc->mb_cols);
    w->above_cols = w->above ? pc->mb_cols : 0;
  }
  pc->above_context = w->above;
  if (w->mi_rows != pc->mb_rows || w->mi_cols != pc->mb_cols) {
    /* Zeroed: the border column and row read as intra blocks, as in libvpx. */
    vpx_free(w->mip);
    w->mip = vpx_calloc((pc->mb_cols + 1) * (pc->mb_rows + 1), sizeof(MODE_INFO));
    w->mi_rows = w->mip ? pc->mb_rows : 0;
    w->mi_cols = w->mip ? pc->mb_cols : 0;
  }
  if (!w->mip || !w->above) {
    /* Out of memory: nothing decoded, but readers of this frame must not wait forever. */
    j->corrupt = 1;
    publish(w->d, j->dst, pc->mb_rows + 1);
    return;
  }
  pc->mip = w->mip;
  pc->mi = w->mip + pc->mode_info_stride + 1;
  /* Never longjmp from here into the front's stack. */
  pc->error.setjmp = 0;
  xd->error_info.setjmp = 0;
  pbi->dec_fb_ref[INTRA_FRAME] = &j->dst->fb;
  for (i = LAST_FRAME; i < MAX_REF_FRAMES; ++i) pbi->dec_fb_ref[i] = &j->ref[i]->fb;
  vp8_setup_block_dptrs(xd);
  xd->pre = j->dst->fb;
  xd->dst = j->dst->fb;
  vp8_build_block_doffsets(xd);
  xd->mode_info_context = pc->mi;
  xd->mode_info_stride = pc->mode_info_stride;
  xd->left_context = &pc->left_context;
  xd->current_bc = &pbi->mbc[0];
  pbi->ec_active = 0;
  pbi->prob_skip_false = j->prob_skip_false;
  pbi->prob_intra = j->prob_intra;
  pbi->prob_last = j->prob_last;
  pbi->prob_gf = j->prob_gf;
  /* The modes and motion vectors, with the segment ids the frame inherits. */
  if (j->map_in && !__atomic_load_n(&j->map_in->ready, __ATOMIC_ACQUIRE)) {
    rt_vp8ft *d = w->d;
    pthread_mutex_lock(&d->mu);
    d->prog_waiters++;
    while (!__atomic_load_n(&j->map_in->ready, __ATOMIC_ACQUIRE)) pthread_cond_wait(&d->cv_prog, &d->mu);
    d->prog_waiters--;
    pthread_mutex_unlock(&d->mu);
  }
  rt_vp8ft_modes(pbi, j->map_in ? j->map_in->ids : NULL, j->map_out ? j->map_out->ids : NULL);
  j->mode_err = vp8dx_bool_error(&pbi->mbc[8]);
  if (j->map_out) {
    rt_vp8ft *d = w->d;
    __atomic_store_n(&j->map_out->ready, 1, __ATOMIC_RELEASE);
    pthread_mutex_lock(&d->mu);
    if (d->prog_waiters) pthread_cond_broadcast(&d->cv_prog);
    pthread_mutex_unlock(&d->mu);
  }
  hk.wait = hook_wait;
  hk.done = hook_done;
  hk.ctx = w;
  j->corrupt = rt_vp8ft_rows(pbi, &hk);
}

static void *worker_main(void *arg) {
  worker *w = (worker *)arg;
  rt_vp8ft *d = w->d;
  pthread_mutex_lock(&d->mu);
  for (;;) {
    job *j;
    int i;
    while (!d->stop && d->dispatch == d->next) pthread_cond_wait(&d->cv_work, &d->mu);
    if (d->stop) break;
    j = d->jobs[d->dispatch % d->nj];
    d->dispatch++;
    j->state = J_RUN;
    pthread_mutex_unlock(&d->mu);
    w->cur = j;
    memset(w->have, 0, sizeof(w->have));
    {
      double t0 = stats_on() ? now_s() : 0;
      decode_job(w, j);
      if (stats_on()) st_add(&st_rows, now_s() - t0);
    }
    pthread_mutex_lock(&d->mu);
    /* The references are no longer read. */
    for (i = LAST_FRAME; i < MAX_REF_FRAMES; ++i) {
      buf_unref(d, j->ref[i]);
      j->ref[i] = NULL;
    }
    if (d->sink && j->show && !j->dropped && !j->no_sink) {
      rt_vp8ft_cb cb = d->sink;
      void *ctx = d->sink_ctx;
      pthread_mutex_unlock(&d->mu);
      deliver(d, j, cb, ctx);
      pthread_mutex_lock(&d->mu);
      j->delivered = 1;
    }
    /* Done only once the sink is through with the picture: retiring frees the buffer. */
    j->state = J_DONE;
    pthread_cond_broadcast(&d->cv_done);
  }
  pthread_mutex_unlock(&d->mu);
  return NULL;
}

/* ---- front ---- */

/* Retire finished frames in order: deliver them to `cb` (unless the sink had them) and free
 * their slots. `block`: wait until the frame `upto` (exclusive) is retired. Under mu. */
static void retire(rt_vp8ft *d, uint64_t upto, rt_vp8ft_cb cb, void *ctx) {
  while (d->out < upto) {
    job *j = d->jobs[d->out % d->nj];
    while (j->state != J_DONE) pthread_cond_wait(&d->cv_done, &d->mu);
    if (j->show && !j->dropped && !j->delivered && cb) {
      pthread_mutex_unlock(&d->mu);
      deliver(d, j, cb, ctx);
      pthread_mutex_lock(&d->mu);
    }
    if (j->show) buf_unref(d, j->dst); /* the output hold */
    buf_unref(d, j->dst);              /* the decode hold */
    j->dst = NULL;
    map_unref(j->map_in);
    map_unref(j->map_out);
    j->map_in = j->map_out = NULL;
    j->state = J_FREE;
    j->delivered = 0;
    d->out++;
  }
}

/* Retire what is already finished, without waiting. Under mu. */
static void retire_ready(rt_vp8ft *d, rt_vp8ft_cb cb, void *ctx) {
  while (d->out < d->next && d->jobs[d->out % d->nj]->state == J_DONE) retire(d, d->out + 1, cb, ctx);
}

static void free_frames(rt_vp8ft *d) {
  int i;
  for (i = 0; i < d->nbufs; ++i) {
    vp8_yv12_de_alloc_frame_buffer(&d->bufs[i]->fb);
    pthread_cond_destroy(&d->bufs[i]->cv);
    vpx_free(d->bufs[i]);
    d->bufs[i] = NULL;
  }
  d->nbufs = 0;
  d->lst = d->gld = d->alt = NULL;
  vpx_free(d->front_mip);
  d->front_mip = NULL;
  if (d->blank) {
    vp8_yv12_de_alloc_frame_buffer(&d->blank->fb);
    pthread_cond_destroy(&d->blank->cv);
    vpx_free(d->blank);
    d->blank = NULL;
  }
  map_unref(d->map);
  d->map = NULL;
  d->w = d->h = d->mb_rows = d->mb_cols = 0;
}

/* A new frame size (a key frame): every frame in flight has been retired. Under mu. */
static int resize(rt_vp8ft *d, int w, int h) {
  VP8_COMMON *pc = &d->front->common;
  int aw = (w + 15) & ~15, ah = (h + 15) & ~15, i;
  free_frames(d);
  d->mb_cols = aw >> 4;
  d->mb_rows = ah >> 4;
  d->front_mip = vpx_calloc((d->mb_cols + 1) * (d->mb_rows + 1), sizeof(MODE_INFO));
  if (!d->front_mip) return -1;
  d->blank = vpx_calloc(1, sizeof(buf));
  if (!d->blank) return -1;
  pthread_cond_init(&d->blank->cv, NULL);
  if (vp8_yv12_alloc_frame_buffer(&d->blank->fb, aw, ah, VP8BORDERINPIXELS) < 0) return -1;
  memset(d->blank->fb.buffer_alloc, 0, d->blank->fb.frame_size);
  d->blank->refs = 1;
  d->blank->progress = d->mb_rows + 1;
  /* What vp8_alloc_frame_buffers sets on the front's common state. */
  pc->Width = w;
  pc->Height = h;
  pc->mb_rows = d->mb_rows;
  pc->mb_cols = d->mb_cols;
  pc->MBs = d->mb_rows * d->mb_cols;
  pc->mode_info_stride = d->mb_cols + 1;
  d->w = w;
  d->h = h;
  return 0;
}

/* A buffer nothing holds, or a new one; waits for one when the pool is full. Under mu. */
static buf *get_buf(rt_vp8ft *d, rt_vp8ft_cb cb, void *ctx) {
  for (;;) {
    int i;
    for (i = 0; i < d->nbufs; ++i) {
      if (d->bufs[i]->refs == 0) return d->bufs[i];
    }
    if (d->nbufs < MAX_BUFS) {
      buf *b = vpx_calloc(1, sizeof(buf));
      if (!b) return NULL;
      if (vp8_yv12_alloc_frame_buffer(&b->fb, (d->w + 15) & ~15, (d->h + 15) & ~15, VP8BORDERINPIXELS) < 0) {
        vpx_free(b);
        return NULL;
      }
      pthread_cond_init(&b->cv, NULL);
      d->bufs[d->nbufs++] = b;
      return b;
    }
    if (d->out < d->next) {
      retire(d, d->out + 1, cb, ctx);
    } else {
      return NULL;
    }
  }
}

rt_vp8ft *rt_vp8ft_open(int threads) {
  rt_vp8ft *d;
  VP8D_CONFIG oxcf;
  int i;
  if (threads < 1) threads = 1;
  if (threads > MAX_THREADS) threads = MAX_THREADS;
  /* The function tables libvpx's codec interface sets up (each runs once). */
  vp8_rtcd();
  vpx_dsp_rtcd();
  vpx_scale_rtcd();
  d = calloc(1, sizeof(*d));
  if (!d) return NULL;
  memset(&oxcf, 0, sizeof(oxcf));
  oxcf.Version = 9;
  oxcf.max_threads = 1;
  if (vp8_create_decoder_instances(&d->fbs, &oxcf) != VPX_CODEC_OK) {
    free(d);
    return NULL;
  }
  d->front = d->fbs.pbi[0];
  d->k = threads;
  /* Frames in flight: one per worker, plus one the front parses ahead. */
  d->nj = threads + 1;
  d->jobs = calloc(d->nj, sizeof(job *));
  pthread_mutex_init(&d->mu, NULL);
  pthread_cond_init(&d->cv_work, NULL);
  pthread_cond_init(&d->cv_done, NULL);
  pthread_cond_init(&d->cv_prog, NULL);
  if (!d->jobs) goto fail;
  for (i = 0; i < d->nj; ++i) {
    d->jobs[i] = vpx_memalign(32, sizeof(job));
    if (!d->jobs[i]) goto fail;
    memset(d->jobs[i], 0, sizeof(job));
  }
  for (i = 0; i < threads; ++i) {
    worker *w = &d->wk[i];
    w->d = d;
    w->pbi = vpx_memalign(32, sizeof(VP8D_COMP));
    if (!w->pbi) goto fail;
    memset(w->pbi, 0, sizeof(VP8D_COMP));
    if (pthread_create(&w->th, NULL, worker_main, w) != 0) {
      vpx_free(w->pbi);
      w->pbi = NULL;
      goto fail;
    }
    d->nthreads++;
  }
  return d;
fail:
  rt_vp8ft_close(d);
  return NULL;
}

void rt_vp8ft_close(rt_vp8ft *d) {
  int i;
  if (!d) return;
  pthread_mutex_lock(&d->mu);
  /* Let the frames in flight finish (workers may wait on each other's rows). */
  if (d->jobs) retire(d, d->next, NULL, NULL);
  if (stats_on() && st_frames)
    fprintf(stderr, "vp8ft: %ld frames, %d threads: front parse %.3f s, front waits %.3f s; workers rows %.3f s (waiting on references %.3f s, %ld waits)\n",
            st_frames, d->k, st_parse, st_front_wait, st_rows, st_row_wait, st_waits);
  if (stats_on() && st_frames)
    fprintf(stderr, "vp8ft: features: key %ld, segmentation %ld (map coded %ld), partitions>1 %ld, hidden %ld, buffer copies %ld, entropy not kept %ld, bilinear %ld\n",
            st_key, st_seg, st_segmap, st_parts, st_hidden, st_copy, st_noentropy, st_bilin);
  d->stop = 1;
  pthread_cond_broadcast(&d->cv_work);
  pthread_mutex_unlock(&d->mu);
  for (i = 0; i < d->nthreads; ++i) pthread_join(d->wk[i].th, NULL);
  for (i = 0; i < MAX_THREADS; ++i) {
    vpx_free(d->wk[i].mip);
    vpx_free(d->wk[i].above);
    vpx_free(d->wk[i].pbi);
  }
  free_frames(d);
  if (d->jobs) {
    for (i = 0; i < d->nj; ++i) {
      if (d->jobs[i]) free(d->jobs[i]->data);
      vpx_free(d->jobs[i]);
    }
    free(d->jobs);
  }
  if (d->front) {
    /* The mode arrays were ours. */
    d->front->common.mip = NULL;
    d->front->common.mi = NULL;
    vp8_remove_decoder_instances(&d->fbs);
  }
  pthread_cond_destroy(&d->cv_work);
  pthread_cond_destroy(&d->cv_done);
  pthread_cond_destroy(&d->cv_prog);
  pthread_mutex_destroy(&d->mu);
  free(d);
}

void rt_vp8ft_restart(rt_vp8ft *d) {
  pthread_mutex_lock(&d->mu);
  retire(d, d->next, NULL, NULL);
  pthread_mutex_unlock(&d->mu);
  /* Everything else a new stream needs comes with its key frame (probabilities, segment
   * map and features, filter deltas, every reference buffer). */
  d->front->decoded_key_frame = 0;
}

void rt_vp8ft_set_sink(rt_vp8ft *d, rt_vp8ft_cb cb, void *ctx) {
  pthread_mutex_lock(&d->mu);
  /* Pictures already finished go to the caller's `out` at the next retire. */
  d->sink = cb;
  d->sink_ctx = ctx;
  pthread_mutex_unlock(&d->mu);
}

void rt_vp8ft_flush(rt_vp8ft *d, rt_vp8ft_cb cb, void *ctx) {
  pthread_mutex_lock(&d->mu);
  retire(d, d->next, cb, ctx);
  pthread_mutex_unlock(&d->mu);
}

int rt_vp8ft_decode(rt_vp8ft *d, const uint8_t *data, size_t len, uint64_t tag, rt_vp8ft_cb cb, void *ctx) {
  VP8D_COMP *pbi = d->front;
  VP8_COMMON *pc = &pbi->common;
  job *j;
  buf *dst;
  int key, r, i, prev_ip = 0, ret = 0;
  volatile int stage = 0;
  double t_parse = 0;

  pthread_mutex_lock(&d->mu);
  retire_ready(d, cb, ctx);
  /* An empty packet (a dropped frame) shows nothing, as in libvpx. */
  if (len == 0 || data == NULL) goto out;
  if (len > 0x7fffffff) {
    ret = -1;
    goto out;
  }
  /* What vp8_dx_iface does before decoding: a key frame carries the size; a new size
   * reallocates (after the frames in flight). */
  key = len >= 10 && !(data[0] & 1);
  if (key) {
    int w, h;
    if (data[3] != 0x9d || data[4] != 0x01 || data[5] != 0x2a) {
      ret = -1;
      goto out;
    }
    w = (data[6] | (data[7] << 8)) & 0x3fff;
    h = (data[8] | (data[9] << 8)) & 0x3fff;
    if (!w || !h) {
      ret = -1;
      goto out;
    }
    if (w != d->w || h != d->h) {
      retire(d, d->next, cb, ctx);
      if (resize(d, w, h)) {
        free_frames(d);
        ret = -1;
        goto out;
      }
    }
  } else if (!d->w) {
    ret = -1;
    goto out;
  }

  /* A free frame slot, and a buffer for the frame. */
  {
    double t0 = stats_on() ? now_s() : 0;
    if (d->next - d->out >= (uint64_t)d->nj) retire(d, d->next - d->nj + 1, cb, ctx);
    j = d->jobs[d->next % d->nj];
    dst = get_buf(d, cb, ctx);
    if (stats_on()) st_front_wait += now_s() - t0;
  }
  if (!dst) {
    ret = -1;
    goto out;
  }
  buf_ref(dst); /* the decode hold, until the frame is retired */
  pthread_mutex_unlock(&d->mu);

  if (j->cap < len) {
    uint8_t *nd = realloc(j->data, len);
    if (!nd) {
      pthread_mutex_lock(&d->mu);
      buf_unref(d, dst);
      ret = -1;
      goto out;
    }
    j->data = nd;
    j->cap = len;
  }
  memcpy(j->data, data, len);
  j->len = len;

  /* The front: header and modes, as vp8dx_receive_compressed_data and vp8_decode_frame. */
  pc->mip = d->front_mip;
  pc->mi = d->front_mip + d->mb_cols + 1 + 1;
  pbi->fragments.count = 1;
  pbi->fragments.ptrs[0] = j->data;
  pbi->fragments.sizes[0] = (unsigned int)len;
  pbi->common.error.error_code = VPX_CODEC_OK;
  d->front_fb = dst->fb;
  pbi->dec_fb_ref[INTRA_FRAME] = &d->front_fb;
  pbi->dec_fb_ref[LAST_FRAME] = &(d->lst ? d->lst : d->blank)->fb;
  pbi->dec_fb_ref[GOLDEN_FRAME] = &(d->gld ? d->gld : d->blank)->fb;
  pbi->dec_fb_ref[ALTREF_FRAME] = &(d->alt ? d->alt : d->blank)->fb;
  if (setjmp(pc->error.jmp)) {
    pc->error.setjmp = 0;
    pthread_mutex_lock(&d->mu);
    if (stage == 0) {
      buf_unref(d, dst);
    } else {
      /* An error after the rows (the first key frame was damaged): the frame is not shown
       * and changes no reference; it retires like the others. */
      j->dropped = 1;
    }
    ret = -1;
    goto out;
  }
  pc->error.setjmp = 1;
  if (stats_on()) {
    t_parse = now_s();
    st_frames++;
  }
  if (rt_vp8ft_parse(pbi, &prev_ip) < 0) {
    pc->error.setjmp = 0;
    pthread_mutex_lock(&d->mu);
    buf_unref(d, dst);
    ret = -1;
    goto out;
  }
  if (stats_on()) {
    st_parse += now_s() - t_parse;
    st_key += pc->frame_type == KEY_FRAME;
    st_seg += pbi->mb.segmentation_enabled != 0;
    st_segmap += pbi->mb.update_mb_segmentation_map != 0;
    st_parts += pc->multi_token_partition != ONE_PARTITION;
    st_hidden += !pc->show_frame;
    st_copy += pc->copy_buffer_to_gf || pc->copy_buffer_to_arf;
    st_noentropy += !pc->refresh_entropy_probs;
    st_bilin += pc->version != 0;
  }
  /* The segment map: coded by this frame, reset by a key frame, or inherited. */
  j->map_in = j->map_out = NULL;
  if (pbi->mb.update_mb_segmentation_map) {
    segmap *m = vpx_calloc(1, sizeof(segmap));
    uint8_t *ids = m ? vpx_malloc((size_t)d->mb_rows * d->mb_cols) : NULL;
    if (!ids) {
      vpx_free(m);
      pc->error.setjmp = 0;
      pthread_mutex_lock(&d->mu);
      buf_unref(d, dst);
      ret = -1;
      goto out;
    }
    m->ids = ids;
    m->refs = 2; /* this frame, and the front's current map */
    j->map_out = m;
  } else if (pc->frame_type != KEY_FRAME && d->map) {
    j->map_in = d->map;
  }
  j->prob_skip_false = pbi->prob_skip_false;
  j->prob_intra = pbi->prob_intra;
  j->prob_last = pbi->prob_last;
  j->prob_gf = pbi->prob_gf;
  j->mode_err = 0;
  /* The worker's copy of the state for this frame. */
  memcpy(&j->pc, pc, sizeof(*pc));
  memcpy(&j->xd, &pbi->mb, sizeof(pbi->mb));
  memcpy(j->mbc, pbi->mbc, sizeof(j->mbc));
  j->seq = d->next;
  j->tag = tag;
  j->show = pc->show_frame;
  j->dst = dst;
  j->corrupt = 0;
  /* An invalid buffer copy (a damaged header): libvpx decodes the frame but reports an
   * error and shows nothing; the copy is ignored here. */
  j->dropped = pc->copy_buffer_to_arf > 2 || pc->copy_buffer_to_gf > 2;
  if (j->dropped) ret = -1;
  j->delivered = 0;
  j->no_sink = !pbi->decoded_key_frame;
  __atomic_store_n(&dst->progress, 0, __ATOMIC_RELEASE);

  pthread_mutex_lock(&d->mu);
  /* The frame reads the references as they are before it updates them. */
  j->ref[INTRA_FRAME] = NULL;
  j->ref[LAST_FRAME] = d->lst ? d->lst : d->blank;
  j->ref[GOLDEN_FRAME] = d->gld ? d->gld : d->blank;
  j->ref[ALTREF_FRAME] = d->alt ? d->alt : d->blank;
  for (i = LAST_FRAME; i < MAX_REF_FRAMES; ++i) buf_ref(j->ref[i]);
  if (j->show) buf_ref(dst); /* the output hold */
  if (j->map_out) {
    map_unref(d->map);
    d->map = j->map_out;
  } else if (pc->frame_type == KEY_FRAME) {
    map_unref(d->map);
    d->map = NULL;
  } else if (j->map_in) {
    j->map_in->refs++;
  }
  j->state = J_QUEUED;
  d->next++;
  pthread_cond_signal(&d->cv_work);

  if (j->no_sink) {
    /* Whether the stream's first key frame counts depends on its token partitions: wait
     * for the frame (only until a key frame decodes cleanly). */
    while (j->state != J_DONE) pthread_cond_wait(&d->cv_done, &d->mu);
    stage = 1;
    pthread_mutex_unlock(&d->mu);
    rt_vp8ft_parse_end(pbi, j->corrupt | j->mode_err, prev_ip);
    pthread_mutex_lock(&d->mu);
  } else {
    pthread_mutex_unlock(&d->mu);
    rt_vp8ft_parse_end(pbi, 0, prev_ip);
    pthread_mutex_lock(&d->mu);
  }
  pc->error.setjmp = 0;

  /* swap_frame_buffers. */
  if (pc->copy_buffer_to_arf == 1) {
    slot_set(&d->alt, d->lst, d);
  } else if (pc->copy_buffer_to_arf == 2) {
    slot_set(&d->alt, d->gld, d);
  }
  if (pc->copy_buffer_to_gf == 1) {
    slot_set(&d->gld, d->lst, d);
  } else if (pc->copy_buffer_to_gf == 2) {
    slot_set(&d->gld, d->alt, d);
  }
  if (pc->refresh_golden_frame) slot_set(&d->gld, dst, d);
  if (pc->refresh_alt_ref_frame) slot_set(&d->alt, dst, d);
  if (pc->refresh_last_frame) slot_set(&d->lst, dst, d);
  if (pc->show_frame) pc->current_video_frame++;

out:
  if (d->jobs && d->w) retire_ready(d, cb, ctx);
  pthread_mutex_unlock(&d->mu);
  return ret;
}
