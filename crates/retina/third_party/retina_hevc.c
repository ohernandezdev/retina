/* Retina's thin wrapper over libhevc's HEVC decoder (Apache-2.0, ./libhevc): one call per
 * access unit (Annex B), pictures handed out in display order through a callback, with the
 * timestamp given with their access unit. Part of Retina (MIT). */
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "ihevc_typedefs.h"
#include "iv.h"
#include "ivd.h"
#include "ihevcd_cxa.h"

#include "retina_ittiam.h"

#define ALIGN_UP(x, a) (((x) + (a) - 1) / (a) * (a))

#define RT_SETS 8

void *rt_hevc_mt_open(int k, int cores, int arch);
int rt_hevc_mt_decode(void *h, const uint8_t *data, size_t len, uint32_t ts, rt_cb cb, void *ctx);
void rt_hevc_mt_flush(void *h, rt_cb cb, void *ctx);
void rt_hevc_mt_release(void *h, const uint8_t *y);
void rt_hevc_mt_set_async(void *h, int nsets, int async);
void rt_hevc_mt_close(void *h);
void rt_hevc_mt_set_reads(void *h, int reads);
void rt_hevc_codec_set_reads(void *codec, int reads);

typedef struct {
    /* Frame threads (retina_hevc_mt.c): every call goes there. */
    void *mt;
    /* For a switch to the plain decoder (a new SPS mid-stream): its settings so far. */
    int cores, arch, want_nsets, want_async, reads;
    iv_obj_t *codec;
    uint32_t w, h;
    /* Output buffer sets. With `async`, a picture handed out stays in its set until the
     * caller releases it (rt_hevc_release), so it can be read on other threads while the
     * decoder writes the next pictures into the other sets. */
    UWORD8 *buf[RT_SETS][3];
    uint32_t size[3];
    int nsets, async, cur;
    int busy[RT_SETS];
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int header_done;
} rt_hevc;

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

static void set_mode(rt_hevc *d, IVD_VIDEO_DECODE_MODE_T mode) {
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
    ihevcd_cxa_api_function(d->codec, &ip, &op);
}

/* Until no set is held by the caller (sizes change, the decoder closes). */
static void wait_sets(rt_hevc *d) {
    pthread_mutex_lock(&d->mu);
    for (;;) {
        int any = 0;
        for (int k = 0; k < RT_SETS; k++) any |= d->busy[k];
        if (!any) break;
        pthread_cond_wait(&d->cv, &d->mu);
    }
    pthread_mutex_unlock(&d->mu);
}

static void free_bufs(rt_hevc *d) {
    wait_sets(d);
    for (int k = 0; k < RT_SETS; k++)
        for (int i = 0; i < 3; i++) {
            free(d->buf[k][i]);
            d->buf[k][i] = NULL;
        }
    for (int i = 0; i < 3; i++) d->size[i] = 0;
}

static int alloc_bufs(rt_hevc *d, uint32_t w, uint32_t h) {
    free_bufs(d);
    uint32_t aw = ALIGN_UP(w, 16), ah = ALIGN_UP(h, 16);
    uint32_t sizes[3] = {2 * aw * ah, 2 * aw * ah / 4, 2 * aw * ah / 4};
    for (int k = 0; k < d->nsets; k++)
        for (int i = 0; i < 3; i++) {
            d->buf[k][i] = rt_alloc(NULL, 64, (WORD32)sizes[i]);
            if (!d->buf[k][i]) return -1;
        }
    for (int i = 0; i < 3; i++) d->size[i] = sizes[i];
    d->w = w;
    d->h = h;
    return 0;
}

static int plain_init(rt_hevc *d, int cores, int arch);

