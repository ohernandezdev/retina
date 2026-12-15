/* Part of Retina (MIT).
 *
 * macOS AArch64: libavc's and libhevc's NEON assembly read their stack arguments at AAPCS64
 * offsets (every argument past the eighth in its own 8-byte slot). Apple's arm64 ABI packs
 * stack arguments at their natural size instead, so where a 1-, 2- or 4-byte argument is
 * followed by another one the layouts differ. build.rs renames those assembly functions
 * `<name>_aapcs`; each function here keeps the original name and calls it with every stack
 * argument widened to 64 bits, which Apple's ABI lays out exactly as AAPCS64 does. Functions
 * whose stack arguments already sit at the same offsets (pointers only, or a single trailing
 * 32-bit value) are called directly. The list comes from the libraries' prototypes; build.rs
 * holds the same names (APPLE_AAPCS_SHIMS).
 */
#include <stdint.h>
#if defined(__APPLE__) && defined(__aarch64__)
#if defined(RETINA_SHIM_AVC)
#include "ih264_typedefs.h"
#include "ih264_weighted_pred.h"

void ih264_weighted_bi_pred_chroma_av8_aapcs(UWORD8 * puc_src1, UWORD8 * puc_src2, UWORD8 * puc_dst, WORD32 src_strd1, WORD32 src_strd2, WORD32 dst_strd, WORD32 log_wd, WORD32 wt1, int64_t wt2, int64_t ofst1, int64_t ofst2, int64_t ht, int64_t wd);
void ih264_weighted_bi_pred_chroma_av8(UWORD8 * puc_src1, UWORD8 * puc_src2, UWORD8 * puc_dst, WORD32 src_strd1, WORD32 src_strd2, WORD32 dst_strd, WORD32 log_wd, WORD32 wt1, WORD32 wt2, WORD32 ofst1, WORD32 ofst2, WORD32 ht, WORD32 wd)
{
    ih264_weighted_bi_pred_chroma_av8_aapcs(puc_src1, puc_src2, puc_dst, src_strd1, src_strd2, dst_strd, log_wd, wt1, (int64_t)wt2, (int64_t)ofst1, (int64_t)ofst2, (int64_t)ht, (int64_t)wd);
}

void ih264_weighted_bi_pred_luma_av8_aapcs(UWORD8 * puc_src1, UWORD8 * puc_src2, UWORD8 * puc_dst, WORD32 src_strd1, WORD32 src_strd2, WORD32 dst_strd, WORD32 log_wd, WORD32 wt1, int64_t wt2, int64_t ofst1, int64_t ofst2, int64_t ht, int64_t wd);
void ih264_weighted_bi_pred_luma_av8(UWORD8 * puc_src1, UWORD8 * puc_src2, UWORD8 * puc_dst, WORD32 src_strd1, WORD32 src_strd2, WORD32 dst_strd, WORD32 log_wd, WORD32 wt1, WORD32 wt2, WORD32 ofst1, WORD32 ofst2, WORD32 ht, WORD32 wd)
{
    ih264_weighted_bi_pred_luma_av8_aapcs(puc_src1, puc_src2, puc_dst, src_strd1, src_strd2, dst_strd, log_wd, wt1, (int64_t)wt2, (int64_t)ofst1, (int64_t)ofst2, (int64_t)ht, (int64_t)wd);
}

#elif defined(RETINA_SHIM_HEVC)
#include "ihevc_typedefs.h"
#include "ihevc_deblk.h"
#include "ihevc_sao.h"
#include "ihevc_weighted_pred.h"
#include "ihevcd_fmt_conv.h"

void ihevc_deblk_chroma_horz_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, WORD32 quant_param_p, WORD32 quant_param_q, WORD32 qp_offset_u, WORD32 qp_offset_v, WORD32 tc_offset_div2, WORD32 filter_flag_p, int64_t filter_flag_q, int64_t chroma_fmt_idc);
void ihevc_deblk_chroma_horz_av8(UWORD8 * pu1_src, WORD32 src_strd, WORD32 quant_param_p, WORD32 quant_param_q, WORD32 qp_offset_u, WORD32 qp_offset_v, WORD32 tc_offset_div2, WORD32 filter_flag_p, WORD32 filter_flag_q, WORD8 chroma_fmt_idc)
{
    ihevc_deblk_chroma_horz_av8_aapcs(pu1_src, src_strd, quant_param_p, quant_param_q, qp_offset_u, qp_offset_v, tc_offset_div2, filter_flag_p, (int64_t)filter_flag_q, (int64_t)chroma_fmt_idc);
}

