/* Retina's frame-threaded H.264 decoding over libavc (Apache-2.0, ./libavc): K libavc
 * contexts in lockstep. Every context reads every access unit (AU); AU number s is decoded by
 * context s % K (its owner) and only accounted for by the others (phantoms). The contexts
 * share one picture pool and one motion-vector pool; the owner of a picture publishes how many
 * macroblock rows of it are final, and motion compensation waits for the rows it reads.
 * Part of Retina (MIT). */
#include <pthread.h>
#include <stdio.h>
#include <time.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <limits.h>
#include <sys/mman.h>
#if defined(__SSE2__) || defined(_M_X64)
#include <emmintrin.h>
#elif defined(__ARM_NEON)
#include <arm_neon.h>
#endif

#include "ih264_typedefs.h"
#include "iv.h"
#include "ivd.h"
#include "ih264d.h"
#include "ih264_defs.h"
#include "ih264_macros.h"
#include "ih264_size_defs.h"
#include "ih264_error.h"
#include "ih264_buf_mgr.h"
#include "ih264_trans_quant_itrans_iquant.h"
#include "ih264_inter_pred_filters.h"
#include "ih264_weighted_pred.h"
#include "ih264d_defs.h"
#include "ih264d_structs.h"
#include "ih264_deblk_edge_filters.h"

#include "retina_ittiam.h"
#include "retina_avc_mt.h"


#define RT_RING 256
#define RT_MAXOUT 40
#define RT_SLOTS 64

typedef struct rt_obuf {
    struct rt_obuf *next;
    UWORD8 *p[3];
    uint32_t size[3];
} rt_obuf;

typedef struct {
    rt_obuf *b;
    uint32_t w, h, sy, suv, ts;
} rt_out;

typedef struct {
    UWORD8 *data;
    size_t len;
    uint32_t ts;
    int64_t serial;
    int owner;
    int flush;
    int nslices;
    UWORD16 *first_mb;
    int done;
    atomic_int pending;
    int nout;
    rt_out out[RT_MAXOUT];
} rt_au;

struct rt_mt_s;

typedef struct {
    struct rt_mt_s *g;
    int idx;
    iv_obj_t *codec;
    dec_struct_t *dec;
    pthread_t th;
    int started;
    int header_done;
    uint32_t w, h;
    /* Output buffers of phantom calls: libavc wants them, nothing is written to them. */
    UWORD8 *dummy_out[3];
    uint32_t dummy_size[3];
    int64_t next;
    /* The decoder's chroma kernels while empty ones stand in for them (chroma_fns). */
    struct {
        ih264_default_weighted_pred_ft *dwp;
        ih264_weighted_pred_ft *wp;
        ih264_weighted_bi_pred_ft *wbp;
        ih264_pad *pad_l, *pad_r;
        ih264_inter_pred_chroma_ft *mc;
        ih264_intra_pred_chroma_ft *intra[4];
        ih264_iquant_itrans_recon_chroma_ft *recon, *recon_dc;
        ih264_deblk_chroma_edge_bs4_ft *v4, *v4m, *h4;
        ih264_deblk_chroma_edge_bslt4_ft *vlt, *vltm, *hlt;
    } chroma;
    int chroma_off;
} rt_inst;

typedef struct rt_mt_s {
    int k;
    int arch;
    rt_inst *inst;
    pthread_mutex_t mu;
    pthread_cond_t cv;      /* progress, completion, window */
    pthread_cond_t cv_work; /* new AUs for the contexts */
    int stop;
    rt_au ring[RT_RING];
    int64_t submitted;      /* serials < submitted are queued */
    _Atomic int64_t completed; /* every serial < completed is decoded (by its owner) */
    int64_t emitted;        /* serials < emitted have been handed out */
    int window;
    atomic_int waiters;
    struct {
        _Atomic int32_t serial;
        _Atomic int32_t rows;
        /* Threads waiting on this picture's rows, and the fewest rows any of them needs: a
         * row publish wakes them only once that many are done (no wake-up per row). */
        atomic_int waiters;
        _Atomic int32_t want;
        pthread_cond_t cv;
    } slot[RT_SLOTS];
    void *shared[2];
    size_t shared_size[2];
    /* RETINA_MT_STATS: nanoseconds spent waiting, by reason (rows for MC or co-located data,
     * a picture to display, buffer reuse, a clear, the caller on a full window), and decoding. */
    int stats;
    _Atomic int64_t ns[7];
    rt_obuf *free_bufs;
    uint32_t buf_size[3];
    /* Pictures go to this callback from the contexts' threads, out of order, instead of
     * being handed out in order by the caller's decode/flush calls. */
    rt_cb sink;
    void *sink_ctx;
    /* What the sink reads (bit 0 luma, bit 1 chroma): without chroma, chroma is neither
     * reconstructed nor split. */
    int reads;
    int force_no_chroma;
    /* SPS bytes by id, to notice a changed sequence */
    UWORD8 *sps[32];
    size_t sps_len[32];
} rt_mt;

/* The consumer reads luma and no chroma (scdet, blackdetect): chroma is not reconstructed
 * (chroma_fns) nor padded. A consumer that reads no pixels at all (a full-decode run to a
 * null output) still gets every plane reconstructed: that run measures the whole decoder. */
static inline int no_chroma(const rt_mt *g) { return g->reads == 1 || g->force_no_chroma; }

/* What the caller holds: the group, or (interlaced streams) a plain libavc decoder. */
typedef struct {
    rt_mt *g;
    void *plain;
    int k, arch;
} rt_avc_mt;

void *rt_avc_open(int cores, int arch);
int rt_avc_decode(void *h, const uint8_t *data, size_t len, uint32_t ts, rt_cb cb, void *ctx);
void rt_avc_flush(void *h, rt_cb cb, void *ctx);
void rt_avc_close(void *h);

/* Large blocks come from mmap (zero pages, resident only once written); a 128-byte header
 * before the block records how it was obtained. */