void *rt_hevc_open(int cores, int arch) {
    rt_hevc *d = calloc(1, sizeof *d);
    if (!d) return NULL;
    d->cores = cores;
    d->arch = arch;
    d->want_nsets = 1;
    d->reads = 3;
    {
        /* Frame threads: K instances in lockstep, each with its own workers (at least 3, so
         * motion vectors are derived on the workers). RETINA_HEVC_MT=K overrides (1: off).
         * From 12 threads, more pictures in flight with 3 workers each: a 60 s 4K decode at 16
         * threads took 1.52x FFmpeg's time with 2 instances of 8 (the old rule), 1.23x with
         * 4 of 4 and 1.16x with 6 of 3 (medians of 6 interleaved runs; 8 to 16 instances of 3
         * were no faster). */
        const char *e = getenv("RETINA_HEVC_MT");
        int k = e && *e ? atoi(e) : (cores >= 12 ? cores * 3 / 8 : cores >= 6 ? 2 : 1);
        if (k > 1) {
            int per = (cores + k - 1) / k;
            const char *ec = getenv("RETINA_HEVC_MT_CORES");
            if (ec && *ec) per = atoi(ec);
            d->mt = rt_hevc_mt_open(k, per < 3 ? 3 : per, arch);
            if (d->mt) return d;
        }
    }
    if (plain_init(d, cores, arch) != 0) {
        free(d);
        return NULL;
    }
    return d;
}

/* One libhevc decoder with `cores` threads (its own workers). */
static int plain_init(rt_hevc *d, int cores, int arch) {
    d->nsets = 1;
    pthread_mutex_init(&d->mu, NULL);
    pthread_cond_init(&d->cv, NULL);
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
    cip.u4_enable_yuv_formats = 1 << 1; /* 4:2:0 only (CHROMA_FMT_IDC_YUV420) */
    cip.u4_enable_hbd = 1; /* 10-bit streams out as 16-bit samples */
    if (ihevcd_cxa_api_function(NULL, &cip, &cop) != IV_SUCCESS || !cop.s_ivd_create_op_t.pv_handle) return -1;
    d->codec = (iv_obj_t *)cop.s_ivd_create_op_t.pv_handle;
    d->codec->pv_fxns = (void *)ihevcd_cxa_api_function;
    d->codec->u4_size = sizeof(iv_obj_t);

    ihevcd_cxa_ctl_set_processor_ip_t pip;
    ihevcd_cxa_ctl_set_processor_op_t pop;
    memset(&pip, 0, sizeof pip);
    memset(&pop, 0, sizeof pop);
    pip.e_cmd = IVD_CMD_VIDEO_CTL;
    pip.e_sub_cmd = (IVD_CONTROL_API_COMMAND_TYPE_T)IHEVCD_CXA_CMD_CTL_SET_PROCESSOR;
    pip.u4_arch = RT_HEVC_ARCH(arch);
    pip.u4_soc = SOC_GENERIC;
    pip.u4_size = sizeof pip;
    pop.u4_size = sizeof pop;
    ihevcd_cxa_api_function(d->codec, &pip, &pop);

    ihevcd_cxa_ctl_set_num_cores_ip_t nip;
    ihevcd_cxa_ctl_set_num_cores_op_t nop;
    memset(&nip, 0, sizeof nip);
    memset(&nop, 0, sizeof nop);
    nip.e_cmd = IVD_CMD_VIDEO_CTL;
    nip.e_sub_cmd = (IVD_CONTROL_API_COMMAND_TYPE_T)IHEVCD_CXA_CMD_CTL_SET_NUM_CORES;
    nip.u4_num_cores = cores < 1 ? 1 : cores > 8 ? 8 : (UWORD32)cores;
    nip.u4_size = sizeof nip;
    nop.u4_size = sizeof nop;
    ihevcd_cxa_api_function(d->codec, &nip, &nop);

    set_mode(d, IVD_DECODE_HEADER);
    return 0;
}

/* A free output set for the next decoder call (waits for the caller to release one). */
static int acquire(rt_hevc *d) {
    pthread_mutex_lock(&d->mu);
    int k;
    for (;;) {
        for (k = 0; k < d->nsets; k++) {
            int j = (d->cur + k) % d->nsets;
            if (!d->busy[j]) {
                k = j;
                goto found;
            }
        }
        pthread_cond_wait(&d->cv, &d->mu);
    }
found:
    d->busy[k] = 1;
    d->cur = (k + 1) % d->nsets;
    pthread_mutex_unlock(&d->mu);
    return k;
}

static void release(rt_hevc *d, int k) {
    pthread_mutex_lock(&d->mu);
    d->busy[k] = 0;
    pthread_cond_broadcast(&d->cv);
    pthread_mutex_unlock(&d->mu);
}

