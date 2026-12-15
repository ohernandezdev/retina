/* Retina: hooks that libavc calls for frame threading (lockstep replicas in
 * retina_avc_mt.c). Every hook is called only when
 * ps_dec->ps_rt_mt is set; without it libavc behaves as upstream. Part of Retina (MIT). */
#ifndef RETINA_AVC_MT_H
#define RETINA_AVC_MT_H

struct _DecStruct;
struct pic_buffer_t;

/* Extra pictures (and motion-vector banks) the pool keeps for the frames in flight. */
int rt_mt_extra_bufs(struct _DecStruct *d);
/* Memory shared by every context of the group (tag 0: picture pool, 1: MV banks),
 * zeroed once; the first caller allocates it. NULL on failure or a size mismatch. */
void *rt_mt_shared(struct _DecStruct *d, int tag, unsigned long size);
/* A new picture got buffer `pic_id` (and MV bank `mv_id`): its owner waits until the old
 * content's readers have finished, then claims the buffer's progress slot. */
void rt_mt_start_pic(struct _DecStruct *d, int pic_id, int mv_id);
/* A phantom picture: point the working copy (s_cur_pic) at private memory. */
void rt_mt_phantom_redirect(struct _DecStruct *d);
/* Phantom: account for the slice's macroblocks without decoding them. */
int rt_mt_phantom_slice(struct _DecStruct *d, void *ps_slice, unsigned short first_mb);
/* Owner: after a group of macroblocks is deblocked, pad and publish the rows that are final. */
void rt_mt_rows_done(struct _DecStruct *d);
/* Owner: end of picture; pad the rows left and the borders, publish the picture complete. */
void rt_mt_pic_done(struct _DecStruct *d);
/* Owner: wait until `ref` has its luma row `last_row` final (rows past the bottom: complete). */
void rt_mt_wait_ref(struct _DecStruct *d, struct pic_buffer_t *ref, int last_row);
/* rt_mt_wait_ref with a fast path: rows this context already saw final need no check. */
#define RT_MT_WAIT_REF(d, ref, last_row)                                                         \
    do {                                                                                         \
        struct pic_buffer_t *rt_r_ = (ref);                                                      \
        int rt_l_ = (last_row);                                                                  \
        if(rt_r_ && rt_r_->u1_pic_buf_id < 64 &&                                                 \
           (d)->ai4_rt_ready_serial[rt_r_->u1_pic_buf_id] == rt_r_->i4_rt_serial + 1 &&          \
           (rt_l_ < (int)(d)->u2_pic_ht ? (rt_l_ < 0 ? 1 : rt_l_ + 1) : 0x7fffffff) <=           \
               (d)->ai4_rt_ready_rows[rt_r_->u1_pic_buf_id])                                    \
            break;                                                                               \
        rt_mt_wait_ref((d), rt_r_, rt_l_);                                                       \
    } while(0)
/* Before the output conversion of the display picture: 0 to skip it (phantom), else 1 once
 * the picture is complete. */
int rt_mt_disp_wait(struct _DecStruct *d);

/* Before clearing an unmarked picture's co-located flags (shared memory): 0 for a phantom
 * (skip it); the owner waits until every earlier AU is decoded, then gets 1. */
int rt_mt_may_clear(struct _DecStruct *d);

/* Zeroed allocations (fresh pages for large sizes): libavc skips its memset of a buffer
 * these return, so untouched scratch never becomes resident. */
void *rt_zalloc(void *ctxt, int alignment, int size);
void rt_zfree(void *ctxt, void *buf);
#define RT_MEMSET0(d, p, n) do { if((d)->pf_aligned_alloc != rt_zalloc) memset((p), 0, (n)); } while(0)

/* Retina's frame-only copy of form_mb_part_info (retina_avc.c; RETINA_AVC_PARTS=0 turns it off). */
int rt_avc_frame_parts_on(void);

#define RT_MT(d) ((d)->ps_rt_mt != 0)
#define RT_MT_OWNER(d) ((d)->ps_rt_mt != 0 && !(d)->i4_rt_phantom)
#define RT_MT_PHANTOM(d) ((d)->ps_rt_mt != 0 && (d)->i4_rt_phantom)

#endif