#define RT_ZHDR 128
void *rt_zalloc(void *ctxt, int alignment, int size) {
    (void)ctxt;
    (void)alignment; /* at most 128 in libavc */
    if (size <= 0) return NULL;
    size_t total = (size_t)size + RT_ZHDR;
    UWORD8 *p;
    if (total >= (256u << 10)) {
        void *m = mmap(NULL, total, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (m == MAP_FAILED) return NULL;
        p = m;
        ((size_t *)p)[0] = total;
        ((size_t *)p)[1] = 1;
    } else {
        void *m = NULL;
        if (posix_memalign(&m, RT_ZHDR, total) != 0) return NULL;
        memset(m, 0, total);
        p = m;
        ((size_t *)p)[0] = total;
        ((size_t *)p)[1] = 0;
    }
    return p + RT_ZHDR;
}

void rt_zfree(void *ctxt, void *buf) {
    (void)ctxt;
    if (!buf) return;
    UWORD8 *p = (UWORD8 *)buf - RT_ZHDR;
    if (((size_t *)p)[1] == 1)
        munmap(p, ((size_t *)p)[0]);
    else
        free(p);
}

static void *rt_alloc(void *ctxt, WORD32 alignment, WORD32 size) {
    void *p = NULL;
    (void)ctxt;
    if (size <= 0 || posix_memalign(&p, alignment < 16 ? 16 : alignment, (size_t)size) != 0) return NULL;
    return p;
}

/* ------------------------------------------------------------------------------------------ */
/* Hooks called by libavc                                                                      */
/* ------------------------------------------------------------------------------------------ */

int rt_mt_extra_bufs(struct _DecStruct *d) {
    return d->ps_rt_mt ? ((rt_mt *)d->ps_rt_mt)->k + 1 : 0;
}

void *rt_mt_shared(struct _DecStruct *d, int tag, unsigned long size) {
    rt_mt *g = (rt_mt *)d->ps_rt_mt;
    void *p = NULL;
    if (tag < 0 || tag > 1 || size == 0) return NULL;
    pthread_mutex_lock(&g->mu);
    if (!g->shared[tag]) {
        if (size < INT_MAX - 256 && (p = rt_zalloc(NULL, 128, (int)size)) != NULL) {
            g->shared[tag] = p;
            g->shared_size[tag] = size;
        }
    } else if (g->shared_size[tag] == size) {
        p = g->shared[tag];
    }
    pthread_mutex_unlock(&g->mu);
    return p;
}

enum { RT_W_ROWS, RT_W_DISP, RT_W_REUSE, RT_W_CLEAR, RT_W_WINDOW, RT_W_DECODE, RT_W_AUS };
static __thread int rt_reason;
static const char *const rt_reason_name[7] = {"rows", "display", "reuse", "clear", "window", "decode", "aus"};

static int64_t rt_now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

static int slot_ready(rt_mt *g, int id, int32_t s, int32_t need) {
    if (atomic_load(&g->completed) > s) return 1;
    int32_t ss = atomic_load(&g->slot[id].serial);
    if (ss > s) return 1; /* reused: cannot happen while a reader waits; never hang on it */
    return ss == s && atomic_load(&g->slot[id].rows) >= need;
}

static void wait_slot(rt_mt *g, int id, int32_t s, int32_t need) {
    if (slot_ready(g, id, s, need)) return;
    int64_t t0 = g->stats ? rt_now() : 0;
    pthread_mutex_lock(&g->mu);
    atomic_fetch_add(&g->slot[id].waiters, 1);
    while (!g->stop) {
        /* Registered before the check (all seq_cst): either this check sees the publish, or
         * the publisher sees this need and wakes us under the lock. */
        if (need < atomic_load(&g->slot[id].want)) atomic_store(&g->slot[id].want, need);
        if (slot_ready(g, id, s, need)) break;
        pthread_cond_wait(&g->slot[id].cv, &g->mu);
    }
    atomic_fetch_sub(&g->slot[id].waiters, 1);
    pthread_mutex_unlock(&g->mu);
    if (g->stats) atomic_fetch_add(&g->ns[rt_reason], rt_now() - t0);
}

/* Under g->mu: every thread waiting on rows rechecks (completion, stop). */
static void wake_slots_locked(rt_mt *g) {
    for (int i = 0; i < RT_SLOTS; i++)
        if (atomic_load(&g->slot[i].waiters) > 0) {
            atomic_store(&g->slot[i].want, INT32_MAX);
            pthread_cond_broadcast(&g->slot[i].cv);
        }
}

/* Wait until every AU with a serial <= s is decoded. */
static void wait_completed(rt_mt *g, int64_t s) {
    if (s < 0 || atomic_load(&g->completed) > s) return;
    int64_t t0 = g->stats ? rt_now() : 0;
    pthread_mutex_lock(&g->mu);
    atomic_fetch_add(&g->waiters, 1);
    while (atomic_load(&g->completed) <= s && !g->stop) pthread_cond_wait(&g->cv, &g->mu);
    atomic_fetch_sub(&g->waiters, 1);
    pthread_mutex_unlock(&g->mu);
    if (g->stats) atomic_fetch_add(&g->ns[rt_reason], rt_now() - t0);
}

static void publish(dec_struct_t *d, int32_t rows) {
    rt_mt *g = (rt_mt *)d->ps_rt_mt;
    int id = d->u1_pic_buf_id;
    if (id < 0 || id >= RT_SLOTS) return;
    atomic_store(&g->slot[id].rows, rows);
    if (atomic_load(&g->slot[id].waiters) > 0 && rows >= atomic_load(&g->slot[id].want)) {
        pthread_mutex_lock(&g->mu);
        atomic_store(&g->slot[id].want, INT32_MAX);
        pthread_cond_broadcast(&g->slot[id].cv);
        pthread_mutex_unlock(&g->mu);
    }
}

void rt_mt_start_pic(struct _DecStruct *d, int pic_id, int mv_id) {
    rt_mt *g = (rt_mt *)d->ps_rt_mt;
    d->u4_rt_rows_done = 0;
    if (d->i4_rt_phantom) return;
    buf_mgr_t *pm = (buf_mgr_t *)d->pv_pic_buf_mgr, *mm = (buf_mgr_t *)d->pv_mv_buf_mgr;
    int64_t f = -1;
    if (pic_id >= 0 && pic_id < BUF_MGR_MAX_CNT) f = pm->ai4_free_serial[pic_id];
    if (mv_id >= 0 && mv_id < BUF_MGR_MAX_CNT && mm->ai4_free_serial[mv_id] > f) f = mm->ai4_free_serial[mv_id];
    if (f > (int64_t)d->i4_rt_serial - 1) f = (int64_t)d->i4_rt_serial - 1;
    /* The old content's readers (motion compensation, output) are AUs up to f. */
    rt_reason = RT_W_REUSE;
    wait_completed(g, f);
    rt_reason = RT_W_ROWS;
    if (pic_id >= 0 && pic_id < RT_SLOTS) {
        atomic_store(&g->slot[pic_id].rows, 0);
        atomic_store(&g->slot[pic_id].serial, d->i4_rt_serial);
    }
}

void rt_mt_phantom_redirect(struct _DecStruct *d) {
    UWORD32 luma = (UWORD32)d->u2_frm_wd_y * d->u2_frm_ht_y;
    UWORD32 chroma = (UWORD32)d->u2_frm_wd_uv * d->u2_frm_ht_uv;
    UWORD32 col = ((UWORD32)d->u2_pic_wd * d->u2_pic_ht) >> 4;
    UWORD32 mvp = sizeof(mv_pred_t) * (((UWORD32)d->u2_pic_wd * (d->u2_pic_ht + PAD_MV_BANK_ROW)) >> 4);
    UWORD32 need = ALIGN64(luma) + ALIGN64(chroma);
    UWORD32 need_mv = ALIGN64(col) + ALIGN64(mvp);
    if (d->u4_rt_dummy_size != need + need_mv || !d->pu1_rt_dummy_pic || !d->pu1_rt_dummy_mv) {
        free(d->pu1_rt_dummy_pic);
        free(d->pu1_rt_dummy_mv);
        /* Zeroed and untouched unless a damaged stream is concealed: no resident memory. */
        d->pu1_rt_dummy_pic = calloc(1, need + 64);
        d->pu1_rt_dummy_mv = calloc(1, need_mv + 64);
        d->u4_rt_dummy_size = need + need_mv;
        if (!d->pu1_rt_dummy_pic || !d->pu1_rt_dummy_mv) {
            /* Out of memory: keep the shared pointers (a phantom normally writes nothing). */
            d->u4_rt_dummy_size = 0;
            return;
        }
    }
    UWORD32 pad_h = MAX(PAD_LEN_UV_H, (PAD_LEN_Y_H >> 1)), pad_v = MAX(PAD_LEN_UV_V, PAD_LEN_Y_V);
    UWORD8 *base = d->pu1_rt_dummy_pic;
    d->s_cur_pic.pu1_buf1 = base + d->u2_frm_wd_y * (PAD_LEN_Y_V << 1) + PAD_LEN_Y_H;
    d->s_cur_pic.pu1_buf2 = base + ALIGN64(luma) + d->u2_frm_wd_uv * pad_v + pad_h;
    d->s_cur_pic.pu1_col_zero_flag = d->pu1_rt_dummy_mv;
    d->s_cur_pic.ps_mv = (mv_pred_t *)(d->pu1_rt_dummy_mv + ALIGN64(col)) + (((UWORD32)d->u2_pic_wd * OFFSET_MV_BANK_ROW) >> 4);
}

int rt_mt_phantom_slice(struct _DecStruct *d, void *slice, unsigned short first_mb) {
    dec_slice_params_t *ps_slice = (dec_slice_params_t *)slice;
    UWORD32 wd = d->u2_frm_wd_in_mbs, total = (UWORD32)d->u2_frm_ht_in_mbs * wd;
    UWORD32 next = total;
    for (int i = 0; i < d->i4_rt_num_slices; i++) {
        UWORD32 f = d->pu2_rt_first_mb[i];
        if (f > first_mb && f < next) next = f;
    }
    if (next <= first_mb) next = first_mb + 1;
    UWORD32 n = next - first_mb;
    UWORD32 last = first_mb + n - 1;
    d->u4_total_mbs_coded += n;
    ps_slice->u4_mbs_in_slice = n;
    if (wd) {
        d->u2_mbx = last % wd;
        d->u2_mby = last / wd;
    }
    d->u4_cur_mb_addr = last;
    d->u4_mb_idx = 0;
    d->u4_num_mbs_cur_nmb = 0;
    return OK;
}

/* `rows` rows through `f` in whole multiples of `mult` and the rest through libavc's C `c`:
 * the AArch64 NEON padding functions loop `mult` rows at a time (8 for luma, 4 for chroma)
 * until the count reaches exactly zero, so any other count runs past the picture. Padding
 * copies edge samples, so both give the same bytes. */
static void pad_split(ih264_pad *f, ih264_pad *c, UWORD8 *p, UWORD32 stride, UWORD32 rows, UWORD32 pad, UWORD32 mult) {
    UWORD32 bulk = rows - rows % mult;
    if (bulk) f(p, stride, bulk, pad);
    if (rows > bulk) c(p + (size_t)bulk * stride, stride, rows - bulk, pad);
}

/* Pad luma rows [r0, r1) of the current picture left and right (chroma rows [r0/2, r1/2)), as
 * libavc's end-of-picture padding does for the whole picture. */
static void pad_rows(dec_struct_t *d, UWORD32 r0, UWORD32 r1) {
    if (r1 > d->u2_pic_ht) r1 = d->u2_pic_ht;
    if (r1 <= r0 || !d->s_pad_mgr.u1_horz_pad) return;
    UWORD32 sy = d->u2_frm_wd_y, suv = d->u2_frm_wd_uv;
    UWORD32 wd = (UWORD32)d->u2_frm_wd_in_mbs << 4;
    UWORD8 *y = d->s_cur_pic.pu1_buf1 + r0 * sy;
    pad_split(d->pf_pad_left_luma, ih264_pad_left_luma, y, sy, r1 - r0, PAD_LEN_Y_H, 8);
    pad_split(d->pf_pad_right_luma, ih264_pad_right_luma, y + wd, sy, r1 - r0, PAD_LEN_Y_H, 8);
    UWORD32 c0 = r0 >> 1, c1 = r1 >> 1;
    if (c1 > c0) {
        UWORD8 *uv = d->s_cur_pic.pu1_buf2 + c0 * suv;
        pad_split(d->pf_pad_left_chroma, ih264_pad_left_chroma, uv, suv, c1 - c0, PAD_LEN_UV_H * YUV420SP_FACTOR, 4);
        pad_split(d->pf_pad_right_chroma, ih264_pad_right_chroma, uv + wd, suv, c1 - c0, PAD_LEN_UV_H * YUV420SP_FACTOR, 4);
    }
}

static void pad_top(dec_struct_t *d) {
    if (!d->s_pad_mgr.u1_vert_pad_top) return;
    d->pf_pad_top(d->ps_cur_pic->pu1_buf1 - PAD_LEN_Y_H, d->u2_frm_wd_y, d->u2_frm_wd_y, d->s_pad_mgr.u1_pad_len_y_v);
    if (no_chroma((rt_mt *)d->ps_rt_mt)) return;
    d->pf_pad_top(d->ps_cur_pic->pu1_buf2 - PAD_LEN_UV_H * YUV420SP_FACTOR, d->u2_frm_wd_uv, d->u2_frm_wd_uv,
                  d->s_pad_mgr.u1_pad_len_cr_v);
}

/* Progress is in luma rows. While macroblock row y is deblocked, rows 0..y-1 are, except the
 * three bottom luma rows (one chroma row) of row y-1 that the filtering of row y's top edges
 * still changes: luma rows below 16y - 3 (chroma below 8y - 2) are final. */
void rt_mt_rows_done(struct _DecStruct *d) {
    if (d->u4_deblk_mb_y == 0 || d->ps_cur_slice->u1_field_pic_flag || d->ps_cur_slice->u1_mbaff_frame_flag) return;
    UWORD32 fin = (d->u4_deblk_mb_y << 4) - 3;
    if (fin > d->u2_pic_ht) fin = d->u2_pic_ht;
    fin &= ~1u; /* whole chroma rows */
    if (fin <= d->u4_rt_rows_done) return;
    pad_rows(d, d->u4_rt_rows_done, fin);
    if (d->u4_rt_rows_done == 0) pad_top(d);
    d->u4_rt_rows_done = fin;
    publish(d, (int32_t)fin);
}

void rt_mt_pic_done(struct _DecStruct *d) {
    UWORD32 ht = d->u2_pic_ht;
    if (d->u4_rt_rows_done < ht) {
        pad_rows(d, d->u4_rt_rows_done, ht);
        if (d->u4_rt_rows_done == 0) pad_top(d);
    }
    if (d->s_pad_mgr.u1_vert_pad_bot) {
        UWORD8 *b = d->ps_cur_pic->pu1_buf1 - PAD_LEN_Y_H + d->u2_pic_ht * d->u2_frm_wd_y;
        d->pf_pad_bottom(b, d->u2_frm_wd_y, d->u2_frm_wd_y, d->s_pad_mgr.u1_pad_len_y_v);
        b = d->ps_cur_pic->pu1_buf2 - PAD_LEN_UV_H * YUV420SP_FACTOR + (d->u2_pic_ht >> 1) * d->u2_frm_wd_uv;
        if (!no_chroma((rt_mt *)d->ps_rt_mt))
            d->pf_pad_bottom(b, d->u2_frm_wd_uv, d->u2_frm_wd_uv, d->s_pad_mgr.u1_pad_len_cr_v);
    }
    d->u4_rt_rows_done = ht;
    publish(d, INT_MAX);
}

void rt_mt_wait_ref(struct _DecStruct *d, struct pic_buffer_t *ref, int last_row) {
    rt_mt *g = (rt_mt *)d->ps_rt_mt;
    if (!ref || d->i4_rt_phantom) return;
    int32_t s = ref->i4_rt_serial;
    if (s < 0 || s >= d->i4_rt_serial) return;
    int id = ref->u1_pic_buf_id;
    if (id < 0 || id >= RT_SLOTS) return;
    int32_t need = last_row >= (int)d->u2_pic_ht ? INT_MAX : last_row < 0 ? 1 : last_row + 1;
    wait_slot(g, id, s, need);
    /* Remember what is final now (rows only grow while the buffer holds serial s). */
    int32_t known = need;
    if (atomic_load(&g->completed) > s) {
        known = INT_MAX;
    } else if (atomic_load(&g->slot[id].serial) == s) {
        int32_t r = atomic_load(&g->slot[id].rows);
        if (r > known) known = r;
    }
    d->ai4_rt_ready_serial[id] = s + 1;
    d->ai4_rt_ready_rows[id] = known;
}

int rt_mt_may_clear(struct _DecStruct *d) {
    if (!d->ps_rt_mt) return 1;
    if (d->i4_rt_phantom) return 0;
    rt_reason = RT_W_CLEAR;
    wait_completed((rt_mt *)d->ps_rt_mt, (int64_t)d->i4_rt_serial - 1);
    rt_reason = RT_W_ROWS;
    return 1;
}

/* One row of interleaved chroma (UVUV...) split into two planes. */
static void split_uv(const UWORD8 *src, UWORD8 *u, UWORD8 *v, UWORD32 n) {
    UWORD32 c = 0;
#if defined(__SSE2__) || defined(_M_X64)
    const __m128i lo = _mm_set1_epi16(0x00ff);
    for (; c + 16 <= n; c += 16) {
        __m128i a = _mm_loadu_si128((const __m128i *)(src + 2 * c));
        __m128i b = _mm_loadu_si128((const __m128i *)(src + 2 * c + 16));
        _mm_storeu_si128((__m128i *)(u + c), _mm_packus_epi16(_mm_and_si128(a, lo), _mm_and_si128(b, lo)));
        _mm_storeu_si128((__m128i *)(v + c), _mm_packus_epi16(_mm_srli_epi16(a, 8), _mm_srli_epi16(b, 8)));
    }
#elif defined(__ARM_NEON)
    for (; c + 16 <= n; c += 16) {
        uint8x16x2_t t = vld2q_u8(src + 2 * c);
        vst1q_u8(u + c, t.val[0]);
        vst1q_u8(v + c, t.val[1]);
    }
#endif
    for (; c < n; c++) {
        u[c] = src[2 * c];
        v[c] = src[2 * c + 1];
    }
}

/* The display picture straight to the sink: luma from the decoder's own picture, chroma
 * split into two planes (the decoder keeps it interleaved). */
static void deliver_direct(dec_struct_t *d) {
    rt_mt *g = (rt_mt *)d->ps_rt_mt;
    iv_yuv_buf_t *f = &d->s_disp_frame_info;
    UWORD32 w = f->u4_y_wd, h = f->u4_y_ht;
    if (!f->pv_y_buf || !f->pv_u_buf || !w || !h) return;
    UWORD32 cw = (w + 1) >> 1, ch = (h + 1) >> 1, cs = (cw + 31) & ~31u;
    UWORD32 need = cs * ch * 2;
    if (d->u4_rt_chroma_size < need) {
        free(d->pu1_rt_chroma);
        d->pu1_rt_chroma = NULL;
        d->u4_rt_chroma_size = 0;
        void *m = NULL;
        if (posix_memalign(&m, 64, need) != 0) return;
        d->pu1_rt_chroma = m;
        d->u4_rt_chroma_size = need;
    }
    UWORD8 *u = d->pu1_rt_chroma, *v = u + cs * ch;
    const UWORD8 *src = f->pv_u_buf;
    /* A sink that reads no chroma gets these planes as they are (never read). */
    if (g->reads & 2)
        for (UWORD32 r = 0; r < ch; r++) split_uv(src + r * f->u4_u_strd, u + r * cs, v + r * cs, cw);
    rt_pic p;
    p.y = f->pv_y_buf;
    p.u = u;
    p.v = v;
    p.w = w;
    p.h = h;
    p.sy = f->u4_y_strd;
    p.suv = cs;
    p.ts = d->s_disp_op.u4_ts;
    p.depth = 8;
    g->sink(g->sink_ctx, &p);
}

int rt_mt_disp_wait(struct _DecStruct *d) {
    if (d->i4_rt_phantom) return 0;
    UWORD32 id = d->s_disp_op.u4_disp_buf_id;
    rt_reason = RT_W_DISP;
    if (id < MAX_DISP_BUFS_NEW && d->apv_buf_id_pic_buf_map[id])
        rt_mt_wait_ref(d, (pic_buffer_t *)d->apv_buf_id_pic_buf_map[id], INT_MAX);
    rt_reason = RT_W_ROWS;
    if (((rt_mt *)d->ps_rt_mt)->sink) {
        /* No copy to an output buffer: the sink reads the picture where it is. */
        deliver_direct(d);
        return 0;
    }
    return 1;
}

/* ------------------------------------------------------------------------------------------ */
/* Contexts                                                                                    */
/* ------------------------------------------------------------------------------------------ */

static void set_mode(iv_obj_t *codec, IVD_VIDEO_DECODE_MODE_T mode) {
    ivd_ctl_set_config_ip_t ip;
    ivd_ctl_set_config_op_t op;
    memset(&ip, 0, sizeof ip);
    memset(&op, 0, sizeof op);
    ip.u4_disp_wd = 0;
    ip.e_frm_skip_mode = IVD_SKIP_NONE;
    ip.e_frm_out_mode = IVD_DISPLAY_FRAME_OUT;
    ip.e_vid_dec_mode = mode;
    ip.e_cmd = IVD_CMD_VIDEO_CTL;
    ip.e_sub_cmd = IVD_CMD_CTL_SETPARAMS;
    ip.u4_size = sizeof ip;
    op.u4_size = sizeof op;
    ih264d_api_function(codec, &ip, &op);
}

static int inst_open(rt_inst *in, rt_mt *g) {
    ih264d_create_ip_t cip;
    ih264d_create_op_t cop;
    memset(&cip, 0, sizeof cip);
    memset(&cop, 0, sizeof cop);
    cip.s_ivd_create_ip_t.e_cmd = IVD_CMD_CREATE;
    cip.s_ivd_create_ip_t.u4_share_disp_buf = 0;
    cip.s_ivd_create_ip_t.e_output_format = IV_YUV_420P;
    cip.s_ivd_create_ip_t.pf_aligned_alloc = rt_zalloc;
    cip.s_ivd_create_ip_t.pf_aligned_free = rt_zfree;
    cip.s_ivd_create_ip_t.pv_mem_ctxt = NULL;
    cip.s_ivd_create_ip_t.u4_size = sizeof cip;
    cop.s_ivd_create_op_t.u4_size = sizeof cop;
    cip.u4_keep_threads_active = 1;
    if (ih264d_api_function(NULL, &cip, &cop) != IV_SUCCESS || !cop.s_ivd_create_op_t.pv_handle) return -1;
    in->codec = (iv_obj_t *)cop.s_ivd_create_op_t.pv_handle;
    in->codec->pv_fxns = (void *)ih264d_api_function;
    in->codec->u4_size = sizeof(iv_obj_t);
    in->dec = (dec_struct_t *)in->codec->pv_codec_handle;
    in->dec->ps_rt_mt = (struct rt_mt_s *)g;
    in->dec->i4_rt_serial = -1;

    ih264d_ctl_set_processor_ip_t pip;
    ih264d_ctl_set_processor_op_t pop;
    memset(&pip, 0, sizeof pip);
    memset(&pop, 0, sizeof pop);
    pip.e_cmd = IVD_CMD_VIDEO_CTL;
    pip.e_sub_cmd = (IVD_CONTROL_API_COMMAND_TYPE_T)IH264D_CMD_CTL_SET_PROCESSOR;
    pip.u4_arch = RT_AVC_ARCH(g->arch);
    pip.u4_soc = SOC_GENERIC;
    pip.u4_size = sizeof pip;
    pop.u4_size = sizeof pop;
    ih264d_api_function(in->codec, &pip, &pop);

    ih264d_ctl_set_num_cores_ip_t nip;
    ih264d_ctl_set_num_cores_op_t nop;
    memset(&nip, 0, sizeof nip);
    memset(&nop, 0, sizeof nop);
    nip.e_cmd = IVD_CMD_VIDEO_CTL;
    nip.e_sub_cmd = (IVD_CONTROL_API_COMMAND_TYPE_T)IH264D_CMD_CTL_SET_NUM_CORES;
    nip.u4_num_cores = 1;
    nip.u4_size = sizeof nip;
    nop.u4_size = sizeof nop;
    ih264d_api_function(in->codec, &nip, &nop);

    set_mode(in->codec, IVD_DECODE_HEADER);
    return 0;
}

static void inst_close(rt_inst *in) {
    if (!in->codec) return;
    ivd_delete_ip_t ip;
    ivd_delete_op_t op;
    memset(&ip, 0, sizeof ip);
    memset(&op, 0, sizeof op);
    ip.e_cmd = IVD_CMD_DELETE;
    ip.u4_size = sizeof ip;
    op.u4_size = sizeof op;
    dec_struct_t *d = in->dec;
    UWORD8 *dp = d->pu1_rt_dummy_pic, *dm = d->pu1_rt_dummy_mv, *dc = d->pu1_rt_chroma;
    ih264d_api_function(in->codec, &ip, &op);
    free(dp);
    free(dm);
    free(dc);
    for (int i = 0; i < 3; i++) free(in->dummy_out[i]);
    in->codec = NULL;
}

static rt_obuf *get_buf(rt_mt *g) {
    pthread_mutex_lock(&g->mu);
    rt_obuf *b = g->free_bufs;
    if (b) g->free_bufs = b->next;
    pthread_mutex_unlock(&g->mu);
    if (b && (b->size[0] != g->buf_size[0] || b->size[1] != g->buf_size[1])) {
        for (int i = 0; i < 3; i++) free(b->p[i]);
        free(b);
        b = NULL;
    }
    if (!b) {
        b = calloc(1, sizeof *b);
        if (!b) return NULL;
        for (int i = 0; i < 3; i++) {
            b->size[i] = g->buf_size[i];
            b->p[i] = rt_alloc(NULL, 64, (WORD32)b->size[i]);
            if (!b->p[i]) {
                for (int j = 0; j < 3; j++) free(b->p[j]);
                free(b);
                return NULL;
            }
        }
    }
    b->next = NULL;
    return b;
}

static void put_buf(rt_mt *g, rt_obuf *b) {
    if (!b) return;
    pthread_mutex_lock(&g->mu);
    b->next = g->free_bufs;
    g->free_bufs = b;
    pthread_mutex_unlock(&g->mu);
}

/* One decode call with the given output buffers. */
static void call(rt_inst *in, const UWORD8 *data, size_t len, uint32_t ts, UWORD8 **bufs, uint32_t *sizes, ivd_video_decode_op_t *op) {
    ivd_video_decode_ip_t ip;
    memset(&ip, 0, sizeof ip);
    memset(op, 0, sizeof *op);
    ip.e_cmd = IVD_CMD_VIDEO_DECODE;
    ip.u4_ts = ts;
    ip.pv_stream_buffer = (void *)data;
    ip.u4_num_Bytes = (UWORD32)len;
    ip.u4_size = sizeof ip;
    op->u4_size = sizeof *op;
    if (bufs) {
        ip.s_out_buffer.u4_num_bufs = 3;
        for (int i = 0; i < 3; i++) {
            ip.s_out_buffer.pu1_bufs[i] = bufs[i];
            ip.s_out_buffer.u4_min_out_buf_size[i] = sizes[i];
        }
    }
    ih264d_api_function(in->codec, &ip, op);
}

static void put_buf(rt_mt *g, rt_obuf *b);

static void record(rt_au *au, rt_obuf *b, ivd_video_decode_op_t *op) {
    iv_yuv_buf_t *f = &op->s_disp_frm_buf;
    if (au->nout >= RT_MAXOUT || !f->pv_y_buf || !f->u4_y_wd || !f->u4_y_ht) {
        return;
    }
    rt_out *o = &au->out[au->nout++];
    o->b = b;
    o->w = f->u4_y_wd;
    o->h = f->u4_y_ht;
    o->sy = f->u4_y_strd;
    o->suv = f->u4_u_strd;
    o->ts = op->u4_ts;
}

static int alloc_dummy(rt_inst *in) {
    uint32_t aw = (in->w + 15) / 16 * 16, ah = (in->h + 15) / 16 * 16;
    uint32_t sizes[3] = {aw * ah, aw * ah / 4, aw * ah / 4};
    for (int i = 0; i < 3; i++) {
        free(in->dummy_out[i]);
        in->dummy_out[i] = rt_alloc(NULL, 64, (WORD32)sizes[i]);
        in->dummy_size[i] = sizes[i];
        if (!in->dummy_out[i]) return -1;
    }
    return 0;
}

/* Empty chroma kernels: what a sink that reads no chroma gets instead of the real ones. In
 * H.264 no luma sample depends on a chroma sample (prediction, residual, deblocking and its bS
 * read luma and the coded coefficients only), so the luma planes are the same, and the
 * chroma planes are left unreconstructed. */
static void nop_dwp(UWORD8 *a, UWORD8 *b, UWORD8 *c, WORD32 d, WORD32 e, WORD32 f, WORD32 g, WORD32 h) {
    (void)a, (void)b, (void)c, (void)d, (void)e, (void)f, (void)g, (void)h;
}
static void nop_wp(UWORD8 *a, UWORD8 *b, WORD32 c, WORD32 d, WORD32 e, WORD32 f, WORD32 g, WORD32 h, WORD32 i) {
    (void)a, (void)b, (void)c, (void)d, (void)e, (void)f, (void)g, (void)h, (void)i;
}
static void nop_wbp(UWORD8 *a, UWORD8 *b, UWORD8 *c, WORD32 d, WORD32 e, WORD32 f, WORD32 g, WORD32 h, WORD32 i,
                    WORD32 j, WORD32 k, WORD32 l, WORD32 m) {
    (void)a, (void)b, (void)c, (void)d, (void)e, (void)f, (void)g, (void)h, (void)i, (void)j, (void)k, (void)l, (void)m;
}
static void nop_pad(UWORD8 *a, WORD32 b, WORD32 c, WORD32 d) { (void)a, (void)b, (void)c, (void)d; }
static void nop_mc(UWORD8 *a, UWORD8 *b, WORD32 c, WORD32 d, WORD32 e, WORD32 f, WORD32 g, WORD32 h) {
    (void)a, (void)b, (void)c, (void)d, (void)e, (void)f, (void)g, (void)h;
}
static void nop_intra(UWORD8 *a, UWORD8 *b, WORD32 c, WORD32 d, WORD32 e) { (void)a, (void)b, (void)c, (void)d, (void)e; }
static void nop_recon(WORD16 *a, UWORD8 *b, UWORD8 *c, WORD32 d, WORD32 e, const UWORD16 *f, const UWORD16 *g, UWORD32 h,
                      WORD16 *i, WORD16 *j) {
    (void)a, (void)b, (void)c, (void)d, (void)e, (void)f, (void)g, (void)h, (void)i, (void)j;
}
static void nop_bs4(UWORD8 *a, WORD32 b, WORD32 c, WORD32 d, WORD32 e, WORD32 f) {
    (void)a, (void)b, (void)c, (void)d, (void)e, (void)f;
}
static void nop_bslt4(UWORD8 *a, WORD32 b, WORD32 c, WORD32 d, WORD32 e, WORD32 f, UWORD32 g, const UWORD8 *h,
                      const UWORD8 *i) {
    (void)a, (void)b, (void)c, (void)d, (void)e, (void)f, (void)g, (void)h, (void)i;
}

/* Swap the decoder's chroma kernels for the empty ones (off) or back. Checked per access unit:
 * libavc may set its function table again (a new sequence), which brings the real kernels
 * back; they are saved again then. */
static void chroma_fns(rt_inst *in, int off) {
    dec_struct_t *d = in->dec;
    if (off && d->pf_inter_pred_chroma != nop_mc) {
        in->chroma.dwp = d->pf_default_weighted_pred_chroma;
        in->chroma.wp = d->pf_weighted_pred_chroma;
        in->chroma.wbp = d->pf_weighted_bi_pred_chroma;
        in->chroma.pad_l = d->pf_pad_left_chroma;
        in->chroma.pad_r = d->pf_pad_right_chroma;
        in->chroma.mc = d->pf_inter_pred_chroma;
        for (int i = 0; i < 4; i++) in->chroma.intra[i] = d->apf_intra_pred_chroma[i];
        in->chroma.recon = d->pf_iquant_itrans_recon_chroma_4x4;
        in->chroma.recon_dc = d->pf_iquant_itrans_recon_chroma_4x4_dc;
        in->chroma.v4 = d->pf_deblk_chroma_vert_bs4;
        in->chroma.v4m = d->pf_deblk_chroma_vert_bs4_mbaff;
        in->chroma.h4 = d->pf_deblk_chroma_horz_bs4;
        in->chroma.vlt = d->pf_deblk_chroma_vert_bslt4;
        in->chroma.vltm = d->pf_deblk_chroma_vert_bslt4_mbaff;
        in->chroma.hlt = d->pf_deblk_chroma_horz_bslt4;
        d->pf_default_weighted_pred_chroma = nop_dwp;
        d->pf_weighted_pred_chroma = nop_wp;
        d->pf_weighted_bi_pred_chroma = nop_wbp;
        d->pf_pad_left_chroma = nop_pad;
        d->pf_pad_right_chroma = nop_pad;
        d->pf_inter_pred_chroma = nop_mc;
        for (int i = 0; i < 4; i++) d->apf_intra_pred_chroma[i] = nop_intra;
        d->pf_iquant_itrans_recon_chroma_4x4 = nop_recon;
        d->pf_iquant_itrans_recon_chroma_4x4_dc = nop_recon;
        d->pf_deblk_chroma_vert_bs4 = nop_bs4;
        d->pf_deblk_chroma_vert_bs4_mbaff = nop_bs4;
        d->pf_deblk_chroma_horz_bs4 = nop_bs4;
        d->pf_deblk_chroma_vert_bslt4 = nop_bslt4;
        d->pf_deblk_chroma_vert_bslt4_mbaff = nop_bslt4;
        d->pf_deblk_chroma_horz_bslt4 = nop_bslt4;
        in->chroma_off = 1;
    } else if (!off && in->chroma_off) {
        if (d->pf_inter_pred_chroma == nop_mc) {
            d->pf_default_weighted_pred_chroma = in->chroma.dwp;
            d->pf_weighted_pred_chroma = in->chroma.wp;
            d->pf_weighted_bi_pred_chroma = in->chroma.wbp;
            d->pf_pad_left_chroma = in->chroma.pad_l;
            d->pf_pad_right_chroma = in->chroma.pad_r;
            d->pf_inter_pred_chroma = in->chroma.mc;
            for (int i = 0; i < 4; i++) d->apf_intra_pred_chroma[i] = in->chroma.intra[i];
            d->pf_iquant_itrans_recon_chroma_4x4 = in->chroma.recon;
            d->pf_iquant_itrans_recon_chroma_4x4_dc = in->chroma.recon_dc;
            d->pf_deblk_chroma_vert_bs4 = in->chroma.v4;
            d->pf_deblk_chroma_vert_bs4_mbaff = in->chroma.v4m;
            d->pf_deblk_chroma_horz_bs4 = in->chroma.h4;
            d->pf_deblk_chroma_vert_bslt4 = in->chroma.vlt;
            d->pf_deblk_chroma_vert_bslt4_mbaff = in->chroma.vltm;
            d->pf_deblk_chroma_horz_bslt4 = in->chroma.hlt;
        }
        in->chroma_off = 0;
    }
}

static void decode_au(rt_inst *in, rt_au *au) {
    rt_mt *g = in->g;
    dec_struct_t *d = in->dec;
    int owner = au->owner == in->idx;
    d->i4_rt_serial = (WORD32)au->serial;
    d->i4_rt_phantom = !owner;
    d->i4_rt_num_slices = au->nslices;
    d->pu2_rt_first_mb = au->first_mb;
    if (d->pv_pic_buf_mgr) ((buf_mgr_t *)d->pv_pic_buf_mgr)->i4_cur_serial = (WORD32)au->serial;
    if (d->pv_mv_buf_mgr) ((buf_mgr_t *)d->pv_mv_buf_mgr)->i4_cur_serial = (WORD32)au->serial;

    if (au->flush) {
        if (!in->header_done) return;
        ivd_ctl_flush_ip_t fip;
        ivd_ctl_flush_op_t fop;
        memset(&fip, 0, sizeof fip);
        memset(&fop, 0, sizeof fop);
        fip.e_cmd = IVD_CMD_VIDEO_CTL;
        fip.e_sub_cmd = IVD_CMD_CTL_FLUSH;
        fip.u4_size = sizeof fip;
        fop.u4_size = sizeof fop;
        ih264d_api_function(in->codec, &fip, &fop);
        for (int n = 0; n < 64; n++) {
            ivd_video_decode_op_t op;
            /* With a sink, pictures leave from the decoder's buffers (rt_mt_disp_wait). */
            int conv = owner && !g->sink;
            rt_obuf *b = conv ? get_buf(g) : NULL;
            if (conv && !b) break;
            call(in, NULL, 0, 0, conv ? b->p : in->dummy_out, conv ? b->size : in->dummy_size, &op);
            if (!op.u4_output_present) {
                put_buf(g, b);
                break;
            }
            if (conv) {
                int before = au->nout;
                record(au, b, &op);
                if (au->nout == before) put_buf(g, b);
            }
        }
        set_mode(in->codec, IVD_DECODE_FRAME);
        return;
    }

    /* Chroma only for a consumer that reads it (rt_avc_mt_set_reads); only after the headers
     * (libavc sets its function table up then). */
    if (in->header_done) chroma_fns(in, no_chroma(g));

    const UWORD8 *data = au->data;
    size_t len = au->len;
    int calls = 0;
    while (len > 0 && calls++ < 64) {
        ivd_video_decode_op_t op;
        rt_obuf *b = NULL;
        if (!in->header_done) {
            call(in, data, len, au->ts, NULL, NULL, &op);
            if (op.u4_pic_wd && op.u4_pic_ht && op.u4_pic_wd <= 16384 && op.u4_pic_ht <= 16384) {
                in->w = op.u4_pic_wd;
                in->h = op.u4_pic_ht;
                if (alloc_dummy(in) != 0) break;
                pthread_mutex_lock(&g->mu);
                uint32_t aw = (in->w + 15) / 16 * 16, ah = (in->h + 15) / 16 * 16;
                g->buf_size[0] = aw * ah;
                g->buf_size[1] = g->buf_size[2] = aw * ah / 4;
                pthread_mutex_unlock(&g->mu);
                in->header_done = 1;
                set_mode(in->codec, IVD_DECODE_FRAME);
            }
        } else {
            int conv = owner && !g->sink;
            if (conv) {
                b = get_buf(g);
                if (!b) break;
            }
            call(in, data, len, au->ts, conv ? b->p : in->dummy_out, conv ? b->size : in->dummy_size, &op);
            if (conv) {
                int before = au->nout;
                if (op.u4_output_present) record(au, b, &op);
                if (au->nout == before) put_buf(g, b);
            }
        }
        size_t used = op.u4_num_bytes_consumed;
        if (used == 0) break;
        if (used > len) used = len;
        data += used;
        len -= used;
    }
}

static void *inst_main(void *arg) {
    rt_inst *in = arg;
    rt_mt *g = in->g;
    for (;;) {
        pthread_mutex_lock(&g->mu);
        while (!g->stop && in->next >= g->submitted) pthread_cond_wait(&g->cv_work, &g->mu);
        if (g->stop) {
            pthread_mutex_unlock(&g->mu);
            break;
        }
        rt_au *au = &g->ring[in->next % RT_RING];
        pthread_mutex_unlock(&g->mu);

        int64_t t0 = g->stats && au->owner == in->idx ? rt_now() : 0;
        decode_au(in, au);
        if (t0) {
            atomic_fetch_add(&g->ns[RT_W_DECODE], rt_now() - t0);
            atomic_fetch_add(&g->ns[RT_W_AUS], 1);
        }
        if (au->owner == in->idx) {
            pthread_mutex_lock(&g->mu);
            au->done = 1;
            int64_t c = atomic_load(&g->completed);
            while (c < g->submitted && g->ring[c % RT_RING].done) c++;
            atomic_store(&g->completed, c);
            pthread_cond_broadcast(&g->cv);
            wake_slots_locked(g);
            pthread_mutex_unlock(&g->mu);
        }
        if (atomic_fetch_sub(&au->pending, 1) == 1) {
            pthread_mutex_lock(&g->mu);
            pthread_cond_broadcast(&g->cv);
            pthread_mutex_unlock(&g->mu);
        }
        in->next++;
    }
    return NULL;
}

static void group_close(rt_mt *g) {
    if (!g) return;
    if (g->stats) {
        fprintf(stderr, "rt_avc_mt k=%d:", g->k);
        for (int i = 0; i < 7; i++)
            fprintf(stderr, " %s=%.3f", rt_reason_name[i],
                    i == RT_W_AUS ? (double)atomic_load(&g->ns[i]) : atomic_load(&g->ns[i]) / 1e9);
        fprintf(stderr, "\n");
    }
    pthread_mutex_lock(&g->mu);
    g->stop = 1;
    pthread_cond_broadcast(&g->cv_work);
    pthread_cond_broadcast(&g->cv);
    wake_slots_locked(g);
    pthread_mutex_unlock(&g->mu);
    for (int i = 0; i < g->k; i++)
        if (g->inst[i].started) pthread_join(g->inst[i].th, NULL);
    for (int i = 0; i < g->k; i++) inst_close(&g->inst[i]);
    for (int i = 0; i < RT_RING; i++) {
        rt_au *au = &g->ring[i];
        free(au->data);
        free(au->first_mb);
        for (int j = 0; j < au->nout; j++) {
            rt_obuf *b = au->out[j].b;
            if (b) {
                for (int p = 0; p < 3; p++) free(b->p[p]);
                free(b);
            }
        }
    }
    while (g->free_bufs) {
        rt_obuf *b = g->free_bufs;
        g->free_bufs = b->next;
        for (int p = 0; p < 3; p++) free(b->p[p]);
        free(b);
    }
    rt_zfree(NULL, g->shared[0]);
    rt_zfree(NULL, g->shared[1]);
    for (int i = 0; i < 32; i++) free(g->sps[i]);
    pthread_mutex_destroy(&g->mu);
    pthread_cond_destroy(&g->cv);
    pthread_cond_destroy(&g->cv_work);
    for (int i = 0; i < RT_SLOTS; i++) pthread_cond_destroy(&g->slot[i].cv);
    free(g->inst);
    free(g);
}

static rt_mt *group_open(int k, int arch) {
    rt_mt *g = calloc(1, sizeof *g);
    if (!g) return NULL;
    g->k = k;
    g->arch = arch;
    /* K AUs decoding at once plus one queued each side: every output slot it holds is a picture */
    g->window = k + 2;
    g->reads = 3;
    {
        const char *e = getenv("RETINA_MT_STATS");
        g->stats = e && *e && *e != '0';
        /* Developer check of chroma_fns: luma-only decoding whatever the consumer reads (the
         * luma planes must stay bit-exact; the chroma planes are then not meaningful). */
        e = getenv("RETINA_AVC_NO_CHROMA");
        g->force_no_chroma = e && *e == '1';
    }
    pthread_mutex_init(&g->mu, NULL);
    pthread_cond_init(&g->cv, NULL);
    pthread_cond_init(&g->cv_work, NULL);
    for (int i = 0; i < RT_SLOTS; i++) {
        atomic_store(&g->slot[i].serial, -1);
        atomic_store(&g->slot[i].rows, 0);
        atomic_store(&g->slot[i].waiters, 0);
        atomic_store(&g->slot[i].want, INT32_MAX);
        pthread_cond_init(&g->slot[i].cv, NULL);
    }
    g->inst = calloc((size_t)k, sizeof *g->inst);
    if (!g->inst) {
        free(g);
        return NULL;
    }
    for (int i = 0; i < k; i++) {
        rt_inst *in = &g->inst[i];
        in->g = g;
        in->idx = i;
        if (inst_open(in, g) != 0) {
            group_close(g);
            return NULL;
        }
    }
    for (int i = 0; i < k; i++) {
        rt_inst *in = &g->inst[i];
        if (pthread_create(&in->th, NULL, inst_main, in) != 0) {
            group_close(g);
            return NULL;
        }
        in->started = 1;
    }
    return g;
}

/* ------------------------------------------------------------------------------------------ */
/* Bitstream helpers: NAL units, first_mb_in_slice, the SPS fields that matter                 */
/* ------------------------------------------------------------------------------------------ */

typedef struct {
    const UWORD8 *p;
    size_t n, bit;
} rbsp;

/* Emulation prevention bytes removed into `out` (at most `cap` bytes). */
static size_t unescape(const UWORD8 *p, size_t n, UWORD8 *out, size_t cap) {
    size_t o = 0, zeros = 0;
    for (size_t i = 0; i < n && o < cap; i++) {
        if (zeros >= 2 && p[i] == 3) {
            zeros = 0;
            continue;
        }
        zeros = p[i] == 0 ? zeros + 1 : 0;
        out[o++] = p[i];
    }
    return o;
}

static int rd_bit(rbsp *r) {
    if (r->bit >= r->n * 8) return -1;
    int b = (r->p[r->bit >> 3] >> (7 - (r->bit & 7))) & 1;
    r->bit++;
    return b;
}

static int64_t rd_ue(rbsp *r) {
    int z = 0, b;
    while ((b = rd_bit(r)) == 0) {
        if (++z > 31) return -1;
    }
    if (b < 0) return -1;
    int64_t v = 1;
    for (int i = 0; i < z; i++) {
        int c = rd_bit(r);
        if (c < 0) return -1;
        v = (v << 1) | c;
    }
    return v - 1;
}

static int skip_se(rbsp *r) { return rd_ue(r) < 0 ? -1 : 0; }

/* frame_mbs_only_flag of an SPS (payload after the NAL header), or -1. */
static int sps_frame_mbs_only(const UWORD8 *p, size_t n) {
    UWORD8 buf[512];
    rbsp r = {buf, unescape(p, n, buf, sizeof buf), 0};
    if (r.n < 3) return -1;
    int profile = r.p[0];
    r.bit = 24;
    if (rd_ue(&r) < 0) return -1; /* sps id */
    if (profile == 100 || profile == 110 || profile == 122 || profile == 244 || profile == 44 || profile == 83 || profile == 86 || profile == 118 ||
        profile == 128 || profile == 138 || profile == 139 || profile == 134 || profile == 135) {
        int64_t cf = rd_ue(&r);
        if (cf < 0) return -1;
        if (cf == 3) rd_bit(&r);
        if (rd_ue(&r) < 0 || rd_ue(&r) < 0) return -1;
        rd_bit(&r);
        if (rd_bit(&r) == 1) {
            for (int i = 0; i < (cf != 3 ? 8 : 12); i++) {
                if (rd_bit(&r) == 1) {
                    int size = i < 6 ? 16 : 64, last = 8, next = 8;
                    for (int j = 0; j < size; j++) {
                        if (next != 0) {
                            int64_t u = rd_ue(&r);
                            if (u < 0) return -1;
                            int64_t delta = (u & 1) ? (u + 1) / 2 : -(u / 2);
                            next = (int)((last + delta + 256) % 256);
                        }
                        last = next == 0 ? last : next;
                    }
                }
            }
        }
    }
    if (rd_ue(&r) < 0) return -1; /* log2_max_frame_num */
    int64_t poc = rd_ue(&r);
    if (poc == 0) {
        if (rd_ue(&r) < 0) return -1;
    } else if (poc == 1) {
        rd_bit(&r);
        if (skip_se(&r) < 0 || skip_se(&r) < 0) return -1;
        int64_t c = rd_ue(&r);
        if (c < 0 || c > 255) return -1;
        for (int64_t i = 0; i < c; i++)
            if (skip_se(&r) < 0) return -1;
    } else if (poc != 2) {
        return -1;
    }
    if (rd_ue(&r) < 0) return -1; /* max_num_ref_frames */
    rd_bit(&r);
    if (rd_ue(&r) < 0 || rd_ue(&r) < 0) return -1;
    return rd_bit(&r);
}

/* Next NAL unit in Annex B data: payload start and length, or 0 at the end. */
static int next_nal(const UWORD8 *d, size_t n, size_t *pos, const UWORD8 **nal, size_t *len) {
    size_t i = *pos;
    while (i + 3 <= n && !(d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1)) i++;
    if (i + 3 > n) return 0;
    size_t s = i + 3, e = s;
    while (e + 3 <= n && !(d[e] == 0 && d[e + 1] == 0 && (d[e + 2] == 1 || (d[e + 2] == 0 && e + 3 < n && d[e + 3] == 1)))) e++;
    if (e + 3 > n) e = n;
    *nal = d + s;
    *len = e - s;
    *pos = e;
    return 1;
}

/* ------------------------------------------------------------------------------------------ */
/* Caller side                                                                                 */
/* ------------------------------------------------------------------------------------------ */

static void emit_ready(rt_mt *g, rt_cb cb, void *ctx, int64_t upto) {
    for (;;) {
        pthread_mutex_lock(&g->mu);
        int64_t e = g->emitted;
        int ok = e < upto && atomic_load(&g->completed) > e;
        pthread_mutex_unlock(&g->mu);
        if (!ok) return;
        rt_au *au = &g->ring[e % RT_RING];
        for (int i = 0; i < au->nout; i++) {
            rt_out *o = &au->out[i];
            rt_pic p;
            p.y = o->b->p[0];
            p.u = o->b->p[1];
            p.v = o->b->p[2];
            p.w = o->w;
            p.h = o->h;
            p.sy = o->sy;
            p.suv = o->suv;
            p.ts = o->ts;
            p.depth = 8;
            if (cb) cb(ctx, &p);
            put_buf(g, o->b);
            o->b = NULL;
        }
        au->nout = 0;
        pthread_mutex_lock(&g->mu);
        g->emitted = e + 1;
        pthread_cond_broadcast(&g->cv);
        pthread_mutex_unlock(&g->mu);
    }
}

/* Queue one AU (data copied; NULL data: flush). Emits what is ready on the way. */
static int submit(rt_mt *g, const UWORD8 *data, size_t len, uint32_t ts, int flush, rt_cb cb, void *ctx) {
    for (;;) {
        emit_ready(g, cb, ctx, INT64_MAX);
        pthread_mutex_lock(&g->mu);
        int64_t s = g->submitted;
        rt_au *au = &g->ring[s % RT_RING];
        int full = s - g->emitted >= g->window || atomic_load(&au->pending) > 0;
        if (!full || g->stop) {
            pthread_mutex_unlock(&g->mu);
            break;
        }
        if (atomic_load(&g->completed) > g->emitted) {
            pthread_mutex_unlock(&g->mu);
            continue;
        }
        /* Completions and released slots broadcast under the lock: nothing is missed. */
        int64_t t0 = g->stats ? rt_now() : 0;
        atomic_fetch_add(&g->waiters, 1);
        pthread_cond_wait(&g->cv, &g->mu);
        atomic_fetch_sub(&g->waiters, 1);
        if (t0) atomic_fetch_add(&g->ns[RT_W_WINDOW], rt_now() - t0);
        pthread_mutex_unlock(&g->mu);
    }
    int64_t s = g->submitted;
    rt_au *au = &g->ring[s % RT_RING];
    free(au->data);
    free(au->first_mb);
    memset(au, 0, sizeof *au);
    au->serial = s;
    au->ts = ts;
    au->flush = flush;
    au->owner = flush ? 0 : (int)(s % g->k);
    if (!flush) {
        au->data = malloc(len + 8);
        if (!au->data) return -1;
        memcpy(au->data, data, len);
        memset(au->data + len, 0, 8);
        au->len = len;
        /* first_mb_in_slice of every slice, for the phantoms */
        size_t pos = 0, n;
        const UWORD8 *nal;
        int cap = 0;
        while (next_nal(au->data, len, &pos, &nal, &n)) {
            int t = n ? nal[0] & 0x1f : 0;
            if ((t == 1 || t == 5) && n > 1) {
                UWORD8 buf[16];
                rbsp r = {buf, unescape(nal + 1, n - 1 < 16 ? n - 1 : 16, buf, sizeof buf), 0};
                int64_t f = rd_ue(&r);
                if (f < 0 || f > 65535) continue;
                if (au->nslices == cap) {
                    cap = cap ? cap * 2 : 16;
                    UWORD16 *m = realloc(au->first_mb, (size_t)cap * sizeof *m);
                    if (!m) break;
                    au->first_mb = m;
                }
                au->first_mb[au->nslices++] = (UWORD16)f;
            }
        }
    }
    atomic_store(&au->pending, g->k);
    pthread_mutex_lock(&g->mu);
    g->submitted = s + 1;
    pthread_cond_broadcast(&g->cv_work);
    pthread_mutex_unlock(&g->mu);
    return 0;
}

/* Wait until everything queued is decoded and handed out. */
static void drain(rt_mt *g, rt_cb cb, void *ctx) {
    for (;;) {
        emit_ready(g, cb, ctx, INT64_MAX);
        pthread_mutex_lock(&g->mu);
        int left = g->emitted < g->submitted && !g->stop;
        if (left && atomic_load(&g->completed) <= g->emitted) {
            atomic_fetch_add(&g->waiters, 1);
            pthread_cond_wait(&g->cv, &g->mu);
            atomic_fetch_sub(&g->waiters, 1);
        }
        pthread_mutex_unlock(&g->mu);
        if (!left) return;
    }
}

void *rt_avc_mt_open(int k, int arch) {
    rt_avc_mt *h = calloc(1, sizeof *h);
    if (!h) return NULL;
    h->k = k < 1 ? 1 : k > 32 ? 32 : k;
    h->arch = arch;
    h->g = group_open(h->k, arch);
    if (!h->g) {
        free(h);
        return NULL;
    }
    return h;
}

/* Flush what the group holds, then close it. */
static void group_end(rt_avc_mt *h, rt_cb cb, void *ctx) {
    if (!h->g) return;
    submit(h->g, NULL, 0, 0, 1, cb, ctx);
    drain(h->g, cb, ctx);
    group_close(h->g);
    h->g = NULL;
}

int rt_avc_mt_decode(void *hv, const uint8_t *data, size_t len, uint32_t ts, rt_cb cb, void *ctx) {
    rt_avc_mt *h = hv;
    if (h->g) {
        /* A sequence that changes, or an interlaced one, restarts the group or falls back to
         * one plain decoder. */
        size_t pos = 0, n;
        const UWORD8 *nal;
        int restart = 0, interlaced = 0;
        while (next_nal(data, len, &pos, &nal, &n)) {
            if (n < 2 || (nal[0] & 0x1f) != 7) continue;
            int fmo = sps_frame_mbs_only(nal + 1, n - 1);
            if (fmo != 1) interlaced = 1;
            UWORD8 buf[16];
            rbsp r = {buf, unescape(nal + 1, n - 1 < 16 ? n - 1 : 16, buf, sizeof buf), 24};
            int64_t id = rd_ue(&r);
            if (id < 0 || id > 31) continue;
            rt_mt *g = h->g;
            if (g->sps[id] && (g->sps_len[id] != n || memcmp(g->sps[id], nal, n) != 0)) restart = 1;
            if (!restart && !g->sps[id]) {
                g->sps[id] = malloc(n);
                if (g->sps[id]) {
                    memcpy(g->sps[id], nal, n);
                    g->sps_len[id] = n;
                }
            }
        }
        if (interlaced) {
            group_end(h, cb, ctx);
            h->plain = rt_avc_open(h->k > 3 ? 3 : h->k, h->arch);
            if (!h->plain) return -1;
        } else if (restart) {
            rt_cb sink = h->g->sink;
            void *sink_ctx = h->g->sink_ctx;
            int reads = h->g->reads;
            group_end(h, cb, ctx);
            h->g = group_open(h->k, h->arch);
            if (!h->g) return -1;
            h->g->sink = sink;
            h->g->sink_ctx = sink_ctx;
            h->g->reads = reads;
            return rt_avc_mt_decode(hv, data, len, ts, cb, ctx);
        }
    }
    if (h->plain) return rt_avc_decode(h->plain, data, len, ts, cb, ctx);
    if (!h->g) return -1;
    return submit(h->g, data, len, ts, 0, cb, ctx);
}

void rt_avc_mt_flush(void *hv, rt_cb cb, void *ctx) {
    rt_avc_mt *h = hv;
    if (h->plain) {
        rt_avc_flush(h->plain, cb, ctx);
        return;
    }
    if (!h->g) return;
    submit(h->g, NULL, 0, 0, 1, cb, ctx);
    drain(h->g, cb, ctx);
}

/* Pictures to `cb` from the decoder's threads (NULL: in order, through decode/flush). Only
 * between ranges: everything queued is drained first. */
void rt_avc_mt_set_sink(void *hv, rt_cb cb, void *ctx) {
    rt_avc_mt *h = hv;
    if (h->g) {
        drain(h->g, NULL, NULL);
        h->g->sink = cb;
        h->g->sink_ctx = ctx;
    }
}

/* What the sink reads of the pictures (bit 0 luma, bit 1 chroma; 3 by default). Only
 * between ranges. Without chroma, the pictures' chroma is not reconstructed, references
 * included: a range decoded with chroma must not reference a picture decoded without it
 * (codec.rs starts each range with an IDR picture or a new decoder). */
void rt_avc_mt_set_reads(void *hv, int reads) {
    rt_avc_mt *h = hv;
    if (h->g) {
        drain(h->g, NULL, NULL);
        h->g->reads = reads;
    }
}

void rt_avc_mt_close(void *hv) {
    rt_avc_mt *h = hv;
    if (!h) return;
    if (h->g) group_close(h->g);
    if (h->plain) rt_avc_close(h->plain);
    free(h);
}
