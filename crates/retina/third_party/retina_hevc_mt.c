/* Retina's frame-threaded HEVC decoding over libhevc (Apache-2.0, ./libhevc): K libhevc
 * instances in lockstep. Every instance reads every access unit (AU); AU number s is decoded by
 * instance s % K (its owner, with its own worker threads) and only accounted for by the others
 * (phantoms: headers, references, buffers, display order). The instances share one picture
 * pool and one MV-bank pool; the owner of a picture publishes how many of its rows are final,
 * and inter prediction, temporal MV prediction and display conversion wait for what they read.
 * Part of Retina (MIT). */
#include <limits.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sched.h>
#include <time.h>

#include "ihevc_typedefs.h"
#include "iv.h"
#include "ivd.h"
#include "ihevcd_cxa.h"
#include "ihevc_defs.h"
#include "ihevc_debug.h"
#include "ihevc_structs.h"
#include "ihevc_macros.h"
#include "ihevc_platform_macros.h"
#include "ihevc_cabac_tables.h"
#include "ihevc_buf_mgr.h"
#include "ihevcd_defs.h"
#include "ihevcd_function_selector.h"
#include "ihevcd_structs.h"

#include "retina_ittiam.h"
#include "retina_hevc_mt.h"

#define RT_RING 256
#define RT_MAXOUT 8
#define RT_SLOTS BUF_MGR_MAX_CNT
#define RT_MAXROWS 1100

typedef struct rt_obuf {
    struct rt_obuf *next;
    UWORD8 *p[3];
    uint32_t size[3];
    int64_t seq; /* while held by the caller: its place in the hand-out order */
} rt_obuf;

typedef struct {
    rt_obuf *b;
    rt_pic pic;
} rt_out;

typedef struct {
    UWORD8 *data;
    size_t len;
    uint32_t ts;
    int64_t serial;
    int owner;
    int flush;
    int done;
    atomic_int pending;
    int nout;
    rt_out out[RT_MAXOUT];
} rt_au;

struct rt_hmt;

typedef struct {
    struct rt_hmt *g;
    int idx;
    iv_obj_t *codec;
    codec_t *c;
    pthread_t th;
    int started;
    int header_done;
    /* The AU that last filled each picture buffer (every instance records it). */
    int32_t pic_serial[RT_SLOTS];
    /* Owner side: the picture being decoded and its CTB rows' progress. */
    int cur_id;
    int ctb_log2, wd_ctb, ht_ctb, pic_ht;
    atomic_int row_done[RT_MAXROWS];
    int frontier;
    pthread_mutex_t row_mu;
    /* RETINA_HEVC_MT_DEBUG: per AU (ring index) what this instance did: pic id, mv id, POC,
     * pictures decoded so far, display buffer. */
    int32_t trace[RT_RING][5];
    /* Output buffers for phantom calls: libhevc wants them, nothing is written to them. */
    UWORD8 *dummy[3];
    uint32_t dummy_size[3];
    int64_t next;
} rt_inst;

typedef struct rt_hmt {
    int k, cores, arch;
    rt_inst *inst;
    pthread_mutex_t mu;
    pthread_cond_t cv;      /* completion, window, released buffers */
    pthread_cond_t cv_work; /* new AUs for the instances */
    int stop;
    rt_au ring[RT_RING];
    int64_t submitted;
    _Atomic int64_t completed; /* every serial < completed is decoded by its owner */
    int64_t emitted;
    int window;
    struct {
        _Atomic int32_t serial;
        _Atomic int32_t rows; /* luma rows final; INT_MAX: complete */
        atomic_int waiters;
        _Atomic int32_t want;
        pthread_cond_t cv;
    } slot[RT_SLOTS];
    void *shared[2];
    size_t shared_size[2];
    rt_obuf *free_bufs;
    uint32_t buf_size[3];
    /* Caller-held output buffers (async: given back by rt_hevc_mt_release), the next hand-out
     * number, and the window (rt_hevc_mt_set_async): a picture waits to be handed out while
     * the oldest picture the caller still holds was handed out `max_held` or more pictures
     * before it. The caller's mapping threads finish pictures in any order; with no window the
     * decoder ran ahead of a picture still being mapped by any number of pictures (the caller
     * took it for lost and dropped it when it came, a 4K decode at 16 threads gave 1789 of
     * 1799 frames), and the buffers grew with every picture. A bound on the number held is not
     * enough: one stalled picture holds one buffer while the other threads go on. */
    rt_obuf *held;
    int64_t hseq;
    int max_held;
    int async;
    int stats;
    int debug;
    pthread_t dbg_th;
    int reads; /* rt_hevc_mt_set_reads */
    int full; /* RETINA_HEVC_MT_FULL=1: every wait is for the whole picture (debugging) */
    _Atomic int64_t ns_wait, ns_reuse;
    UWORD8 *sps[16];
    size_t sps_len[16];
} rt_hmt;

/* RETINA_HEVC_MT_DEBUG=1: what each thread waits for, printed when nothing moves for 2 s. */
typedef struct {
    _Atomic(pthread_t) t;
    const char *_Atomic what;
    atomic_int a, b, c;
} rt_dbg;
static rt_dbg dbg[256];
static atomic_int dbg_n;
static __thread int dbg_me = -1;
static int dbg_on = -1;
static void dbg_set(const char *what, int a, int b, int c);
void rt_hevc_dbg(const char *kind, int a, int b, int c) {
    if (dbg_on < 0) {
        const char *e = getenv("RETINA_HEVC_MT_DEBUG");
        dbg_on = e && *e && *e != '0';
    }
    if (dbg_on) dbg_set(kind, a, b, c);
}
static void dbg_set(const char *what, int a, int b, int c) {
    if (dbg_me < 0) {
        int i = atomic_fetch_add(&dbg_n, 1);
        if (i >= 256) return;
        dbg_me = i;
        atomic_store(&dbg[i].t, pthread_self());
    }
    atomic_store(&dbg[dbg_me].what, what);
    atomic_store(&dbg[dbg_me].a, a);
    atomic_store(&dbg[dbg_me].b, b);
    atomic_store(&dbg[dbg_me].c, c);
}

