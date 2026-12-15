/* Retina's thin wrapper over libavc's H.264 decoder (Apache-2.0, ./libavc): one call per
 * access unit (Annex B), pictures handed out in display order through a callback, with the
 * timestamp given with their access unit. Part of Retina (MIT). */
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "ih264_typedefs.h"
#include "iv.h"
#include "ivd.h"
#include "ih264d.h"
#include "ih264_defs.h"
#include "ih264_size_defs.h"
#include "ih264_error.h"
#include "ih264_trans_quant_itrans_iquant.h"
#include "ih264_inter_pred_filters.h"
#include "ih264_weighted_pred.h"
#include "ih264d_structs.h"
#include "ih264_deblk_edge_filters.h"

#include "retina_ittiam.h"
#include "retina_avc_mt.h"
#include "retina_avc_simd.h"

#define ALIGN_UP(x, a) (((x) + (a) - 1) / (a) * (a))

typedef struct {
    iv_obj_t *codec;
    uint32_t w, h;
    UWORD8 *buf[3];
    uint32_t size[3];
    int header_done;
} rt_avc;

static void *rt_alloc(void *ctxt, WORD32 alignment, WORD32 size) {
    void *p = NULL;
    (void)ctxt;
    if (size <= 0 || posix_memalign(&p, alignment < 16 ? 16 : alignment, (size_t)size) != 0) return NULL;
    return p;
}


static void set_mode(rt_avc *d, IVD_VIDEO_DECODE_MODE_T mode) {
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
    ih264d_api_function(d->codec, &ip, &op);
}

static void free_bufs(rt_avc *d) {
    for (int i = 0; i < 3; i++) {
        free(d->buf[i]);
        d->buf[i] = NULL;
        d->size[i] = 0;
    }
}

static int alloc_bufs(rt_avc *d, uint32_t w, uint32_t h) {
    free_bufs(d);
    uint32_t aw = ALIGN_UP(w, 16), ah = ALIGN_UP(h, 16);
    uint32_t sizes[3] = {aw * ah, aw * ah / 4, aw * ah / 4};
    for (int i = 0; i < 3; i++) {
        d->buf[i] = rt_alloc(NULL, 64, (WORD32)sizes[i]);
        if (!d->buf[i]) return -1;
        d->size[i] = sizes[i];
    }
    d->w = w;
    d->h = h;
    return 0;
}

void *rt_avc_open(int cores, int arch) {
    rt_avc *d = calloc(1, sizeof *d);
    if (!d) return NULL;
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
    if (ih264d_api_function(NULL, &cip, &cop) != IV_SUCCESS || !cop.s_ivd_create_op_t.pv_handle) {
        free(d);
        return NULL;
    }
    d->codec = (iv_obj_t *)cop.s_ivd_create_op_t.pv_handle;
    d->codec->pv_fxns = (void *)ih264d_api_function;
    d->codec->u4_size = sizeof(iv_obj_t);

    ih264d_ctl_set_processor_ip_t pip;
    ih264d_ctl_set_processor_op_t pop;
    memset(&pip, 0, sizeof pip);
    memset(&pop, 0, sizeof pop);
    pip.e_cmd = IVD_CMD_VIDEO_CTL;
    pip.e_sub_cmd = (IVD_CONTROL_API_COMMAND_TYPE_T)IH264D_CMD_CTL_SET_PROCESSOR;
    pip.u4_arch = RT_AVC_ARCH(arch);
    pip.u4_soc = SOC_GENERIC;
    pip.u4_size = sizeof pip;
    pop.u4_size = sizeof pop;
    ih264d_api_function(d->codec, &pip, &pop);

    ih264d_ctl_set_num_cores_ip_t nip;
    ih264d_ctl_set_num_cores_op_t nop;
    memset(&nip, 0, sizeof nip);
    memset(&nop, 0, sizeof nop);
    nip.e_cmd = IVD_CMD_VIDEO_CTL;
    nip.e_sub_cmd = (IVD_CONTROL_API_COMMAND_TYPE_T)IH264D_CMD_CTL_SET_NUM_CORES;
    nip.u4_num_cores = cores < 1 ? 1 : cores > 4 ? 4 : (UWORD32)cores;
    nip.u4_size = sizeof nip;
    nop.u4_size = sizeof nop;
    ih264d_api_function(d->codec, &nip, &nop);

    set_mode(d, IVD_DECODE_HEADER);
    return d;
}

static void emit(ivd_video_decode_op_t *op, rt_cb cb, void *ctx) {
    if (!op->u4_output_present) return;
    iv_yuv_buf_t *b = &op->s_disp_frm_buf;
    if (!b->pv_y_buf || !b->u4_y_wd || !b->u4_y_ht) return;
    rt_pic p;
    p.y = b->pv_y_buf;
    p.u = b->pv_u_buf;
    p.v = b->pv_v_buf;
    p.w = b->u4_y_wd;
    p.h = b->u4_y_ht;
    p.sy = b->u4_y_strd;
    p.suv = b->u4_u_strd;
    p.ts = op->u4_ts;
    p.depth = 8;
    cb(ctx, &p);
}