/* With `async` set, the caller gives each picture's set back with this (its luma pointer). */
void rt_hevc_release(void *h, const uint8_t *y) {
    rt_hevc *d = h;
    if (d->mt) {
        rt_hevc_mt_release(d->mt, y);
        return;
    }
    for (int k = 0; k < RT_SETS; k++)
        if (d->buf[k][0] && y >= d->buf[k][0] && y < d->buf[k][0] + d->size[0]) {
            release(d, k);
            return;
        }
}

/* How many output sets (1..8, more let pictures be read on other threads) and whether the
 * caller releases each picture itself. Call before decoding (or after a flush). */
void rt_hevc_set_async(void *h, int nsets, int async) {
    rt_hevc *d = h;
    d->want_nsets = nsets;
    d->want_async = async;
    if (d->mt) {
        rt_hevc_mt_set_async(d->mt, nsets, async);
        return;
    }
    if (nsets < 1) nsets = 1;
    if (nsets > RT_SETS) nsets = RT_SETS;
    wait_sets(d);
    d->async = async;
    if (nsets != d->nsets) {
        d->nsets = nsets;
        if (d->header_done && alloc_bufs(d, d->w, d->h) != 0) d->nsets = 1, alloc_bufs(d, d->w, d->h);
    }
}

static void set_out(rt_hevc *d, ivd_video_decode_ip_t *ip, int k) {
    ip->s_out_buffer.u4_num_bufs = 3;
    for (int i = 0; i < 3; i++) {
        ip->s_out_buffer.pu1_bufs[i] = d->buf[k][i];
        ip->s_out_buffer.u4_min_out_buf_size[i] = d->size[i];
    }
}

/* Hands the picture out; returns whether its set now belongs to the caller. */
static int emit(rt_hevc *d, ivd_video_decode_op_t *op, rt_cb cb, void *ctx) {
    if (!op->u4_output_present) return 0;
    iv_yuv_buf_t *b = &op->s_disp_frm_buf;
    if (!b->pv_y_buf || !b->u4_y_wd || !b->u4_y_ht) return 0;
    rt_pic p;
    p.y = b->pv_y_buf;
    p.u = b->pv_u_buf;
    p.v = b->pv_v_buf;
    p.w = b->u4_y_wd;
    p.h = b->u4_y_ht;
    p.sy = b->u4_y_strd;
    p.suv = b->u4_u_strd;
    p.ts = op->u4_ts;
    p.depth = b->u4_bit_depth > 8 ? b->u4_bit_depth : 8;
    cb(ctx, &p);
    return d->async;
}

/* Decode one access unit. Returns 0, or -1 when the decoder could not take it at all. */
int rt_hevc_decode(void *h, const uint8_t *data, size_t len, uint32_t ts, rt_cb cb, void *ctx) {
    rt_hevc *d = h;
    if (d->mt) {
        int r = rt_hevc_mt_decode(d->mt, data, len, ts, cb, ctx);
        if (r != 2) return r;
        /* A new SPS mid-stream: the frame threads are done (their pictures handed out); a
         * plain decoder takes the rest of the stream, as without frame threads. */
        rt_hevc_mt_close(d->mt);
        d->mt = NULL;
        if (plain_init(d, d->cores, d->arch) != 0) return -1;
        d->nsets = d->want_nsets < 1 ? 1 : d->want_nsets > RT_SETS ? RT_SETS : d->want_nsets;
        d->async = d->want_async;
        if (d->reads != 3) rt_hevc_codec_set_reads(d->codec, d->reads);
    }
    int calls = 0;
    while (len > 0 && calls++ < 64) {
        ivd_video_decode_ip_t ip;
        ivd_video_decode_op_t op;
        memset(&ip, 0, sizeof ip);
        memset(&op, 0, sizeof op);
        ip.e_cmd = IVD_CMD_VIDEO_DECODE;
        ip.u4_ts = ts;
        ip.pv_stream_buffer = (void *)data;
        ip.u4_num_Bytes = (UWORD32)len;
        ip.u4_size = sizeof ip;
        op.u4_size = sizeof op;
        int k = -1;
        if (d->header_done) set_out(d, &ip, k = acquire(d));
        ihevcd_cxa_api_function(d->codec, &ip, &op);
        int kept = 0;
        if (!d->header_done) {
            if (op.u4_pic_wd && op.u4_pic_ht && op.u4_pic_wd <= 16384 && op.u4_pic_ht <= 16384) {
                if (alloc_bufs(d, op.u4_pic_wd, op.u4_pic_ht) != 0) return -1;
                d->header_done = 1;
                set_mode(d, IVD_DECODE_FRAME);
            }
        } else if ((op.u4_error_code & 0xFF) == IVD_RES_CHANGED) {
            /* A new size: flush what is pending, then read the headers again. */
            if (k >= 0) release(d, k);
            k = -1;
            rt_hevc_flush(h, cb, ctx);
            ivd_ctl_reset_ip_t rip;
            ivd_ctl_reset_op_t rop;
            memset(&rip, 0, sizeof rip);
            memset(&rop, 0, sizeof rop);
            rip.e_cmd = IVD_CMD_VIDEO_CTL;
            rip.e_sub_cmd = IVD_CMD_CTL_RESET;
            rip.u4_size = sizeof rip;
            rop.u4_size = sizeof rop;
            ihevcd_cxa_api_function(d->codec, &rip, &rop);
            d->header_done = 0;
            set_mode(d, IVD_DECODE_HEADER);
            continue;
        } else {
            kept = emit(d, &op, cb, ctx);
        }
        if (k >= 0 && !kept) release(d, k);
        size_t used = op.u4_num_bytes_consumed;
        if (used == 0) break;
        if (used > len) used = len;
        data += used;
        len -= used;
    }
    return 0;
}