static int64_t rt_now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

/* Zeroed large blocks from mmap (resident only once written). */
static void *zmap(size_t n) {
    void *m = mmap(NULL, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    return m == MAP_FAILED ? NULL : m;
}

static void *rt_alloc(void *ctxt, WORD32 alignment, WORD32 size) {
    void *p = NULL;
    (void)ctxt;
    if (size <= 0 || posix_memalign(&p, alignment < 16 ? 16 : alignment, (size_t)size) != 0) return NULL;
    return p;
}

static void rt_free(void *ctxt, void *buf) {
    (void)ctxt;
    free(buf);
}

static rt_inst *inst_of(codec_t *c) {
    rt_hmt *g = (rt_hmt *)c->pv_rt_mt;
    for (int i = 0; i < g->k; i++)
        if (g->inst[i].c == c) return &g->inst[i];
    return NULL;
}

/* ------------------------------------------------------------------------------------------ */
/* Waits                                                                                       */
/* ------------------------------------------------------------------------------------------ */

static void wake_slots_locked(rt_hmt *g) {
    for (int i = 0; i < RT_SLOTS; i++)
        if (atomic_load(&g->slot[i].waiters) > 0) {
            atomic_store(&g->slot[i].want, INT32_MAX);
            pthread_cond_broadcast(&g->slot[i].cv);
        }
}

static int slot_ready(rt_hmt *g, int id, int32_t s, int32_t need) {
    if (atomic_load(&g->completed) > s) return 1;
    int32_t ss = atomic_load(&g->slot[id].serial);
    if (ss > s) return 1; /* reused already: never hang on it */
    return ss == s && atomic_load(&g->slot[id].rows) >= need;
}

static void wait_slot(rt_hmt *g, int id, int32_t s, int32_t need) {
    if (slot_ready(g, id, s, need)) return;
    int64_t t0 = g->stats ? rt_now() : 0;
    if (g->debug) dbg_set("slot", id, s, need);
    pthread_mutex_lock(&g->mu);
    atomic_fetch_add(&g->slot[id].waiters, 1);
    while (!g->stop) {
        if (need < atomic_load(&g->slot[id].want)) atomic_store(&g->slot[id].want, need);
        if (slot_ready(g, id, s, need)) break;
        pthread_cond_wait(&g->slot[id].cv, &g->mu);
    }
    atomic_fetch_sub(&g->slot[id].waiters, 1);
    pthread_mutex_unlock(&g->mu);
    if (g->debug) dbg_set("run", 0, 0, 0);
    if (t0) atomic_fetch_add(&g->ns_wait, rt_now() - t0);
}

/* Until every AU with a serial <= s is decoded. */
static void wait_completed(rt_hmt *g, int64_t s) {
    if (s < 0 || atomic_load(&g->completed) > s) return;
    int64_t t0 = g->stats ? rt_now() : 0;
    if (g->debug) dbg_set("completed", (int)s, 0, 0);
    pthread_mutex_lock(&g->mu);
    while (atomic_load(&g->completed) <= s && !g->stop) pthread_cond_wait(&g->cv, &g->mu);
    pthread_mutex_unlock(&g->mu);
    if (g->debug) dbg_set("run", 0, 0, 0);
    if (t0) atomic_fetch_add(&g->ns_reuse, rt_now() - t0);
}

static void publish(rt_hmt *g, int id, int32_t rows) {
    if (id < 0 || id >= RT_SLOTS) return;
    atomic_store(&g->slot[id].rows, rows);
    if (atomic_load(&g->slot[id].waiters) > 0 && rows >= atomic_load(&g->slot[id].want)) {
        pthread_mutex_lock(&g->mu);
        atomic_store(&g->slot[id].want, INT32_MAX);
        pthread_cond_broadcast(&g->slot[id].cv);
        pthread_mutex_unlock(&g->mu);
    }
}

/* ------------------------------------------------------------------------------------------ */
/* Hooks called by libhevc                                                                     */
/* ------------------------------------------------------------------------------------------ */

int rt_hevc_mt_extra(struct _codec_t *c) { return c->pv_rt_mt ? ((rt_hmt *)c->pv_rt_mt)->k + 1 : 0; }

void *rt_hevc_mt_shared(struct _codec_t *c, int tag, size_t size) {
    rt_hmt *g = (rt_hmt *)c->pv_rt_mt;
    void *p = NULL;
    if (!g || tag < 0 || tag > 1 || size == 0) return NULL;
    pthread_mutex_lock(&g->mu);
    if (!g->shared[tag]) {
        if ((p = zmap(size)) != NULL) {
            g->shared[tag] = p;
            g->shared_size[tag] = size;
        }
    } else if (g->shared_size[tag] == size) {
        p = g->shared[tag];
    }
    pthread_mutex_unlock(&g->mu);
    return p;
}

void rt_hevc_mt_pic_start(struct _codec_t *c, int pic_id, int mv_id) {
    rt_hmt *g = (rt_hmt *)c->pv_rt_mt;
    rt_inst *in = inst_of(c);
    if (!in || pic_id < 0 || pic_id >= RT_SLOTS) return;
    in->pic_serial[pic_id] = c->i4_rt_serial;
    if (g->debug && c->i4_rt_serial >= 0) {
        int32_t *t = in->trace[c->i4_rt_serial % RT_RING];
        t[0] = pic_id;
        t[1] = mv_id;
        t[2] = c->s_parse.ps_slice_hdr ? c->s_parse.ps_slice_hdr->i4_abs_pic_order_cnt : -1;
    }
    if (c->i4_rt_phantom) return;
    buf_mgr_t *pm = (buf_mgr_t *)c->pv_pic_buf_mgr, *mm = (buf_mgr_t *)c->pv_mv_buf_mgr;
    int64_t f = pm->ai4_rt_free_serial[pic_id];
    if (mv_id >= 0 && mv_id < BUF_MGR_MAX_CNT && mm->ai4_rt_free_serial[mv_id] > f) f = mm->ai4_rt_free_serial[mv_id];
    if (f > (int64_t)c->i4_rt_serial - 1) f = (int64_t)c->i4_rt_serial - 1;
    /* The old content's readers (prediction, collocated MVs, display) are AUs up to f. */
    wait_completed(g, f);
    sps_t *sps = c->s_parse.ps_sps;
    in->cur_id = pic_id;
    in->ctb_log2 = sps->i1_log2_ctb_size;
    in->wd_ctb = sps->i2_pic_wd_in_ctb;
    in->ht_ctb = sps->i2_pic_ht_in_ctb;
    in->pic_ht = sps->i2_pic_height_in_luma_samples;
    int n = in->ht_ctb < RT_MAXROWS ? in->ht_ctb : RT_MAXROWS;
    for (int i = 0; i < n; i++) atomic_store(&in->row_done[i], 0);
    in->frontier = 0;
    atomic_store(&g->slot[pic_id].rows, 0);
    atomic_store(&g->slot[pic_id].serial, c->i4_rt_serial);
}

void rt_hevc_mt_ctb_done(struct _codec_t *c, int ctb_y, int nctb) {
    rt_inst *in = inst_of(c);
    if (!in || ctb_y < 0 || ctb_y >= RT_MAXROWS || ctb_y >= in->ht_ctb) return;
    if (atomic_fetch_add(&in->row_done[ctb_y], nctb) + nctb < in->wd_ctb) return;
    pthread_mutex_lock(&in->row_mu);
    int f = in->frontier;
    while (f < in->ht_ctb && f < RT_MAXROWS && atomic_load(&in->row_done[f]) >= in->wd_ctb) f++;
    int moved = f != in->frontier;
    in->frontier = f;
    pthread_mutex_unlock(&in->row_mu);
    /* The last stage of a CTB works on a region shifted up: SAO by 8 luma rows (8 chroma
     * rows for chroma), left/right padding by 8 luma rows and 16 chroma rows. With rows
     * 0..f-1 done, every luma row above f * ctb - 32 is final in both planes. */
    int32_t rows = (int32_t)(f << in->ctb_log2) - 32;
    if (moved && rows > 0) publish((rt_hmt *)c->pv_rt_mt, in->cur_id, rows);
}

void rt_hevc_mt_pic_done(struct _codec_t *c) {
    rt_inst *in = inst_of(c);
    if (!in) return;
    publish((rt_hmt *)c->pv_rt_mt, in->cur_id, INT32_MAX);
}

void rt_hevc_mt_wait(struct _codec_t *c, int pic_id, int last_row) {
    rt_hmt *g = (rt_hmt *)c->pv_rt_mt;
    rt_inst *in = inst_of(c);
    if (!in || c->i4_rt_phantom || pic_id < 0 || pic_id >= RT_SLOTS) return;
    int32_t s = in->pic_serial[pic_id];
    /* The current picture (a picture displayed by its own AU) or one never filled. */
    if (s < 0 || s >= c->i4_rt_serial) return;
    int32_t need = last_row >= INT32_MAX - 1 ? INT32_MAX : last_row < 0 ? 1 : last_row + 1;
    if (g->full) need = INT32_MAX;
    wait_slot(g, pic_id, s, need);
}

int rt_hevc_mt_last_vcl(struct _codec_t *c) {
    const UWORD8 *d = c->pu1_inp_bitsbuf + c->i4_nal_ofst + c->i4_nal_len;
    WORD32 n = c->i4_bytes_remaining - c->i4_nal_ofst - c->i4_nal_len;
    for (WORD32 i = 0; i + 3 < n; i++) {
        if (d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1) {
            int t = (d[i + 3] >> 1) & 0x3f;
            if (t < 32) return 0;
            i += 2;
        }
    }
    return 1;
}

/* ------------------------------------------------------------------------------------------ */
/* Progress notification for libhevc's own waits                                               */
/* ------------------------------------------------------------------------------------------ */

typedef struct {
    pthread_mutex_t mu;
    pthread_cond_t cv;
    atomic_int waiters;
    atomic_int gen;
} rt_pm;

void rt_hevc_pm_open(struct _codec_t *c) {
    rt_pm *p = calloc(1, sizeof *p);
    if (!p) return;
    pthread_mutex_init(&p->mu, NULL);
    pthread_cond_init(&p->cv, NULL);
    c->pv_rt_pm = p;
}

void rt_hevc_pm_close(struct _codec_t *c) {
    rt_pm *p = c->pv_rt_pm;
    if (!p) return;
    pthread_mutex_destroy(&p->mu);
    pthread_cond_destroy(&p->cv);
    free(p);
    c->pv_rt_pm = NULL;
}

int rt_hevc_pm_gen(struct _codec_t *c) {
    rt_pm *p = c->pv_rt_pm;
    return p ? atomic_load(&p->gen) : 0;
}

static __thread int64_t pm_first, pm_last;

/* RETINA_HEVC_SPIN_US (default 20): how long a wait stays busy before it sleeps. */
static int64_t pm_spin_ns(void) {
    static _Atomic int64_t v = -1;
    int64_t x = atomic_load(&v);
    if (x < 0) {
        const char *e = getenv("RETINA_HEVC_SPIN_US");
        x = (e && *e ? atoll(e) : 20) * 1000;
        atomic_store(&v, x);
    }
    return x;
}

void rt_hevc_pm_wait(struct _codec_t *c, int gen) {
    rt_pm *p = c->pv_rt_pm;
    if (!p) {
        sched_yield();
        return;
    }
    /* Calls more than 200 us apart start a new wait; a wait stays busy for spin_ns first. */
    int64_t now = rt_now();
    if (now - pm_last > 200000) pm_first = now;
    pm_last = now;
    if (now - pm_first < pm_spin_ns()) {
        sched_yield();
        return;
    }
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    t.tv_nsec += 2000000;
    if (t.tv_nsec >= 1000000000) {
        t.tv_sec++;
        t.tv_nsec -= 1000000000;
    }
    pthread_mutex_lock(&p->mu);
    atomic_fetch_add(&p->waiters, 1);
    /* Any update since the caller read `gen` has moved it: then there is no sleep. */
    if (atomic_load(&p->gen) == gen) pthread_cond_timedwait(&p->cv, &p->mu, &t);
    atomic_fetch_sub(&p->waiters, 1);
    pthread_mutex_unlock(&p->mu);
    rt_hevc_dbg("run", 0, 0, 0);
}

void rt_hevc_pm_notify(struct _codec_t *c, int wake) {
    rt_pm *p = c->pv_rt_pm;
    if (!p) return;
    atomic_fetch_add(&p->gen, 1);
    if (!wake || atomic_load(&p->waiters) == 0) return;
    pthread_mutex_lock(&p->mu);
    pthread_cond_broadcast(&p->cv);
    pthread_mutex_unlock(&p->mu);
}

/* ------------------------------------------------------------------------------------------ */
/* Instances                                                                                   */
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
    ihevcd_cxa_api_function(codec, &ip, &op);
}