/* Switch single AVX2 functions on over the SSE4.2 set, one bit per group (the CPU must have
 * AVX2 and FMA): libavc's whole AVX2 set is not bit-exact, some of its functions are. */
void rt_avc_avx2(void *h, uint32_t mask) {
#if defined(ARMV8)
    /* x86 only (developer checks): nothing to switch on AArch64. */
    (void)h;
    (void)mask;
    return;
#else
    rt_avc *d = h;
    dec_struct_t *c = (dec_struct_t *)d->codec->pv_codec_handle;
    if (mask & 1) c->pf_deblk_chroma_vert_bslt4 = ih264_deblk_chroma_vert_bslt4_avx2;
    if (mask & 2) c->pf_deblk_chroma_horz_bslt4 = ih264_deblk_chroma_horz_bslt4_avx2;
    if (mask & 4) c->pf_deblk_luma_horz_bslt4 = ih264_deblk_luma_horz_bslt4_avx2;
    if (mask & 8) {
        c->apf_inter_pred_luma[5] = ih264_inter_pred_luma_horz_qpel_vert_qpel_avx2;
        c->apf_inter_pred_luma[7] = ih264_inter_pred_luma_horz_qpel_vert_qpel_avx2;
        c->apf_inter_pred_luma[13] = ih264_inter_pred_luma_horz_qpel_vert_qpel_avx2;
        c->apf_inter_pred_luma[15] = ih264_inter_pred_luma_horz_qpel_vert_qpel_avx2;
    }
    if (mask & 16) c->pf_ihadamard_scaling_4x4 = ih264_ihadamard_scaling_4x4_avx2;
    if (mask & 32) c->pf_inter_pred_chroma = ih264_inter_pred_chroma_avx2;
    if (mask & 64) c->apf_inter_pred_luma[0] = ih264_inter_pred_luma_copy_avx2;
    if (mask & 128) c->pf_iquant_itrans_recon_luma_4x4 = ih264_iquant_itrans_recon_4x4_avx2;
    if (mask & 256) c->pf_weighted_bi_pred_luma = ih264_weighted_bi_pred_luma_avx2;
    if (mask & 512) c->pf_weighted_bi_pred_chroma = ih264_weighted_bi_pred_chroma_avx2;
#endif
}

/* Decode one access unit. Returns 0, or -1 when the decoder could not take it at all. */
int rt_avc_decode(void *h, const uint8_t *data, size_t len, uint32_t ts, rt_cb cb, void *ctx) {
    rt_avc *d = h;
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
        if (d->header_done) {
            ip.s_out_buffer.u4_num_bufs = 3;
            for (int i = 0; i < 3; i++) {
                ip.s_out_buffer.pu1_bufs[i] = d->buf[i];
                ip.s_out_buffer.u4_min_out_buf_size[i] = d->size[i];
            }
        }
        ih264d_api_function(d->codec, &ip, &op);
        if (!d->header_done) {
            if (op.u4_pic_wd && op.u4_pic_ht && op.u4_pic_wd <= 16384 && op.u4_pic_ht <= 16384) {
                if (alloc_bufs(d, op.u4_pic_wd, op.u4_pic_ht) != 0) return -1;
                d->header_done = 1;
                set_mode(d, IVD_DECODE_FRAME);
            }
        } else if ((op.u4_error_code & 0xFF) == IVD_RES_CHANGED) {
            /* A new size: flush what is pending, then read the headers again. */
            rt_avc_flush(h, cb, ctx);
            ivd_ctl_reset_ip_t rip;
            ivd_ctl_reset_op_t rop;
            memset(&rip, 0, sizeof rip);
            memset(&rop, 0, sizeof rop);
            rip.e_cmd = IVD_CMD_VIDEO_CTL;
            rip.e_sub_cmd = IVD_CMD_CTL_RESET;
            rip.u4_size = sizeof rip;
            rop.u4_size = sizeof rop;
            ih264d_api_function(d->codec, &rip, &rop);
            d->header_done = 0;
            set_mode(d, IVD_DECODE_HEADER);
            continue;
        } else {
            emit(&op, cb, ctx);
        }
        size_t used = op.u4_num_bytes_consumed;
        if (used == 0) break;
        if (used > len) used = len;
        data += used;
        len -= used;
    }
    return 0;
}

/* Hand out every picture still held for display order. */
void rt_avc_flush(void *h, rt_cb cb, void *ctx) {
    rt_avc *d = h;
    if (!d->header_done) return;
    ivd_ctl_flush_ip_t fip;
    ivd_ctl_flush_op_t fop;
    memset(&fip, 0, sizeof fip);
    memset(&fop, 0, sizeof fop);
    fip.e_cmd = IVD_CMD_VIDEO_CTL;
    fip.e_sub_cmd = IVD_CMD_CTL_FLUSH;
    fip.u4_size = sizeof fip;
    fop.u4_size = sizeof fop;
    ih264d_api_function(d->codec, &fip, &fop);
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
        ip.s_out_buffer.u4_num_bufs = 3;
        for (int i = 0; i < 3; i++) {
            ip.s_out_buffer.pu1_bufs[i] = d->buf[i];
            ip.s_out_buffer.u4_min_out_buf_size[i] = d->size[i];
        }
        ih264d_api_function(d->codec, &ip, &op);
        if (!op.u4_output_present) break;
        emit(&op, cb, ctx);
    }
    set_mode(d, IVD_DECODE_FRAME);
}

