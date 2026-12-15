/* Retina's frame-threaded HEVC decoding over libhevc: the hooks libhevc calls (implemented in
 * retina_hevc_mt.c). Part of Retina (MIT). */
#ifndef RETINA_HEVC_MT_H
#define RETINA_HEVC_MT_H
#include <stddef.h>

struct _codec_t;

/* Extra picture buffers and MV banks for the access units in flight (0 for a plain decoder). */
int rt_hevc_mt_extra(struct _codec_t *c);
/* The group's zeroed block for tag 0 (picture pool) or 1 (MV bank data), NULL on failure or a
 * size that differs from the first request. Owned by the group. */
void *rt_hevc_mt_shared(struct _codec_t *c, int tag, size_t size);
/* Owner: picture buffer `pic_id` and MV bank `mv_id` are about to be written; waits until
 * their old content's readers are done, then starts the picture's progress. */
void rt_hevc_mt_pic_start(struct _codec_t *c, int pic_id, int mv_id);
/* Owner's workers: nctb CTBs of CTB row ctb_y finished every stage (SAO and padding). */
void rt_hevc_mt_ctb_done(struct _codec_t *c, int ctb_y, int nctb);
/* Owner: the current picture is complete (padding included). */
void rt_hevc_mt_pic_done(struct _codec_t *c);
/* Owner's workers: wait until rows 0..last_row (luma) of picture buffer `pic_id` are final;
 * a row outside the picture means the whole picture. */
void rt_hevc_mt_wait(struct _codec_t *c, int pic_id, int last_row);
/* Phantom: whether the NAL unit being handled is the last VCL NAL unit of the input. */
int rt_hevc_mt_last_vcl(struct _codec_t *c);

/* Progress notification for libhevc's own waits (any decoder, frame threads or not): a
 * worker that finds a CTB it depends on not ready blocks here (1 ms at most) instead of
 * yielding; parse and process map updates wake it. */
void rt_hevc_pm_open(struct _codec_t *c);
void rt_hevc_pm_close(struct _codec_t *c);
/* The notification count, read before checking the condition; rt_hevc_pm_wait sleeps only
 * while it has not moved (no lost wake-up). */
int rt_hevc_pm_gen(struct _codec_t *c);
void rt_hevc_pm_wait(struct _codec_t *c, int gen);
/* RETINA_HEVC_MT_DEBUG: what the calling thread waits for (kind, CTB x, CTB y). */
void rt_hevc_dbg(const char *kind, int a, int b, int c);
/* After a map update: `wake` also wakes sleeping waiters (a system call when any sleeps). */
void rt_hevc_pm_notify(struct _codec_t *c, int wake);

/* Debug log of frame-threading decisions (RETINA_HEVC_MT_DEBUG=3). */
#include <stdio.h>
extern __thread void *ihevc_rt_log;
#define RT_HLOG(...) do { if(ihevc_rt_log) fprintf((FILE *)ihevc_rt_log, __VA_ARGS__); } while(0)

#define RT_HEVC_MT(c) ((c)->pv_rt_mt != NULL)
#define RT_HEVC_PHANTOM(c) ((c)->pv_rt_mt != NULL && (c)->i4_rt_phantom)
#define RT_HEVC_OWNER(c) ((c)->pv_rt_mt != NULL && !(c)->i4_rt_phantom)

#endif