static int inst_open(rt_inst *in, rt_hmt *g) {
    ihevcd_cxa_create_ip_t cip;
    ihevcd_cxa_create_op_t cop;
    memset(&cip, 0, sizeof cip);
    memset(&cop, 0, sizeof cop);
    cip.s_ivd_create_ip_t.e_cmd = IVD_CMD_CREATE;
    cip.s_ivd_create_ip_t.u4_share_disp_buf = 0;
    cip.s_ivd_create_ip_t.e_output_format = IV_YUV_420P;
    cip.s_ivd_create_ip_t.pf_aligned_alloc = rt_alloc;
    cip.s_ivd_create_ip_t.pf_aligned_free = rt_free;
    cip.s_ivd_create_ip_t.pv_mem_ctxt = NULL;
    cip.s_ivd_create_ip_t.u4_size = sizeof cip;
    cop.s_ivd_create_op_t.u4_size = sizeof cop;
    cip.u4_keep_threads_active = 1;
    cip.u4_enable_yuv_formats = 1 << 1;
    cip.u4_enable_hbd = 1;
    if (ihevcd_cxa_api_function(NULL, &cip, &cop) != IV_SUCCESS || !cop.s_ivd_create_op_t.pv_handle) return -1;
    in->codec = (iv_obj_t *)cop.s_ivd_create_op_t.pv_handle;
    in->codec->pv_fxns = (void *)ihevcd_cxa_api_function;
    in->codec->u4_size = sizeof(iv_obj_t);
    in->c = (codec_t *)in->codec->pv_codec_handle;
    in->c->pv_rt_mt = g;
    in->c->i4_rt_serial = -1;
    for (int i = 0; i < RT_SLOTS; i++) in->pic_serial[i] = -1;
    pthread_mutex_init(&in->row_mu, NULL);

    ihevcd_cxa_ctl_set_processor_ip_t pip;
    ihevcd_cxa_ctl_set_processor_op_t pop;
    memset(&pip, 0, sizeof pip);
    memset(&pop, 0, sizeof pop);
    pip.e_cmd = IVD_CMD_VIDEO_CTL;
    pip.e_sub_cmd = (IVD_CONTROL_API_COMMAND_TYPE_T)IHEVCD_CXA_CMD_CTL_SET_PROCESSOR;
    pip.u4_arch = RT_HEVC_ARCH(g->arch);
    pip.u4_soc = SOC_GENERIC;
    pip.u4_size = sizeof pip;
    pop.u4_size = sizeof pop;
    ihevcd_cxa_api_function(in->codec, &pip, &pop);

    ihevcd_cxa_ctl_set_num_cores_ip_t nip;
    ihevcd_cxa_ctl_set_num_cores_op_t nop;
    memset(&nip, 0, sizeof nip);
    memset(&nop, 0, sizeof nop);
    nip.e_cmd = IVD_CMD_VIDEO_CTL;
    nip.e_sub_cmd = (IVD_CONTROL_API_COMMAND_TYPE_T)IHEVCD_CXA_CMD_CTL_SET_NUM_CORES;
    nip.u4_num_cores = (UWORD32)g->cores;
    nip.u4_size = sizeof nip;
    nop.u4_size = sizeof nop;
    ihevcd_cxa_api_function(in->codec, &nip, &nop);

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
    ihevcd_cxa_api_function(in->codec, &ip, &op);
    for (int i = 0; i < 3; i++) free(in->dummy[i]);
    pthread_mutex_destroy(&in->row_mu);
    in->codec = NULL;
}