void rt_avc_close(void *h) {
    rt_avc *d = h;
    if (!d) return;
    ivd_delete_ip_t ip;
    ivd_delete_op_t op;
    memset(&ip, 0, sizeof ip);
    memset(&op, 0, sizeof op);
    ip.e_cmd = IVD_CMD_DELETE;
    ip.u4_size = sizeof ip;
    op.u4_size = sizeof op;
    ih264d_api_function(d->codec, &ip, &op);
    free_bufs(d);
    free(d);
}

int rt_avc_frame_parts_on(void) {
    static int cached = -1;
    int on = __atomic_load_n(&cached, __ATOMIC_RELAXED);
    if (on < 0) {
        const char *e = getenv("RETINA_AVC_PARTS");
        on = !(e && e[0] == '0');
        __atomic_store_n(&cached, on, __ATOMIC_RELAXED);
    }
    return on;
}

/* Retina's AVX2 kernels in libavc's function table (called by libavc's x86 selector after it
 * set its own). RETINA_AVC_SIMD=<mask> picks a subset (developer A/B; default all). */
#if defined(__x86_64__) || defined(_M_X64)
#include <cpuid.h>
/* AVX2 usable: the CPU has it (CPUID 7.0 EBX bit 5) and the OS saves the YMM state (OSXSAVE,
 * then XCR0 bits 1 and 2). Not __builtin_cpu_supports: on macOS its ___cpu_model lives in
 * compiler-rt, which Rust's link (-nodefaultlibs) leaves out. */
static int rt_has_avx2(void) {
    unsigned a, b, c, d;
    if (!__get_cpuid(1, &a, &b, &c, &d) || !(c & (1u << 27)) || !(c & (1u << 28)))
        return 0;
    unsigned lo, hi;
    __asm__ volatile("xgetbv" : "=a"(lo), "=d"(hi) : "c"(0));
    if ((lo & 6) != 6)
        return 0;
    if (!__get_cpuid_count(7, 0, &a, &b, &c, &d))
        return 0;
    return (b >> 5) & 1;
}
#endif

void rt_avc_simd_init(dec_struct_t *c) {
#if defined(__x86_64__) || defined(_M_X64)
    static int cached = -2;
    int mask = __atomic_load_n(&cached, __ATOMIC_RELAXED);
    if (mask == -2) {
        const char *e = getenv("RETINA_AVC_SIMD");
        int m = e && *e ? atoi(e) : -1;
        mask = rt_has_avx2() ? m : 0;
        __atomic_store_n(&cached, mask, __ATOMIC_RELAXED);
    }
    if (mask & 1) c->pf_deblk_luma_vert_bslt4 = (ih264_deblk_edge_bslt4_ft *)rt_deblk_luma_vert_bslt4_avx2;
    if (mask & 2) c->pf_deblk_luma_horz_bslt4 = (ih264_deblk_edge_bslt4_ft *)rt_deblk_luma_horz_bslt4_avx2;
    if (mask & 4) c->pf_deblk_chroma_vert_bslt4 = (ih264_deblk_chroma_edge_bslt4_ft *)rt_deblk_chroma_vert_bslt4_avx2;
    if (mask & 8) c->pf_deblk_chroma_horz_bslt4 = (ih264_deblk_chroma_edge_bslt4_ft *)rt_deblk_chroma_horz_bslt4_avx2;
    if (mask & 32) c->pf_inter_pred_chroma = (ih264_inter_pred_chroma_ft *)rt_mc_chroma_avx2;
    if (mask & 16) {
        /* Luma interpolation; 4-wide blocks stay with the functions libavc chose. Vertical-only
         * positions keep libavc's SSSE3 (as fast). */
        static ih264_inter_pred_luma_ft *const f[16] = {
            NULL, rt_mc_luma_horz_qpel_avx2, rt_mc_luma_horz_avx2, rt_mc_luma_horz_qpel_avx2, NULL, rt_mc_luma_qpel_qpel_avx2,
            rt_mc_luma_hpel_qpel_avx2, rt_mc_luma_qpel_qpel_avx2, NULL, rt_mc_luma_qpel_hpel_avx2, rt_mc_luma_hpel_hpel_avx2,
            rt_mc_luma_qpel_hpel_avx2, NULL, rt_mc_luma_qpel_qpel_avx2, rt_mc_luma_hpel_qpel_avx2, rt_mc_luma_qpel_qpel_avx2};
        for (int i = 0; i < 16; i++) {
            if (!f[i]) continue;
            rt_mc_luma_set_fallback(i, c->apf_inter_pred_luma[i]);
            c->apf_inter_pred_luma[i] = f[i];
        }
    }
#else
    (void)c;
#endif
}
