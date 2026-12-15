/* Retina's AVX2 kernels for libavc. Part of Retina (MIT). */
#ifndef RETINA_AVC_SIMD_H
#define RETINA_AVC_SIMD_H
#include <stdint.h>

void rt_deblk_luma_horz_bslt4_avx2(uint8_t *src, int32_t strd, int32_t alpha, int32_t beta, uint32_t bs, const uint8_t *tab);
void rt_deblk_luma_vert_bslt4_avx2(uint8_t *src, int32_t strd, int32_t alpha, int32_t beta, uint32_t bs, const uint8_t *tab);
void rt_deblk_chroma_horz_bslt4_avx2(uint8_t *src, int32_t strd, int32_t acb, int32_t bcb, int32_t acr, int32_t bcr, uint32_t bs,
                                     const uint8_t *tcb, const uint8_t *tcr);
void rt_deblk_chroma_vert_bslt4_avx2(uint8_t *src, int32_t strd, int32_t acb, int32_t bcb, int32_t acr, int32_t bcr, uint32_t bs,
                                     const uint8_t *tcb, const uint8_t *tcr);

/* Luma interpolation, libavc's ih264_inter_pred_luma_ft (dydx = 4 * dy + dx). */
#define RT_MC_LUMA(n) void n(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t ht, int32_t wd, uint8_t *tmp, int32_t dydx)
RT_MC_LUMA(rt_mc_luma_horz_avx2);
RT_MC_LUMA(rt_mc_luma_horz_qpel_avx2);
RT_MC_LUMA(rt_mc_luma_vert_avx2);
RT_MC_LUMA(rt_mc_luma_vert_qpel_avx2);
RT_MC_LUMA(rt_mc_luma_qpel_qpel_avx2);
RT_MC_LUMA(rt_mc_luma_hpel_hpel_avx2);
RT_MC_LUMA(rt_mc_luma_qpel_hpel_avx2);
RT_MC_LUMA(rt_mc_luma_hpel_qpel_avx2);
/* The function 4-wide blocks use for a position (libavc's, set before Retina's replace it). */
void rt_mc_luma_set_fallback(int dydx, void (*f)(uint8_t *, uint8_t *, int32_t, int32_t, int32_t, int32_t, uint8_t *, int32_t));

/* Chroma interpolation on interleaved U/V rows, libavc's ih264_inter_pred_chroma_ft. */
void rt_mc_chroma_avx2(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t dx, int32_t dy, int32_t ht, int32_t wd);

#endif