static void free_obuf(rt_obuf *b) {
    if (!b) return;
    for (int i = 0; i < 3; i++) free(b->p[i]);
    free(b);
}

static rt_obuf *get_buf(rt_hmt *g) {
    pthread_mutex_lock(&g->mu);
    rt_obuf *b = g->free_bufs;
    if (b) g->free_bufs = b->next;
    uint32_t sz[3] = {g->buf_size[0], g->buf_size[1], g->buf_size[2]};
    pthread_mutex_unlock(&g->mu);
    if (b && (b->size[0] != sz[0] || b->size[1] != sz[1])) {
        free_obuf(b);
        b = NULL;
    }
    if (!b) {
        b = calloc(1, sizeof *b);
        if (!b) return NULL;
        for (int i = 0; i < 3; i++) {
            b->size[i] = sz[i];
            b->p[i] = rt_alloc(NULL, 64, (WORD32)sz[i]);
            if (!b->p[i]) {
                free_obuf(b);
                return NULL;
            }
        }
    }
    b->next = NULL;
    return b;
}

static void put_buf(rt_hmt *g, rt_obuf *b) {
    if (!b) return;
    pthread_mutex_lock(&g->mu);
    b->next = g->free_bufs;
    g->free_bufs = b;
    pthread_mutex_unlock(&g->mu);
}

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
    ihevcd_cxa_api_function(in->codec, &ip, op);
}