void ihevc_deblk_chroma_vert_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, WORD32 quant_param_p, WORD32 quant_param_q, WORD32 qp_offset_u, WORD32 qp_offset_v, WORD32 tc_offset_div2, WORD32 filter_flag_p, int64_t filter_flag_q, int64_t chroma_fmt_idc);
void ihevc_deblk_chroma_vert_av8(UWORD8 * pu1_src, WORD32 src_strd, WORD32 quant_param_p, WORD32 quant_param_q, WORD32 qp_offset_u, WORD32 qp_offset_v, WORD32 tc_offset_div2, WORD32 filter_flag_p, WORD32 filter_flag_q, WORD8 chroma_fmt_idc)
{
    ihevc_deblk_chroma_vert_av8_aapcs(pu1_src, src_strd, quant_param_p, quant_param_q, qp_offset_u, qp_offset_v, tc_offset_div2, filter_flag_p, (int64_t)filter_flag_q, (int64_t)chroma_fmt_idc);
}

void ihevc_sao_band_offset_chroma_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, WORD32 sao_band_pos_u, WORD32 sao_band_pos_v, WORD8 * pi4_sao_offset_u, WORD8 * pi4_sao_offset_v, int64_t wd, int64_t ht);
void ihevc_sao_band_offset_chroma_av8(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, WORD32 sao_band_pos_u, WORD32 sao_band_pos_v, WORD8 * pi4_sao_offset_u, WORD8 * pi4_sao_offset_v, WORD32 wd, WORD32 ht)
{
    ihevc_sao_band_offset_chroma_av8_aapcs(pu1_src, src_strd, pu1_src_left, pu1_src_top, pu1_src_top_left, sao_band_pos_u, sao_band_pos_v, pi4_sao_offset_u, pi4_sao_offset_v, (int64_t)wd, (int64_t)ht);
}

void ihevc_sao_edge_offset_class0_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset, int64_t wd, int64_t ht);
void ihevc_sao_edge_offset_class0_av8(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset, WORD32 wd, WORD32 ht)
{
    ihevc_sao_edge_offset_class0_av8_aapcs(pu1_src, src_strd, pu1_src_left, pu1_src_top, pu1_src_top_left, pu1_src_top_right, pu1_src_bot_left, pu1_avail, pi4_sao_offset, (int64_t)wd, (int64_t)ht);
}

void ihevc_sao_edge_offset_class0_chroma_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset_u, WORD8 * pi4_sao_offset_v, int64_t wd, int64_t ht);
void ihevc_sao_edge_offset_class0_chroma_av8(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset_u, WORD8 * pi4_sao_offset_v, WORD32 wd, WORD32 ht)
{
    ihevc_sao_edge_offset_class0_chroma_av8_aapcs(pu1_src, src_strd, pu1_src_left, pu1_src_top, pu1_src_top_left, pu1_src_top_right, pu1_src_bot_left, pu1_avail, pi4_sao_offset_u, pi4_sao_offset_v, (int64_t)wd, (int64_t)ht);
}

void ihevc_sao_edge_offset_class1_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset, int64_t wd, int64_t ht);
void ihevc_sao_edge_offset_class1_av8(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset, WORD32 wd, WORD32 ht)
{
    ihevc_sao_edge_offset_class1_av8_aapcs(pu1_src, src_strd, pu1_src_left, pu1_src_top, pu1_src_top_left, pu1_src_top_right, pu1_src_bot_left, pu1_avail, pi4_sao_offset, (int64_t)wd, (int64_t)ht);
}

void ihevc_sao_edge_offset_class1_chroma_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset_u, WORD8 * pi4_sao_offset_v, int64_t wd, int64_t ht);
void ihevc_sao_edge_offset_class1_chroma_av8(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset_u, WORD8 * pi4_sao_offset_v, WORD32 wd, WORD32 ht)
{
    ihevc_sao_edge_offset_class1_chroma_av8_aapcs(pu1_src, src_strd, pu1_src_left, pu1_src_top, pu1_src_top_left, pu1_src_top_right, pu1_src_bot_left, pu1_avail, pi4_sao_offset_u, pi4_sao_offset_v, (int64_t)wd, (int64_t)ht);
}