/* Hand out every picture still held for display order. */
void rt_hevc_flush(void *h, rt_cb cb, void *ctx) {
    rt_hevc *d = h;
    if (d->mt) {
        rt_hevc_mt_flush(d->mt, cb, ctx);
        return;
    }
    if (!d->header_done) return;
    ivd_ctl_flush_ip_t fip;
    ivd_ctl_flush_op_t fop;
    memset(&fip, 0, sizeof fip);
    memset(&fop, 0, sizeof fop);
    fip.e_cmd = IVD_CMD_VIDEO_CTL;
    fip.e_sub_cmd = IVD_CMD_CTL_FLUSH;
    fip.u4_size = sizeof fip;
    fop.u4_size = sizeof fop;
    ihevcd_cxa_api_function(d->codec, &fip, &fop);
    for (int n = 0; n < 64; n++) {
        ivd_video_decode_ip_t ip;
        ivd_video_decode_op_t op;
        memset(&ip, 0, sizeof ip);
        memset(&op, 0, sizeof op);
        ip.e_cmd = IVD_CMD_VIDEO_DECODE;
        ip.pv_stream_buffer = NULL;
        ip.u4_num_Bytes = 0;
        ip.u4_size = sizeof ip;
        op.u4_size = sizeof op;
        int k = acquire(d);
        set_out(d, &ip, k);
        ihevcd_cxa_api_function(d->codec, &ip, &op);
        int kept = op.u4_output_present ? emit(d, &op, cb, ctx) : 0;
        if (!kept) release(d, k);
        if (!op.u4_output_present) break;
    }
    set_mode(d, IVD_DECODE_FRAME);
}

/* What the caller reads of the pictures handed out (bit 0 luma, bit 1 chroma; 3 by default):
 * the planes it does not read are not converted. Call between ranges. */
void rt_hevc_set_reads(void *h, int reads) {
    rt_hevc *d = h;
    d->reads = reads;
    if (d->mt)
        rt_hevc_mt_set_reads(d->mt, reads);
    else if (d->codec)
        rt_hevc_codec_set_reads(d->codec, reads);
}

void rt_hevc_close(void *h) {
    rt_hevc *d = h;
    if (!d) return;
    if (d->mt) {
        rt_hevc_mt_close(d->mt);
        free(d);
        return;
    }
    ivd_delete_ip_t ip;
    ivd_delete_op_t op;
    memset(&ip, 0, sizeof ip);
    memset(&op, 0, sizeof op);
    ip.e_cmd = IVD_CMD_DELETE;
    ip.u4_size = sizeof ip;
    op.u4_size = sizeof op;
    ihevcd_cxa_api_function(d->codec, &ip, &op);
    free_bufs(d);
    pthread_mutex_destroy(&d->mu);
    pthread_cond_destroy(&d->cv);
    free(d);
}