static void record(rt_au *au, rt_obuf *b, ivd_video_decode_op_t *op) {
    iv_yuv_buf_t *f = &op->s_disp_frm_buf;
    if (au->nout >= RT_MAXOUT || !f->pv_y_buf || !f->u4_y_wd || !f->u4_y_ht) return;
    rt_out *o = &au->out[au->nout++];
    o->b = b;
    o->pic.y = f->pv_y_buf;
    o->pic.u = f->pv_u_buf;
    o->pic.v = f->pv_v_buf;
    o->pic.w = f->u4_y_wd;
    o->pic.h = f->u4_y_ht;
    o->pic.sy = f->u4_y_strd;
    o->pic.suv = f->u4_u_strd;
    o->pic.ts = op->u4_ts;
    o->pic.depth = f->u4_bit_depth > 8 ? f->u4_bit_depth : 8;
}

static int alloc_dummy(rt_inst *in, uint32_t w, uint32_t h) {
    uint32_t aw = (w + 15) / 16 * 16, ah = (h + 15) / 16 * 16;
    uint32_t sizes[3] = {2 * aw * ah, 2 * aw * ah / 4, 2 * aw * ah / 4};
    for (int i = 0; i < 3; i++) {
        free(in->dummy[i]);
        in->dummy[i] = rt_alloc(NULL, 64, (WORD32)sizes[i]);
        in->dummy_size[i] = sizes[i];
        if (!in->dummy[i]) return -1;
    }
    return 0;
}

/* One call that may output a picture: the owner gives a real buffer and records the output. */
static void out_call(rt_inst *in, rt_au *au, const UWORD8 *data, size_t len, ivd_video_decode_op_t *op) {
    rt_hmt *g = in->g;
    int owner = au->owner == in->idx;
    rt_obuf *b = owner ? get_buf(g) : NULL;
    if (owner && !b) {
        memset(op, 0, sizeof *op);
        return;
    }
    call(in, data, len, au->ts, b ? b->p : in->dummy, b ? b->size : in->dummy_size, op);
    if (b) {
        int before = au->nout;
        if (op->u4_output_present) record(au, b, op);
        if (au->nout == before) put_buf(g, b);
    }
}