void ihevc_sao_edge_offset_class2_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset, int64_t wd, int64_t ht);
void ihevc_sao_edge_offset_class2_av8(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset, WORD32 wd, WORD32 ht)
{
    ihevc_sao_edge_offset_class2_av8_aapcs(pu1_src, src_strd, pu1_src_left, pu1_src_top, pu1_src_top_left, pu1_src_top_right, pu1_src_bot_left, pu1_avail, pi4_sao_offset, (int64_t)wd, (int64_t)ht);
}

void ihevc_sao_edge_offset_class2_chroma_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset_u, WORD8 * pi4_sao_offset_v, int64_t wd, int64_t ht);
void ihevc_sao_edge_offset_class2_chroma_av8(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset_u, WORD8 * pi4_sao_offset_v, WORD32 wd, WORD32 ht)
{
    ihevc_sao_edge_offset_class2_chroma_av8_aapcs(pu1_src, src_strd, pu1_src_left, pu1_src_top, pu1_src_top_left, pu1_src_top_right, pu1_src_bot_left, pu1_avail, pi4_sao_offset_u, pi4_sao_offset_v, (int64_t)wd, (int64_t)ht);
}

void ihevc_sao_edge_offset_class3_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset, int64_t wd, int64_t ht);
void ihevc_sao_edge_offset_class3_av8(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset, WORD32 wd, WORD32 ht)
{
    ihevc_sao_edge_offset_class3_av8_aapcs(pu1_src, src_strd, pu1_src_left, pu1_src_top, pu1_src_top_left, pu1_src_top_right, pu1_src_bot_left, pu1_avail, pi4_sao_offset, (int64_t)wd, (int64_t)ht);
}

void ihevc_sao_edge_offset_class3_chroma_av8_aapcs(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset_u, WORD8 * pi4_sao_offset_v, int64_t wd, int64_t ht);
void ihevc_sao_edge_offset_class3_chroma_av8(UWORD8 * pu1_src, WORD32 src_strd, UWORD8 * pu1_src_left, UWORD8 * pu1_src_top, UWORD8 * pu1_src_top_left, UWORD8 * pu1_src_top_right, UWORD8 * pu1_src_bot_left, UWORD8 * pu1_avail, WORD8 * pi4_sao_offset_u, WORD8 * pi4_sao_offset_v, WORD32 wd, WORD32 ht)
{
    ihevc_sao_edge_offset_class3_chroma_av8_aapcs(pu1_src, src_strd, pu1_src_left, pu1_src_top, pu1_src_top_left, pu1_src_top_right, pu1_src_bot_left, pu1_avail, pi4_sao_offset_u, pi4_sao_offset_v, (int64_t)wd, (int64_t)ht);
}

void ihevc_weighted_pred_bi_av8_aapcs(WORD16 * pi2_src1, WORD16 * pi2_src2, UWORD8 * pu1_dst, WORD32 src_strd1, WORD32 src_strd2, WORD32 dst_strd, WORD32 wgt0, WORD32 off0, int64_t wgt1, int64_t off1, int64_t shift, int64_t lvl_shift1, int64_t lvl_shift2, int64_t ht, int64_t wd);
void ihevc_weighted_pred_bi_av8(WORD16 * pi2_src1, WORD16 * pi2_src2, UWORD8 * pu1_dst, WORD32 src_strd1, WORD32 src_strd2, WORD32 dst_strd, WORD32 wgt0, WORD32 off0, WORD32 wgt1, WORD32 off1, WORD32 shift, WORD32 lvl_shift1, WORD32 lvl_shift2, WORD32 ht, WORD32 wd)
{
    ihevc_weighted_pred_bi_av8_aapcs(pi2_src1, pi2_src2, pu1_dst, src_strd1, src_strd2, dst_strd, wgt0, off0, (int64_t)wgt1, (int64_t)off1, (int64_t)shift, (int64_t)lvl_shift1, (int64_t)lvl_shift2, (int64_t)ht, (int64_t)wd);
}

