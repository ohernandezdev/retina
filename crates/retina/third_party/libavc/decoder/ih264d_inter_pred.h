/******************************************************************************
 *
 * Copyright (C) 2015 The Android Open Source Project
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at:
 *
 * http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 *
 *****************************************************************************
 * Originally developed and contributed by Ittiam Systems Pvt. Ltd, Bangalore
*/

#ifndef _IH264D_INTER_PRED_H_
#define _IH264D_INTER_PRED_H_
#include <stdint.h>

/*!
 **************************************************************************
 * \file ih264d_inter_pred.h
 *
 * \brief
 *    Decalaration for routines defined in MorionCompensate.c
 *
 * Detailed_description
 *
 * \date
 *    creation_date
 *
 * \author  Arvind Raman
 **************************************************************************
 */

#include "ih264d_structs.h"

#define BUFFER_WIDTH        16
/*!
 **************************************************************************
 *   \brief   PRED_BUFFER_WIDTH / HEIGHT
 *
 *   Width and height of the 16 bit (also reused a 2 8 bits buffers). The
 *   required dimensions for these buffers are 21x21, however to align the
 *   start of every row to a WORD aligned boundary the width has been increased
 *   to 24.
 **************************************************************************
 */
//#define PRED_BUFFER_WIDTH   24
//#define PRED_BUFFER_HEIGHT  21
#define PRED_BUFFER_WIDTH   24*2
#define PRED_BUFFER_HEIGHT  24*2

void ih264d_fill_pred_info(WORD16 *pi2_mv,WORD32 part_width,WORD32 part_height, WORD32 sub_mb_num,
                           WORD32 pred_dir,pred_info_pkd_t *ps_pred_pkd,WORD8 i1_buf_id,
                           WORD8 i1_ref_idx,UWORD32 *pu4_wt_offset,UWORD8 u1_pic_type);

WORD32 ih264d_form_mb_part_info_bp(pred_info_pkd_t *ps_pred_pkd,
                                 dec_struct_t * ps_dec,
                                 UWORD16 u2_mb_x,
                                 UWORD16 u2_mb_y,
                                 WORD32 mb_index,
                                 dec_mb_info_t *ps_cur_mb_info);

/* RETINA */
WORD32 rt_avc_fused_mc_on(void);
void rt_mc_mb_frame(dec_struct_t *ps_dec, dec_mb_info_t *ps_cur_mb_info, WORD32 mb_index, UWORD32 u4_pf);
UWORD32 rt_avc_prefetch_mask(void);

/* RETINA: a cache hint (no effect on any value). */
#if defined(_MSC_VER) && !defined(__clang__)
#if defined(_M_X64) || defined(_M_IX86)
#include <xmmintrin.h>
#define RT_PREFETCH(p) _mm_prefetch((const char *)(p), _MM_HINT_T0)
#else
#define RT_PREFETCH(p) ((void)(p))
#endif
#else
#define RT_PREFETCH(p) __builtin_prefetch((const void *)(p))
#endif

/* RETINA: warm the cache with the rows of the picture being reconstructed four macroblocks
 * ahead (64 luma columns): a frame-sized buffer last touched a picture ago, which every
 * prediction, residual add and the deblocking then read and write. Four luma rows and two
 * chroma rows per macroblock, a different group for each of four consecutive macroblocks, so
 * a run of four covers the 16 luma and 8 chroma rows. */
static inline void rt_mc_prefetch_dst(const dec_struct_t *ps_dec, const dec_mb_info_t *ps_cur_mb_info, WORD32 mb_index)
{
    const uintptr_t u4_sy = ps_dec->u2_frm_wd_y, u4_suv = ps_dec->u2_frm_wd_uv;
    const uintptr_t u4_grp = ps_cur_mb_info->u2_mbx & 3;
    uintptr_t a = (uintptr_t)ps_dec->s_tran_addrecon.pu1_dest_y + ((uintptr_t)mb_index << 4) + (u4_grp << 2) * u4_sy + 64;
    RT_PREFETCH(a);
    RT_PREFETCH(a + u4_sy);
    RT_PREFETCH(a + 2 * u4_sy);
    RT_PREFETCH(a + 3 * u4_sy);
    a = (uintptr_t)ps_dec->s_tran_addrecon.pu1_dest_u + ((uintptr_t)mb_index << 4) + (u4_grp << 1) * u4_suv + 64;
    RT_PREFETCH(a);
    RT_PREFETCH(a + u4_suv);
}
WORD32 rt_form_mb_part_info_frame(pred_info_pkd_t *ps_pred_pkd,
                                  dec_struct_t * ps_dec,
                                  UWORD16 u2_mb_x,
                                  UWORD16 u2_mb_y,
                                  WORD32 mb_index,
                                  dec_mb_info_t *ps_cur_mb_info);
WORD32 ih264d_form_mb_part_info_mp(pred_info_pkd_t *ps_pred_pkd,
                                 dec_struct_t * ps_dec,
                                 UWORD16 u2_mb_x,
                                 UWORD16 u2_mb_y,
                                 WORD32 mb_index,
                                 dec_mb_info_t *ps_cur_mb_info);


void ih264d_motion_compensate_bp(dec_struct_t * ps_dec, dec_mb_info_t *ps_cur_mb_info);
void ih264d_motion_compensate_mp(dec_struct_t * ps_dec, dec_mb_info_t *ps_cur_mb_info);


void TransferRefBuffs(dec_struct_t *ps_dec);

void ih264d_multiplex_ref_data(dec_struct_t * ps_dec,
                               pred_info_t *ps_pred,
                               UWORD8* pu1_dest_y,
                               UWORD8* pu1_dest_u,
                               dec_mb_info_t *ps_cur_mb_info,
                               UWORD16 u2_dest_wd_y,
                               UWORD16 u2_dest_wd_uv,
                               UWORD8 u1_dir);
#endif /* _IH264D_INTER_PRED_H_ */