static void decode_au(rt_inst *in, rt_au *au) {
    rt_hmt *g = in->g;
    codec_t *c = in->c;
    c->i4_rt_serial = (WORD32)au->serial;
    c->i4_rt_phantom = au->owner != in->idx;
    c->i4_rt_au_pic = 0;
    c->i4_rt_conv = (g->reads & 2) ? 0 : (g->reads & 1) ? 1 : 2;
    ihevc_rt_serial = (WORD32)au->serial;

    if (au->flush) {
        if (!in->header_done) return;
        /* The pictures still to display were decoded by every instance's earlier AUs. */
        wait_completed(g, au->serial - 1);
        ivd_ctl_flush_ip_t fip;
        ivd_ctl_flush_op_t fop;
        memset(&fip, 0, sizeof fip);
        memset(&fop, 0, sizeof fop);
        fip.e_cmd = IVD_CMD_VIDEO_CTL;
        fip.e_sub_cmd = IVD_CMD_CTL_FLUSH;
        fip.u4_size = sizeof fip;
        fop.u4_size = sizeof fop;
        ihevcd_cxa_api_function(in->codec, &fip, &fop);
        for (int n = 0; n < 64; n++) {
            ivd_video_decode_op_t op;
            out_call(in, au, NULL, 0, &op);
            if (!op.u4_output_present) break;
        }
        set_mode(in->codec, IVD_DECODE_FRAME);
        return;
    }

    const UWORD8 *data = au->data;
    size_t len = au->len;
    int calls = 0;
    while (len > 0 && calls++ < 64) {
        ivd_video_decode_op_t op;
        if (!in->header_done) {
            call(in, data, len, au->ts, NULL, NULL, &op);
            if (op.u4_pic_wd && op.u4_pic_ht && op.u4_pic_wd <= 16384 && op.u4_pic_ht <= 16384) {
                if (alloc_dummy(in, op.u4_pic_wd, op.u4_pic_ht) != 0) break;
                pthread_mutex_lock(&g->mu);
                uint32_t aw = (op.u4_pic_wd + 15) / 16 * 16, ah = (op.u4_pic_ht + 15) / 16 * 16;
                g->buf_size[0] = 2 * aw * ah;
                g->buf_size[1] = g->buf_size[2] = 2 * aw * ah / 4;
                pthread_mutex_unlock(&g->mu);
                in->header_done = 1;
                set_mode(in->codec, IVD_DECODE_FRAME);
            }
        } else {
            out_call(in, au, data, len, &op);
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
    rt_hmt *g = in->g;
    if (g->debug > 2) {
        char name[512];
        const char *dir = getenv("RETINA_HEVC_MT_LOGDIR");
        snprintf(name, sizeof name, "%s/rt_hevc_mt_%d.log", dir ? dir : ".", in->idx);
        ihevc_rt_log = fopen(name, "w");
    }
    for (;;) {
        pthread_mutex_lock(&g->mu);
        while (!g->stop && in->next >= g->submitted) pthread_cond_wait(&g->cv_work, &g->mu);
        if (g->stop) {
            pthread_mutex_unlock(&g->mu);
            break;
        }
        rt_au *au = &g->ring[in->next % RT_RING];
        pthread_mutex_unlock(&g->mu);

        if (g->debug) dbg_set(au->owner == in->idx ? "decode-own" : "decode-phantom", in->idx, (int)au->serial, 0);
        if (g->debug) {
            int32_t *t = in->trace[au->serial % RT_RING];
            t[0] = t[1] = t[2] = -1;
        }
        decode_au(in, au);
        if (g->debug) {
            int32_t *t = in->trace[au->serial % RT_RING];
            t[3] = (int32_t)in->c->u4_pic_cnt;
            t[4] = in->c->ps_disp_buf ? in->c->i4_disp_buf_id : -1;
            /* The last instance to finish this AU compares (pending is decremented after). */
            if (atomic_load(&au->pending) == 1) {
                for (int i = 1; i < g->k; i++) {
                    int32_t *a = g->inst[0].trace[au->serial % RT_RING], *b = g->inst[i].trace[au->serial % RT_RING];
                    if (memcmp(a, b, sizeof(int32_t) * 5) != 0)
                        fprintf(stderr, "rt_hevc_mt: AU %lld differs: inst 0 (%d %d %d %d %d) inst %d (%d %d %d %d %d) owner %d\n", (long long)au->serial,
                                a[0], a[1], a[2], a[3], a[4], i, b[0], b[1], b[2], b[3], b[4], au->owner);
                }
            }
        }
        if (g->debug) dbg_set("inst-idle", in->idx, (int)au->serial, 0);
        if (ihevc_rt_log) fprintf((FILE *)ihevc_rt_log, "%lld end disp %d cnt %u\n", (long long)au->serial, in->c->ps_disp_buf ? in->c->i4_disp_buf_id : -1, in->c->u4_pic_cnt);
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
    if (ihevc_rt_log) fclose((FILE *)ihevc_rt_log);
    return NULL;
}

static void *watchdog(void *arg) {
    rt_hmt *g = arg;
    int64_t last = -1, since = rt_now();
    int printed = 0;
    while (!g->stop) {
        struct timespec ts = {0, 200000000};
        nanosleep(&ts, NULL);
        int64_t c = atomic_load(&g->completed);
        if (g->debug > 1) fprintf(stderr, "rt_hevc_mt: submitted %lld completed %lld emitted %lld\n", (long long)g->submitted, (long long)c, (long long)g->emitted);
        if (c != last) {
            last = c;
            since = rt_now();
            printed = 0;
            continue;
        }
        if (printed || rt_now() - since < 2000000000) continue;
        printed = 1;
        fprintf(stderr, "rt_hevc_mt stall: submitted %lld completed %lld emitted %lld\n", (long long)g->submitted, (long long)c,
                (long long)g->emitted);
        for (int i = 0; i < g->k; i++)
            fprintf(stderr, "  inst %d next %lld serial %d phantom %d\n", i, (long long)g->inst[i].next, g->inst[i].c->i4_rt_serial,
                    g->inst[i].c->i4_rt_phantom);
        for (int i = 0; i < RT_SLOTS; i++)
            if (atomic_load(&g->slot[i].waiters))
                fprintf(stderr, "  slot %d serial %d rows %d waiters %d\n", i, atomic_load(&g->slot[i].serial), atomic_load(&g->slot[i].rows),
                        atomic_load(&g->slot[i].waiters));
        int n = atomic_load(&dbg_n);
        for (int i = 0; i < n && i < 256; i++) {
            const char *w = atomic_load(&dbg[i].what);
            if (w && strcmp(w, "run") != 0) fprintf(stderr, "  thread %d %s %d %d %d\n", i, w, atomic_load(&dbg[i].a), atomic_load(&dbg[i].b), atomic_load(&dbg[i].c));
        }
    }
    return NULL;
}

static void group_close(rt_hmt *g) {
    if (!g) return;
    if (g->stats)
        fprintf(stderr, "rt_hevc_mt k=%d cores=%d: waits %.3f s, reuse %.3f s\n", g->k, g->cores, atomic_load(&g->ns_wait) / 1e9,
                atomic_load(&g->ns_reuse) / 1e9);
    pthread_mutex_lock(&g->mu);
    g->stop = 1;
    pthread_cond_broadcast(&g->cv_work);
    pthread_cond_broadcast(&g->cv);
    wake_slots_locked(g);
    pthread_mutex_unlock(&g->mu);
    for (int i = 0; i < g->k; i++)
        if (g->inst[i].started) pthread_join(g->inst[i].th, NULL);
    if (g->debug) pthread_join(g->dbg_th, NULL);
    for (int i = 0; i < g->k; i++) inst_close(&g->inst[i]);
    for (int i = 0; i < RT_RING; i++) {
        rt_au *au = &g->ring[i];
        free(au->data);
        for (int j = 0; j < au->nout; j++) free_obuf(au->out[j].b);
    }
    while (g->free_bufs) {
        rt_obuf *b = g->free_bufs;
        g->free_bufs = b->next;
        free_obuf(b);
    }
    while (g->held) {
        rt_obuf *b = g->held;
        g->held = b->next;
        free_obuf(b);
    }
    for (int t = 0; t < 2; t++)
        if (g->shared[t]) munmap(g->shared[t], g->shared_size[t]);
    for (int i = 0; i < 16; i++) free(g->sps[i]);
    pthread_mutex_destroy(&g->mu);
    pthread_cond_destroy(&g->cv);
    pthread_cond_destroy(&g->cv_work);
    for (int i = 0; i < RT_SLOTS; i++) pthread_cond_destroy(&g->slot[i].cv);
    free(g->inst);
    free(g);
}

static rt_hmt *group_open(int k, int cores, int arch) {
    rt_hmt *g = calloc(1, sizeof *g);
    if (!g) return NULL;
    g->k = k;
    g->cores = cores;
    g->arch = arch;
    g->window = k + 2;
    g->reads = 3;
    {
        const char *e = getenv("RETINA_MT_STATS");
        g->stats = e && *e && *e != '0';
        e = getenv("RETINA_HEVC_MT_DEBUG");
        g->debug = e && *e ? atoi(e) : 0;
        e = getenv("RETINA_HEVC_MT_FULL");
        g->full = e && *e == '1';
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
    if (g->debug && pthread_create(&g->dbg_th, NULL, watchdog, g) != 0) g->debug = 0;
    return g;
}

/* ------------------------------------------------------------------------------------------ */
/* Caller side                                                                                 */
/* ------------------------------------------------------------------------------------------ */

static void emit_ready(rt_hmt *g, rt_cb cb, void *ctx) {
    for (;;) {
        pthread_mutex_lock(&g->mu);
        int64_t e = g->emitted;
        int ok = e < g->submitted && atomic_load(&g->completed) > e;
        pthread_mutex_unlock(&g->mu);
        if (!ok) return;
        rt_au *au = &g->ring[e % RT_RING];
        for (int i = 0; i < au->nout; i++) {
            rt_out *o = &au->out[i];
            if (g->async && cb) {
                /* The caller gives the buffer back with rt_hevc_mt_release. */
                pthread_mutex_lock(&g->mu);
                while (g->max_held > 0 && !g->stop) {
                    int64_t oldest = g->hseq;
                    for (rt_obuf *b = g->held; b; b = b->next)
                        if (b->seq < oldest) oldest = b->seq;
                    if (g->hseq - oldest < g->max_held) break;
                    pthread_cond_wait(&g->cv, &g->mu);
                }
                o->b->seq = g->hseq++;
                o->b->next = g->held;
                g->held = o->b;
                pthread_mutex_unlock(&g->mu);
                cb(ctx, &o->pic);
            } else {
                if (cb) cb(ctx, &o->pic);
                put_buf(g, o->b);
            }
            o->b = NULL;
        }
        au->nout = 0;
        pthread_mutex_lock(&g->mu);
        g->emitted = e + 1;
        pthread_cond_broadcast(&g->cv);
        pthread_mutex_unlock(&g->mu);
    }
}

static int submit(rt_hmt *g, const UWORD8 *data, size_t len, uint32_t ts, int flush, rt_cb cb, void *ctx) {
    for (;;) {
        emit_ready(g, cb, ctx);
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
        pthread_cond_wait(&g->cv, &g->mu);
        pthread_mutex_unlock(&g->mu);
    }
    int64_t s = g->submitted;
    rt_au *au = &g->ring[s % RT_RING];
    free(au->data);
    memset(au, 0, sizeof *au);
    au->serial = s;
    au->ts = ts;
    au->flush = flush;
    au->owner = flush ? 0 : (int)(s % g->k);
    if (!flush) {
        au->data = malloc(len + 16);
        if (!au->data) return -1;
        memcpy(au->data, data, len);
        memset(au->data + len, 0, 16);
        au->len = len;
    }
    atomic_store(&au->pending, g->k);
    pthread_mutex_lock(&g->mu);
    g->submitted = s + 1;
    pthread_cond_broadcast(&g->cv_work);
    pthread_mutex_unlock(&g->mu);
    return 0;
}

static void drain(rt_hmt *g, rt_cb cb, void *ctx) {
    for (;;) {
        emit_ready(g, cb, ctx);
        pthread_mutex_lock(&g->mu);
        int left = g->emitted < g->submitted && !g->stop;
        if (left && atomic_load(&g->completed) <= g->emitted) pthread_cond_wait(&g->cv, &g->mu);
        pthread_mutex_unlock(&g->mu);
        if (!left) return;
    }
}

/* Every caller-held buffer back (sizes change, the group closes). */
static void wait_held(rt_hmt *g) {
    pthread_mutex_lock(&g->mu);
    while (g->held) pthread_cond_wait(&g->cv, &g->mu);
    pthread_mutex_unlock(&g->mu);
}

typedef struct {
    rt_hmt *g;
    int k, cores, arch, async;
} rt_hevc_mt;

void *rt_hevc_mt_open(int k, int cores, int arch) {
    rt_hevc_mt *h = calloc(1, sizeof *h);
    if (!h) return NULL;
    h->k = k < 1 ? 1 : k > 16 ? 16 : k;
    h->cores = cores < 3 ? 3 : cores > 8 ? 8 : cores;
    h->arch = arch;
    h->g = group_open(h->k, h->cores, arch);
    if (!h->g) {
        free(h);
        return NULL;
    }
    return h;
}

static void group_end(rt_hevc_mt *h, rt_cb cb, void *ctx) {
    if (!h->g) return;
    if (h->g->debug) fprintf(stderr, "rt_hevc_mt: group end (submitted %lld)\n", (long long)h->g->submitted);
    submit(h->g, NULL, 0, 0, 1, cb, ctx);
    drain(h->g, cb, ctx);
    if (h->g->debug) fprintf(stderr, "rt_hevc_mt: drained, waiting for held buffers\n");
    wait_held(h->g);
    if (h->g->debug) fprintf(stderr, "rt_hevc_mt: closing\n");
    group_close(h->g);
    h->g = NULL;
}

/* Next NAL unit in Annex B data. */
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

/* Keep `nal` (n bytes) as the group's current SPS. */
static void keep_sps(rt_hmt *g, const UWORD8 *nal, size_t n) {
    free(g->sps[0]);
    g->sps[0] = malloc(n);
    g->sps_len[0] = g->sps[0] ? n : 0;
    if (g->sps[0]) memcpy(g->sps[0], nal, n);
}

int rt_hevc_mt_decode(void *hv, const uint8_t *data, size_t len, uint32_t ts, rt_cb cb, void *ctx) {
    rt_hevc_mt *h = hv;
    if (!h->g) return -1;
    /* A sequence parameter set that differs from the current one ends the group: returns 2
     * after handing out every picture (the caller goes on with a plain decoder). The last SPS
     * of the access unit counts (a range's first AU may carry the configuration's SPS first). */
    size_t pos = 0, n, last_n = 0;
    const UWORD8 *nal, *last = NULL;
    while (next_nal(data, len, &pos, &nal, &n)) {
        if (n >= 3 && ((nal[0] >> 1) & 0x3f) == 33) {
            last = nal;
            last_n = n;
        }
    }
    if (last) {
        rt_hmt *g = h->g;
        if (g->sps[0] && (g->sps_len[0] != last_n || memcmp(g->sps[0], last, last_n) != 0)) {
            /* Everything decoded so far is handed out; the caller takes over (2). */
            group_end(h, cb, ctx);
            return 2;
        }
        if (!h->g->sps[0]) keep_sps(h->g, last, last_n);
    }
    return submit(h->g, data, len, ts, 0, cb, ctx);
}

void rt_hevc_mt_flush(void *hv, rt_cb cb, void *ctx) {
    rt_hevc_mt *h = hv;
    if (!h->g) return;
    submit(h->g, NULL, 0, 0, 1, cb, ctx);
    drain(h->g, cb, ctx);
}

void rt_hevc_mt_release(void *hv, const uint8_t *y) {
    rt_hevc_mt *h = hv;
    rt_hmt *g = h->g;
    if (!g) return;
    pthread_mutex_lock(&g->mu);
    for (rt_obuf **pp = &g->held; *pp; pp = &(*pp)->next) {
        rt_obuf *b = *pp;
        if (y >= b->p[0] && y < b->p[0] + b->size[0]) {
            *pp = b->next;
            b->next = g->free_bufs;
            g->free_bufs = b;
            pthread_cond_broadcast(&g->cv);
            break;
        }
    }
    pthread_mutex_unlock(&g->mu);
}

/* What the caller reads of the pictures (bit 0 luma, bit 1 chroma): libhevc then converts
 * only that (instances pick it up at their next AU). */
void rt_hevc_codec_set_reads(void *codec, int reads) {
    codec_t *c = (codec_t *)((iv_obj_t *)codec)->pv_codec_handle;
    c->i4_rt_conv = (reads & 2) ? 0 : (reads & 1) ? 1 : 2;
}

void rt_hevc_mt_set_reads(void *hv, int reads) {
    rt_hevc_mt *h = hv;
    if (h->g) h->g->reads = reads;
}

/* Whether pictures handed out stay with the caller until rt_hevc_mt_release, and the window
 * (`nsets`, at least 1): a picture is handed out only while every picture the caller holds
 * came out fewer than `nsets` pictures before it (the caller switches when none is held). */
void rt_hevc_mt_set_async(void *hv, int nsets, int async) {
    rt_hevc_mt *h = hv;
    if (!h->g) return;
    pthread_mutex_lock(&h->g->mu);
    h->g->async = async;
    h->g->max_held = nsets < 1 ? 1 : nsets;
    pthread_cond_broadcast(&h->g->cv);
    pthread_mutex_unlock(&h->g->mu);
}

void rt_hevc_mt_close(void *hv) {
    rt_hevc_mt *h = hv;
    if (!h) return;
    if (h->g) {
        wait_held(h->g);
        group_close(h->g);
    }
    free(h);
}