void ihevc_weighted_pred_bi_default_av8_aapcs(WORD16 * pi2_src1, WORD16 * pi2_src2, UWORD8 * pu1_dst, WORD32 src_strd1, WORD32 src_strd2, WORD32 dst_strd, WORD32 lvl_shift1, WORD32 lvl_shift2, int64_t ht, int64_t wd);
void ihevc_weighted_pred_bi_default_av8(WORD16 * pi2_src1, WORD16 * pi2_src2, UWORD8 * pu1_dst, WORD32 src_strd1, WORD32 src_strd2, WORD32 dst_strd, WORD32 lvl_shift1, WORD32 lvl_shift2, WORD32 ht, WORD32 wd)
{
    ihevc_weighted_pred_bi_default_av8_aapcs(pi2_src1, pi2_src2, pu1_dst, src_strd1, src_strd2, dst_strd, lvl_shift1, lvl_shift2, (int64_t)ht, (int64_t)wd);
}

void ihevc_weighted_pred_uni_av8_aapcs(WORD16 * pi2_src, UWORD8 * pu1_dst, WORD32 src_strd, WORD32 dst_strd, WORD32 wgt0, WORD32 off0, WORD32 shift, WORD32 lvl_shift, int64_t ht, int64_t wd);
void ihevc_weighted_pred_uni_av8(WORD16 * pi2_src, UWORD8 * pu1_dst, WORD32 src_strd, WORD32 dst_strd, WORD32 wgt0, WORD32 off0, WORD32 shift, WORD32 lvl_shift, WORD32 ht, WORD32 wd)
{
    ihevc_weighted_pred_uni_av8_aapcs(pi2_src, pu1_dst, src_strd, dst_strd, wgt0, off0, shift, lvl_shift, (int64_t)ht, (int64_t)wd);
}

void ihevcd_fmt_conv_420sp_to_420p_av8_aapcs(UWORD8 * pu1_y_src, UWORD8 * pu1_uv_src, UWORD8 * pu1_y_dst, UWORD8 * pu1_u_dst, UWORD8 * pu1_v_dst, WORD32 wd, WORD32 ht, WORD32 src_y_strd, int64_t src_uv_strd, int64_t dst_y_strd, int64_t dst_uv_strd, int64_t is_u_first, int64_t disable_luma_copy);
void ihevcd_fmt_conv_420sp_to_420p_av8(UWORD8 * pu1_y_src, UWORD8 * pu1_uv_src, UWORD8 * pu1_y_dst, UWORD8 * pu1_u_dst, UWORD8 * pu1_v_dst, WORD32 wd, WORD32 ht, WORD32 src_y_strd, WORD32 src_uv_strd, WORD32 dst_y_strd, WORD32 dst_uv_strd, WORD32 is_u_first, WORD32 disable_luma_copy)
{
    ihevcd_fmt_conv_420sp_to_420p_av8_aapcs(pu1_y_src, pu1_uv_src, pu1_y_dst, pu1_u_dst, pu1_v_dst, wd, ht, src_y_strd, (int64_t)src_uv_strd, (int64_t)dst_y_strd, (int64_t)dst_uv_strd, (int64_t)is_u_first, (int64_t)disable_luma_copy);
}

void ihevcd_fmt_conv_420sp_to_420sp_av8_aapcs(UWORD8 * pu1_y_src, UWORD8 * pu1_uv_src, UWORD8 * pu1_y_dst, UWORD8 * pu1_uv_dst, WORD32 wd, WORD32 ht, WORD32 src_y_strd, WORD32 src_uv_strd, int64_t dst_y_strd, int64_t dst_uv_strd);
void ihevcd_fmt_conv_420sp_to_420sp_av8(UWORD8 * pu1_y_src, UWORD8 * pu1_uv_src, UWORD8 * pu1_y_dst, UWORD8 * pu1_uv_dst, WORD32 wd, WORD32 ht, WORD32 src_y_strd, WORD32 src_uv_strd, WORD32 dst_y_strd, WORD32 dst_uv_strd)
{
    ihevcd_fmt_conv_420sp_to_420sp_av8_aapcs(pu1_y_src, pu1_uv_src, pu1_y_dst, pu1_uv_dst, wd, ht, src_y_strd, src_uv_strd, (int64_t)dst_y_strd, (int64_t)dst_uv_strd);
}

#endif
#endif
