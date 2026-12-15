/* Retina's AVX2 kernels for libavc's hot spots. Part of Retina (MIT).
 *
 * Written from the H.264 specification (8.7, deblocking) and checked sample for sample against
 * libavc's C functions (scripts/avc-kernels). Each kernel replaces one entry of libavc's
 * function table when the CPU has AVX2 (rt_avc_simd_init); the arithmetic is the spec's, so
 * the output is the same as the C and SSSE3 versions for every input.
 *
 * Layout used throughout: 16 samples of one tap (p2, p1, ... q2) across the edge, widened to
 * 16-bit lanes of one 256-bit register. For a vertical edge a lane is a row (the 16 rows are
 * transposed in); for a horizontal edge a lane is a column. Lane k belongs to the 4-sample
 * segment k / 4, whose bS is byte 3 - k / 4 of the packed bS word (libavc's order). */
#if defined(__x86_64__) || defined(_M_X64)
#include <immintrin.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "retina_avc_simd.h"

typedef void ih264_luma_fn(uint8_t *, uint8_t *, int32_t, int32_t, int32_t, int32_t, uint8_t *, int32_t);

#define RT_AVX2 __attribute__((target("avx2")))

/* 8 bytes at p into the high half of v. */
static inline RT_AVX2 __m128i rt_loadh64(__m128i v, const uint8_t *p) {
    return _mm_castpd_si128(_mm_loadh_pd(_mm_castsi128_pd(v), (const double *)(const void *)p));
}

/* tC0 per lane and the lanes whose bS is not 0, for 4 segments of 4 lanes each. The table
 * lookup is libavc's: cliptab[bS]. Segment bytes go to their lanes with one shuffle, and the
 * lookup is a second shuffle on the table's four entries (entry 0 forced to 0: bS 0 leaves a
 * lane unfiltered). A bS byte above 3 (libavc reads past the table's row then) takes the
 * scalar path, which reads the same bytes libavc reads. */
static inline uint64_t rep4(uint32_t v) { return (uint64_t)v * 0x0001000100010001ull; }
static inline RT_AVX2 __m256i seg_lanes(uint32_t bs) {
    /* 16-bit lane k: byte 3 - k / 4 of bs, high byte zero. */
    const __m256i ctl = _mm256_setr_epi8(3, -128, 3, -128, 3, -128, 3, -128, 2, -128, 2, -128, 2, -128, 2, -128, 1, -128, 1, -128, 1, -128, 1,
                                         -128, 0, -128, 0, -128, 0, -128, 0, -128);
    return _mm256_shuffle_epi8(_mm256_set1_epi32((int32_t)bs), ctl);
}
static inline RT_AVX2 void seg_params(uint32_t bs, const uint8_t *tab, __m256i *tc0, __m256i *on) {
    if (bs & 0xfcfcfcfcu) {
        uint32_t b0 = bs >> 24, b1 = (bs >> 16) & 0xff, b2 = (bs >> 8) & 0xff, b3 = bs & 0xff;
        *tc0 = _mm256_setr_epi64x((int64_t)rep4(b0 ? tab[b0] : 0), (int64_t)rep4(b1 ? tab[b1] : 0), (int64_t)rep4(b2 ? tab[b2] : 0),
                                  (int64_t)rep4(b3 ? tab[b3] : 0));
        __m256i b = _mm256_setr_epi64x((int64_t)rep4(b0), (int64_t)rep4(b1), (int64_t)rep4(b2), (int64_t)rep4(b3));
        *on = _mm256_cmpgt_epi16(b, _mm256_setzero_si256());
        return;
    }
    uint32_t t;
    memcpy(&t, tab, 4);
    __m256i b = seg_lanes(bs);
    *tc0 = _mm256_shuffle_epi8(_mm256_set1_epi32((int32_t)(t & 0xffffff00u)), b);
    *on = _mm256_cmpgt_epi16(b, _mm256_setzero_si256());
}

static inline RT_AVX2 __m256i absdiff16(__m256i a, __m256i b) { return _mm256_abs_epi16(_mm256_sub_epi16(a, b)); }

static inline RT_AVX2 __m256i clamp16(__m256i v, __m256i lim) {
    return _mm256_max_epi16(_mm256_min_epi16(v, lim), _mm256_sub_epi16(_mm256_setzero_si256(), lim));
}

/* bS < 4 luma filter (8.7.2.3 with chromaStyleFilteringFlag = 0) on 16 lanes. */
static inline RT_AVX2 void luma_bslt4(__m256i p2, __m256i *p1, __m256i *p0, __m256i *q0, __m256i *q1, __m256i q2, __m256i alpha,
                                      __m256i beta, __m256i tc0, __m256i on) {
    __m256i m = _mm256_and_si256(on, _mm256_cmpgt_epi16(alpha, absdiff16(*p0, *q0)));
    m = _mm256_and_si256(m, _mm256_cmpgt_epi16(beta, absdiff16(*p1, *p0)));
    m = _mm256_and_si256(m, _mm256_cmpgt_epi16(beta, absdiff16(*q1, *q0)));
    __m256i ap = _mm256_cmpgt_epi16(beta, absdiff16(p2, *p0));
    __m256i aq = _mm256_cmpgt_epi16(beta, absdiff16(q2, *q0));
    /* tC = tC0 + ap + aq (the masks are -1 where true). */
    __m256i tc = _mm256_sub_epi16(_mm256_sub_epi16(tc0, ap), aq);
    __m256i d = _mm256_add_epi16(_mm256_slli_epi16(_mm256_sub_epi16(*q0, *p0), 2), _mm256_sub_epi16(*p1, *q1));
    d = _mm256_srai_epi16(_mm256_add_epi16(d, _mm256_set1_epi16(4)), 3);
    d = _mm256_and_si256(clamp16(d, tc), m);
    __m256i avg = _mm256_avg_epu16(*p0, *q0); /* (p0 + q0 + 1) >> 1 */
    __m256i dp = _mm256_srai_epi16(_mm256_sub_epi16(_mm256_add_epi16(p2, avg), _mm256_slli_epi16(*p1, 1)), 1);
    __m256i dq = _mm256_srai_epi16(_mm256_sub_epi16(_mm256_add_epi16(q2, avg), _mm256_slli_epi16(*q1, 1)), 1);
    dp = _mm256_and_si256(clamp16(dp, tc0), _mm256_and_si256(m, ap));
    dq = _mm256_and_si256(clamp16(dq, tc0), _mm256_and_si256(m, aq));
    *p0 = _mm256_add_epi16(*p0, d);
    *q0 = _mm256_sub_epi16(*q0, d);
    *p1 = _mm256_add_epi16(*p1, dp);
    *q1 = _mm256_add_epi16(*q1, dq);
}

/* 16 words to 16 bytes with saturation to 0..255 (the spec's Clip1 for p0/q0). */
static inline RT_AVX2 __m128i pack16(__m256i v) {
    return _mm_packus_epi16(_mm256_castsi256_si128(v), _mm256_extracti128_si256(v, 1));
}

static inline RT_AVX2 __m256i widen(__m128i v) { return _mm256_cvtepu8_epi16(v); }

void RT_AVX2 rt_deblk_luma_horz_bslt4_avx2(uint8_t *src, int32_t strd, int32_t alpha, int32_t beta, uint32_t bs, const uint8_t *tab) {
    __m256i tc0, on;
    seg_params(bs, tab, &tc0, &on);
    __m256i p2 = widen(_mm_loadu_si128((const __m128i *)(src - 3 * strd)));
    __m256i p1 = widen(_mm_loadu_si128((const __m128i *)(src - 2 * strd)));
    __m256i p0 = widen(_mm_loadu_si128((const __m128i *)(src - strd)));
    __m256i q0 = widen(_mm_loadu_si128((const __m128i *)src));
    __m256i q1 = widen(_mm_loadu_si128((const __m128i *)(src + strd)));
    __m256i q2 = widen(_mm_loadu_si128((const __m128i *)(src + 2 * strd)));
    luma_bslt4(p2, &p1, &p0, &q0, &q1, q2, _mm256_set1_epi16((int16_t)alpha), _mm256_set1_epi16((int16_t)beta), tc0, on);
    _mm_storeu_si128((__m128i *)(src - 2 * strd), pack16(p1));
    _mm_storeu_si128((__m128i *)(src - strd), pack16(p0));
    _mm_storeu_si128((__m128i *)src, pack16(q0));
    _mm_storeu_si128((__m128i *)(src + strd), pack16(q1));
}

/* 16 rows of 8 bytes (x = -4 .. 3 around the edge) to 8 column vectors of 16 rows. */
static inline RT_AVX2 void load_cols16x8(const uint8_t *s, int32_t strd, __m128i c[8]) {
    /* Rows i and i + 8 side by side (row i + 8 in the high half). Straight-line code with
     * named registers: an array indexed in a loop went through the stack. */
    const ptrdiff_t st = strd, s3 = 3 * st;
    const uint8_t *lo = s, *hi = s + 8 * st;
#define RT_ROW2(o) rt_loadh64(_mm_loadl_epi64((const __m128i *)(lo + (o))), hi + (o))
    __m128i r0 = RT_ROW2(0), r1 = RT_ROW2(st), r2 = RT_ROW2(2 * st), r3 = RT_ROW2(s3);
    lo += 4 * st;
    hi += 4 * st;
    __m128i r4 = RT_ROW2(0), r5 = RT_ROW2(st), r6 = RT_ROW2(2 * st), r7 = RT_ROW2(s3);
#undef RT_ROW2
    /* Byte interleave of row pairs: r0/r1 -> columns of rows 0,1 (and 8,9). */
    __m128i t0 = _mm_unpacklo_epi8(r0, r1), t1 = _mm_unpackhi_epi8(r0, r1);
    __m128i t2 = _mm_unpacklo_epi8(r2, r3), t3 = _mm_unpackhi_epi8(r2, r3);
    __m128i t4 = _mm_unpacklo_epi8(r4, r5), t5 = _mm_unpackhi_epi8(r4, r5);
    __m128i t6 = _mm_unpacklo_epi8(r6, r7), t7 = _mm_unpackhi_epi8(r6, r7);
    /* t0: c0r0 c0r1 c1r0 c1r1 ... c7r0 c7r1 (rows 0,1); t1 the same for rows 8,9. */
    __m128i u0 = _mm_unpacklo_epi16(t0, t2), u1 = _mm_unpackhi_epi16(t0, t2);
    __m128i u2 = _mm_unpacklo_epi16(t4, t6), u3 = _mm_unpackhi_epi16(t4, t6);
    __m128i u4 = _mm_unpacklo_epi16(t1, t3), u5 = _mm_unpackhi_epi16(t1, t3);
    __m128i u6 = _mm_unpacklo_epi16(t5, t7), u7 = _mm_unpackhi_epi16(t5, t7);
    /* u0: c0 r0-3, c1 r0-3, c2 r0-3, c3 r0-3; u1: c4..c7 r0-3; u2/u3: r4-7; u4..u7: rows 8-15. */
    __m128i v0 = _mm_unpacklo_epi32(u0, u2), v1 = _mm_unpackhi_epi32(u0, u2);
    __m128i v2 = _mm_unpacklo_epi32(u1, u3), v3 = _mm_unpackhi_epi32(u1, u3);
    __m128i v4 = _mm_unpacklo_epi32(u4, u6), v5 = _mm_unpackhi_epi32(u4, u6);
    __m128i v6 = _mm_unpacklo_epi32(u5, u7), v7 = _mm_unpackhi_epi32(u5, u7);
    /* v0: c0 r0-7, c1 r0-7; v4: c0 r8-15, c1 r8-15. */
    c[0] = _mm_unpacklo_epi64(v0, v4);
    c[1] = _mm_unpackhi_epi64(v0, v4);
    c[2] = _mm_unpacklo_epi64(v1, v5);
    c[3] = _mm_unpackhi_epi64(v1, v5);
    c[4] = _mm_unpacklo_epi64(v2, v6);
    c[5] = _mm_unpackhi_epi64(v2, v6);
    c[6] = _mm_unpacklo_epi64(v3, v7);
    c[7] = _mm_unpackhi_epi64(v3, v7);
}

/* Four column vectors (x = -2 .. 1) of 16 rows back to 16 rows of 4 bytes. */
static inline RT_AVX2 void store_rows16x4(uint8_t *s, int32_t strd, __m128i a, __m128i b, __m128i c, __m128i d) {
    __m128i ab0 = _mm_unpacklo_epi8(a, b), ab1 = _mm_unpackhi_epi8(a, b);
    __m128i cd0 = _mm_unpacklo_epi8(c, d), cd1 = _mm_unpackhi_epi8(c, d);
    const ptrdiff_t st = strd, s3 = 3 * st;
    uint8_t *o = s;
#define RT_ST4(w)                                                     \
    do {                                                              \
        uint32_t x_ = (uint32_t)_mm_cvtsi128_si32(w);                 \
        memcpy(o, &x_, 4);                                            \
        x_ = (uint32_t)_mm_extract_epi32(w, 1);                       \
        memcpy(o + st, &x_, 4);                                       \
        x_ = (uint32_t)_mm_extract_epi32(w, 2);                       \
        memcpy(o + 2 * st, &x_, 4);                                   \
        x_ = (uint32_t)_mm_extract_epi32(w, 3);                       \
        memcpy(o + s3, &x_, 4);                                       \
        o += 4 * st;                                                  \
    } while (0)
    RT_ST4(_mm_unpacklo_epi16(ab0, cd0));
    RT_ST4(_mm_unpackhi_epi16(ab0, cd0));
    RT_ST4(_mm_unpacklo_epi16(ab1, cd1));
    RT_ST4(_mm_unpackhi_epi16(ab1, cd1));
#undef RT_ST4
}

void RT_AVX2 rt_deblk_luma_vert_bslt4_avx2(uint8_t *src, int32_t strd, int32_t alpha, int32_t beta, uint32_t bs, const uint8_t *tab) {
    __m256i tc0, on;
    seg_params(bs, tab, &tc0, &on);
    __m128i c[8];
    load_cols16x8(src - 4, strd, c);
    __m256i p2 = widen(c[1]), p1 = widen(c[2]), p0 = widen(c[3]);
    __m256i q0 = widen(c[4]), q1 = widen(c[5]), q2 = widen(c[6]);
    luma_bslt4(p2, &p1, &p0, &q0, &q1, q2, _mm256_set1_epi16((int16_t)alpha), _mm256_set1_epi16((int16_t)beta), tc0, on);
    store_rows16x4(src - 2, strd, pack16(p1), pack16(p0), pack16(q0), pack16(q1));
}

/* bS < 4 chroma filter (chromaStyleFilteringFlag = 1): only p0 and q0 change, tC = tC0 + 1.
 * Lanes alternate Cb and Cr. */
static inline RT_AVX2 void chroma_bslt4(__m256i p1, __m256i *p0, __m256i *q0, __m256i q1, __m256i alpha, __m256i beta, __m256i tc) {
    __m256i m = _mm256_cmpgt_epi16(alpha, absdiff16(*p0, *q0));
    m = _mm256_and_si256(m, _mm256_cmpgt_epi16(beta, absdiff16(p1, *p0)));
    m = _mm256_and_si256(m, _mm256_cmpgt_epi16(beta, absdiff16(q1, *q0)));
    __m256i d = _mm256_add_epi16(_mm256_slli_epi16(_mm256_sub_epi16(*q0, *p0), 2), _mm256_sub_epi16(p1, q1));
    d = _mm256_srai_epi16(_mm256_add_epi16(d, _mm256_set1_epi16(4)), 3);
    d = _mm256_and_si256(clamp16(d, tc), m);
    *p0 = _mm256_add_epi16(*p0, d);
    *q0 = _mm256_sub_epi16(*q0, d);
}

/* Per-lane alpha, beta and tC (+1 where bS is not 0, 0 elsewhere: the lane then never changes
 * because the clamp to [-0, 0] zeroes the delta) for interleaved Cb/Cr lanes. Segment s covers
 * lanes 4s .. 4s+3 (two Cb/Cr pairs). */
static inline RT_AVX2 void chroma_params(uint32_t bs, int32_t acb, int32_t bcb, int32_t acr, int32_t bcr, const uint8_t *tcb, const uint8_t *tcr,
                                         __m256i *alpha, __m256i *beta, __m256i *tc) {
    *alpha = _mm256_set1_epi32((int32_t)(((uint32_t)(uint16_t)acr << 16) | (uint16_t)acb));
    *beta = _mm256_set1_epi32((int32_t)(((uint32_t)(uint16_t)bcr << 16) | (uint16_t)bcb));
    if (bs & 0xfcfcfcfcu) {
        int64_t t[4];
        for (int s = 0; s < 4; s++) {
            uint32_t b = (bs >> ((3 - s) << 3)) & 0xff;
            uint64_t pair = b ? (uint64_t)(tcb[b] + 1) | (uint64_t)(tcr[b] + 1) << 16 : 0;
            t[s] = (int64_t)(pair | pair << 32);
        }
        *tc = _mm256_setr_epi64x(t[0], t[1], t[2], t[3]);
        return;
    }
    /* Table bytes 0-3 Cb, 4-7 Cr, each tC0 + 1 (entry 0 stays 0); odd (Cr) lanes index the Cr half. */
    uint32_t u, v;
    memcpy(&u, tcb, 4);
    memcpy(&v, tcr, 4);
    u = (u + 0x01010101u) & 0xffffff00u;
    v = (v + 0x01010101u) & 0xffffff00u;
    __m256i idx = _mm256_or_si256(seg_lanes(bs), _mm256_set1_epi32(0x00040000));
    *tc = _mm256_shuffle_epi8(_mm256_set1_epi64x((int64_t)((uint64_t)v << 32 | u)), idx);
}

void RT_AVX2 rt_deblk_chroma_horz_bslt4_avx2(uint8_t *src, int32_t strd, int32_t acb, int32_t bcb, int32_t acr, int32_t bcr, uint32_t bs,
                                             const uint8_t *tcb, const uint8_t *tcr) {
    __m256i alpha, beta, tc;
    chroma_params(bs, acb, bcb, acr, bcr, tcb, tcr, &alpha, &beta, &tc);
    __m256i p1 = widen(_mm_loadu_si128((const __m128i *)(src - 2 * strd)));
    __m256i p0 = widen(_mm_loadu_si128((const __m128i *)(src - strd)));
    __m256i q0 = widen(_mm_loadu_si128((const __m128i *)src));
    __m256i q1 = widen(_mm_loadu_si128((const __m128i *)(src + strd)));
    chroma_bslt4(p1, &p0, &q0, q1, alpha, beta, tc);
    _mm_storeu_si128((__m128i *)(src - strd), pack16(p0));
    _mm_storeu_si128((__m128i *)src, pack16(q0));
}

void RT_AVX2 rt_deblk_chroma_vert_bslt4_avx2(uint8_t *src, int32_t strd, int32_t acb, int32_t bcb, int32_t acr, int32_t bcr, uint32_t bs,
                                             const uint8_t *tcb, const uint8_t *tcr) {
    /* 8 rows of (p1 p0 q0 q1) as Cb/Cr byte pairs; a lane is (row, plane), so segment s
     * (rows 2s, 2s+1) is lanes 4s .. 4s+3, as for the horizontal edge. */
    __m256i alpha, beta, tc;
    chroma_params(bs, acb, bcb, acr, bcr, tcb, tcr, &alpha, &beta, &tc);
    const uint8_t *s = src - 4;
    __m128i r0 = _mm_loadl_epi64((const __m128i *)s), r1 = _mm_loadl_epi64((const __m128i *)(s + strd));
    __m128i r2 = _mm_loadl_epi64((const __m128i *)(s + 2 * strd)), r3 = _mm_loadl_epi64((const __m128i *)(s + 3 * strd));
    __m128i r4 = _mm_loadl_epi64((const __m128i *)(s + 4 * strd)), r5 = _mm_loadl_epi64((const __m128i *)(s + 5 * strd));
    __m128i r6 = _mm_loadl_epi64((const __m128i *)(s + 6 * strd)), r7 = _mm_loadl_epi64((const __m128i *)(s + 7 * strd));
    /* Rows as 4 words (p1, p0, q0, q1 pairs): a 8x4 word transpose. */
    __m128i a = _mm_unpacklo_epi16(r0, r1), b = _mm_unpacklo_epi16(r2, r3);
    __m128i c = _mm_unpacklo_epi16(r4, r5), d = _mm_unpacklo_epi16(r6, r7);
    __m128i ab0 = _mm_unpacklo_epi32(a, b), ab1 = _mm_unpackhi_epi32(a, b);
    __m128i cd0 = _mm_unpacklo_epi32(c, d), cd1 = _mm_unpackhi_epi32(c, d);
    __m256i p1 = widen(_mm_unpacklo_epi64(ab0, cd0));
    __m256i p0 = widen(_mm_unpackhi_epi64(ab0, cd0));
    __m256i q0 = widen(_mm_unpacklo_epi64(ab1, cd1));
    __m256i q1 = widen(_mm_unpackhi_epi64(ab1, cd1));
    chroma_bslt4(p1, &p0, &q0, q1, alpha, beta, tc);
    __m128i o0 = _mm_unpacklo_epi16(pack16(p0), pack16(q0)), o1 = _mm_unpackhi_epi16(pack16(p0), pack16(q0));
    uint8_t *o = src - 2;
    uint32_t x;
    x = (uint32_t)_mm_cvtsi128_si32(o0);
    memcpy(o, &x, 4);
    x = (uint32_t)_mm_extract_epi32(o0, 1);
    memcpy(o + strd, &x, 4);
    x = (uint32_t)_mm_extract_epi32(o0, 2);
    memcpy(o + 2 * strd, &x, 4);
    x = (uint32_t)_mm_extract_epi32(o0, 3);
    memcpy(o + 3 * strd, &x, 4);
    x = (uint32_t)_mm_cvtsi128_si32(o1);
    memcpy(o + 4 * strd, &x, 4);
    x = (uint32_t)_mm_extract_epi32(o1, 1);
    memcpy(o + 5 * strd, &x, 4);
    x = (uint32_t)_mm_extract_epi32(o1, 2);
    memcpy(o + 6 * strd, &x, 4);
    x = (uint32_t)_mm_extract_epi32(o1, 3);
    memcpy(o + 7 * strd, &x, 4);
}

/* ------------------------------------------------------------------------------------------ */
/* Luma motion compensation (8.4.2.2.1). `src` points at the integer sample G of the block's    */
/* top-left, as libavc passes it. Outputs are computed 16 at a time: one row of a 16-wide block, */
/* two rows of an 8-wide one or four rows of a 4-wide one (a "group"); every tap of the 6-tap   */
/* filter is a load of the same group geometry at an offset.                                     */
/* ------------------------------------------------------------------------------------------ */

static inline uint32_t ld32(const uint8_t *p) {
    uint32_t v;
    memcpy(&v, p, 4);
    return v;
}
static inline void st32(uint8_t *p, uint32_t v) { memcpy(p, &v, 4); }

/* 16 bytes of a group at `p` (rows of `wd` samples `strd` apart). */
static inline RT_AVX2 __m128i gload(const uint8_t *p, int32_t strd, int wd) {
    if (wd == 16) return _mm_loadu_si128((const __m128i *)p);
    if (wd == 8) return _mm_unpacklo_epi64(_mm_loadl_epi64((const __m128i *)p), _mm_loadl_epi64((const __m128i *)(p + strd)));
    return _mm_setr_epi32((int)ld32(p), (int)ld32(p + strd), (int)ld32(p + 2 * strd), (int)ld32(p + 3 * strd));
}
static inline RT_AVX2 void gstore(uint8_t *p, int32_t strd, int wd, __m128i v) {
    if (wd == 16) {
        _mm_storeu_si128((__m128i *)p, v);
    } else if (wd == 8) {
        _mm_storel_epi64((__m128i *)p, v);
        _mm_storel_epi64((__m128i *)(p + strd), _mm_unpackhi_epi64(v, v));
    } else {
        st32(p, (uint32_t)_mm_cvtsi128_si32(v));
        st32(p + strd, (uint32_t)_mm_extract_epi32(v, 1));
        st32(p + 2 * strd, (uint32_t)_mm_extract_epi32(v, 2));
        st32(p + 3 * strd, (uint32_t)_mm_extract_epi32(v, 3));
    }
}
/* The same for 16-bit samples (`strd` in samples). */
static inline RT_AVX2 __m256i gloadw(const int16_t *p, int32_t strd, int wd) {
    if (wd == 16) return _mm256_loadu_si256((const __m256i *)p);
    if (wd == 8) return _mm256_loadu2_m128i((const __m128i *)(p + strd), (const __m128i *)p);
    int64_t a, b, c, d;
    memcpy(&a, p, 8);
    memcpy(&b, p + strd, 8);
    memcpy(&c, p + 2 * strd, 8);
    memcpy(&d, p + 3 * strd, 8);
    return _mm256_setr_epi64x(a, b, c, d);
}

static inline RT_AVX2 __m256i gw(const uint8_t *p, int32_t strd, int wd) { return _mm256_cvtepu8_epi16(gload(p, strd, wd)); }

/* a - 5b + 20c + 20d - 5e + f in 16 bits (exact for 8-bit inputs). */
static inline RT_AVX2 __m256i tap6(__m256i a, __m256i b, __m256i c, __m256i d, __m256i e, __m256i f) {
    __m256i u = _mm256_sub_epi16(_mm256_slli_epi16(_mm256_add_epi16(c, d), 2), _mm256_add_epi16(b, e)); /* 4(c+d) - (b+e) */
    return _mm256_add_epi16(_mm256_add_epi16(a, f), _mm256_add_epi16(u, _mm256_slli_epi16(u, 2)));        /* + 5u */
}
/* Horizontal 6-tap sums of a group (wd 16 or 8) with byte pairs and pmaddubsw:
 * (a, b) * (1, -5) + (c, d) * (20, 20) + (e, f) * (-5, 1); no product or sum leaves 16 bits. */
static inline RT_AVX2 __m256i hsum(const uint8_t *p, int32_t strd, int wd) {
    const __m256i m0 = _mm256_setr_epi8(0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8);
    const __m256i m2 = _mm256_add_epi8(m0, _mm256_set1_epi8(2)), m4 = _mm256_add_epi8(m0, _mm256_set1_epi8(4));
    /* Byte pairs (low byte first): (1, -5), (20, 20), (-5, 1). */
    const __m256i k1 = _mm256_set1_epi16((int16_t)0xFB01), k2 = _mm256_set1_epi16((int16_t)0x1414), k3 = _mm256_set1_epi16((int16_t)0x01FB);
    /* Low 128 bits: outputs 0..7 of the first row; high: outputs 8..15 (wd 16) or the next row. */
    __m256i y = wd == 16 ? _mm256_loadu2_m128i((const __m128i *)(p + 6), (const __m128i *)(p - 2))
                         : _mm256_loadu2_m128i((const __m128i *)(p + strd - 2), (const __m128i *)(p - 2));
    __m256i s0 = _mm256_maddubs_epi16(_mm256_shuffle_epi8(y, m0), k1);
    __m256i s2 = _mm256_maddubs_epi16(_mm256_shuffle_epi8(y, m2), k2);
    __m256i s4 = _mm256_maddubs_epi16(_mm256_shuffle_epi8(y, m4), k3);
    return _mm256_add_epi16(_mm256_add_epi16(s0, s2), s4);
}

/* Clip1((sum + 16) >> 5) as bytes. */
static inline RT_AVX2 __m128i half8(__m256i sum) {
    __m256i v = _mm256_srai_epi16(_mm256_add_epi16(sum, _mm256_set1_epi16(16)), 5);
    return _mm_packus_epi16(_mm256_castsi256_si128(v), _mm256_extracti128_si256(v, 1));
}
/* Clip1((a - 5b + 20c + 20d - 5e + f + 512) >> 10) for 16-bit intermediates, in 32 bits. */
static inline RT_AVX2 __m128i tap6_2d(__m256i a, __m256i b, __m256i c, __m256i d, __m256i e, __m256i f) {
    const __m256i k1 = _mm256_setr_epi16(1, -5, 1, -5, 1, -5, 1, -5, 1, -5, 1, -5, 1, -5, 1, -5);
    const __m256i k2 = _mm256_set1_epi16(20);
    const __m256i k3 = _mm256_setr_epi16(-5, 1, -5, 1, -5, 1, -5, 1, -5, 1, -5, 1, -5, 1, -5, 1);
    const __m256i r = _mm256_set1_epi32(512);
    __m256i lo = _mm256_add_epi32(_mm256_add_epi32(_mm256_madd_epi16(_mm256_unpacklo_epi16(a, b), k1), _mm256_madd_epi16(_mm256_unpacklo_epi16(c, d), k2)),
                                  _mm256_madd_epi16(_mm256_unpacklo_epi16(e, f), k3));
    __m256i hi = _mm256_add_epi32(_mm256_add_epi32(_mm256_madd_epi16(_mm256_unpackhi_epi16(a, b), k1), _mm256_madd_epi16(_mm256_unpackhi_epi16(c, d), k2)),
                                  _mm256_madd_epi16(_mm256_unpackhi_epi16(e, f), k3));
    lo = _mm256_srai_epi32(_mm256_add_epi32(lo, r), 10);
    hi = _mm256_srai_epi32(_mm256_add_epi32(hi, r), 10);
    __m256i v = _mm256_packs_epi32(lo, hi); /* back in lane order (unpack and pack are per 128 bits) */
    return _mm_packus_epi16(_mm256_castsi256_si128(v), _mm256_extracti128_si256(v, 1));
}

/* Vertical filtering walks down the block one group at a time keeping the widened groups at
 * row offsets -2..3 in registers r0..r5; a step of S rows (16 / wd) reuses 6 - S of them. */
#define RT_STEP(wd) (16 / (wd))
#define VWIN_DECL(p, strd, wd)                                                              \
    __m256i r0 = gw((p) - 2 * (strd), strd, wd), r1 = gw((p) - (strd), strd, wd), r2 = gw(p, strd, wd); \
    __m256i r3 = gw((p) + (strd), strd, wd), r4 = gw((p) + 2 * (strd), strd, wd), r5 = gw((p) + 3 * (strd), strd, wd)
/* Move to the group whose top-left is p. */
#define VWIN_NEXT(p, strd, wd)                       \
    do {                                             \
        if ((wd) == 16) {                            \
            r0 = r1, r1 = r2, r2 = r3, r3 = r4, r4 = r5; \
            r5 = gw((p) + 3 * (strd), strd, wd);     \
        } else {                                     \
            r0 = r2, r1 = r3, r2 = r4, r3 = r5;      \
            r4 = gw((p) + 2 * (strd), strd, wd);     \
            r5 = gw((p) + 3 * (strd), strd, wd);     \
        }                                            \
    } while (0)
#define VSUM() tap6(r0, r1, r2, r3, r4, r5)

/* Vertical 6-tap sums (unrounded) of the block's rows at columns -2 .. wd + 2, into t
 * (row stride RT_TS samples, column c at t[row * RT_TS + c + 2]). */
#define RT_TS 32
static inline RT_AVX2 void vsums(const uint8_t *src, int32_t strd, int ht, int wd, int16_t *t) {
    for (int h = 0; h < (wd == 16 ? 2 : 1); h++) {
        const uint8_t *p = src - 2 + 16 * h;
        VWIN_DECL(p, strd, 16);
        for (int y = 0; y < ht; y++) {
            if (y) VWIN_NEXT(p + y * strd, strd, 16);
            _mm256_storeu_si256((__m256i *)(t + y * RT_TS + 16 * h), VSUM());
        }
    }
}
/* Horizontal 6-tap sums of rows -2 .. ht + 2 at columns 0 .. wd - 1 (row r at t[(r + 2) * RT_TS]). */
static inline RT_AVX2 void hsums(const uint8_t *src, int32_t strd, int ht, int wd, int16_t *t) {
    if (wd == 16) {
        for (int y = -2; y < ht + 3; y++) _mm256_storeu_si256((__m256i *)(t + (y + 2) * RT_TS), hsum(src + y * strd, strd, 16));
    } else {
        /* Two rows per call; the 8 columns of a row land in its own RT_TS row. */
        for (int y = -2; y < ht + 3; y += 2) {
            __m256i v = hsum(src + y * strd, strd, 8);
            _mm_storeu_si128((__m128i *)(t + (y + 2) * RT_TS), _mm256_castsi256_si128(v));
            _mm_storeu_si128((__m128i *)(t + (y + 3) * RT_TS), _mm256_extracti128_si256(v, 1));
        }
    }
}
/* j (the centre half sample) for the group at rows y.., from vertical or horizontal sums. */
static inline RT_AVX2 __m128i j_from_v(const int16_t *t, int y, int wd) {
    const int16_t *p = t + y * RT_TS;
    return tap6_2d(gloadw(p, RT_TS, wd), gloadw(p + 1, RT_TS, wd), gloadw(p + 2, RT_TS, wd), gloadw(p + 3, RT_TS, wd), gloadw(p + 4, RT_TS, wd),
                   gloadw(p + 5, RT_TS, wd));
}
static inline RT_AVX2 __m128i j_from_h(const int16_t *t, int y, int wd) {
    const int16_t *p = t + (y + 2) * RT_TS;
    return tap6_2d(gloadw(p - 2 * RT_TS, RT_TS, wd), gloadw(p - RT_TS, RT_TS, wd), gloadw(p, RT_TS, wd), gloadw(p + RT_TS, RT_TS, wd),
                   gloadw(p + 2 * RT_TS, RT_TS, wd), gloadw(p + 3 * RT_TS, RT_TS, wd));
}

/* libavc's own functions, used for 4-wide blocks (one group: nothing to gain over SSSE3). */
static ih264_luma_fn *rt_mc_c4[16];
void rt_mc_luma_set_fallback(int dydx, ih264_luma_fn *f) { rt_mc_c4[dydx & 15] = f; }

#define RT_BY_WIDTH(f, ...)                                \
    do {                                                   \
        if (wd == 16)                                      \
            f(__VA_ARGS__, 16);                            \
        else if (wd == 8)                                  \
            f(__VA_ARGS__, 8);                             \
        else                                               \
            rt_mc_c4[dydx](s, d, ss, ds, ht, wd, tmp, dydx); \
    } while (0)

static inline RT_AVX2 void mc_h(const uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int ht, int qpel, int wd) {
    /* qpel: 0 half sample b; 1 average with G; 2 average with the sample right of G. */
    for (int y = 0; y < ht; y += RT_STEP(wd)) {
        __m128i b = half8(hsum(s + y * ss, ss, wd));
        if (qpel) b = _mm_avg_epu8(b, gload(s + y * ss + (qpel - 1), ss, wd));
        gstore(d + y * ds, ds, wd, b);
    }
}
static inline RT_AVX2 void mc_v(const uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int ht, int qpel, int wd) {
    VWIN_DECL(s, ss, wd);
    for (int y = 0; y < ht; y += RT_STEP(wd)) {
        if (y) VWIN_NEXT(s + y * ss, ss, wd);
        __m128i h = half8(VSUM());
        if (qpel) {
            /* G or the sample below it, both in the window (row offsets 0 and 1). */
            __m256i g = qpel == 1 ? r2 : r3;
            h = _mm_avg_epu8(h, _mm_packus_epi16(_mm256_castsi256_si128(g), _mm256_extracti128_si256(g, 1)));
        }
        gstore(d + y * ds, ds, wd, h);
    }
}
/* Diagonal quarter samples e, g, p, r: average of the horizontal half sample of row (dy >> 1)
 * and the vertical half sample of column (dx >> 1). */
static inline RT_AVX2 void mc_diag(const uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int ht, int dydx, int wd) {
    int ox = (dydx & 3) >> 1, oy = (dydx >> 3) & 1;
    VWIN_DECL(s + ox, ss, wd);
    for (int y = 0; y < ht; y += RT_STEP(wd)) {
        if (y) VWIN_NEXT(s + y * ss + ox, ss, wd);
        __m128i b = half8(hsum(s + (y + oy) * ss, ss, wd));
        __m128i h = half8(VSUM());
        gstore(d + y * ds, ds, wd, _mm_avg_epu8(b, h));
    }
}
/* j; with avg 1 or 2, averaged with the vertical half sample of column 0 or 1 (i, k). */
static inline RT_AVX2 void mc_j_v(const uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int ht, int avg, int wd) {
    int16_t t[16 * RT_TS + 32];
    vsums(s, ss, ht, wd, t);
    for (int y = 0; y < ht; y += RT_STEP(wd)) {
        __m128i j = j_from_v(t, y, wd);
        if (avg) {
            __m256i v = gloadw(t + y * RT_TS + 2 + (avg - 1), RT_TS, wd);
            j = _mm_avg_epu8(j, half8(v));
        }
        gstore(d + y * ds, ds, wd, j);
    }
}
/* j averaged with the horizontal half sample of row 0 or 1 (f, q). */
static inline RT_AVX2 void mc_j_h(const uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int ht, int avg, int wd) {
    int16_t t[22 * RT_TS + 32];
    hsums(s, ss, ht, wd, t);
    for (int y = 0; y < ht; y += RT_STEP(wd)) {
        __m128i j = j_from_h(t, y, wd);
        __m256i b = gloadw(t + (y + 2 + (avg - 1)) * RT_TS, RT_TS, wd);
        gstore(d + y * ds, ds, wd, _mm_avg_epu8(j, half8(b)));
    }
}

void RT_AVX2 rt_mc_luma_horz_avx2(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t ht, int32_t wd, uint8_t *tmp, int32_t dydx) {
    (void)tmp;
    (void)dydx;
    RT_BY_WIDTH(mc_h, s, d, ss, ds, ht, 0);
}
void RT_AVX2 rt_mc_luma_horz_qpel_avx2(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t ht, int32_t wd, uint8_t *tmp, int32_t dydx) {
    (void)tmp;
    RT_BY_WIDTH(mc_h, s, d, ss, ds, ht, 1 + ((dydx & 3) >> 1));
}
void RT_AVX2 rt_mc_luma_vert_avx2(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t ht, int32_t wd, uint8_t *tmp, int32_t dydx) {
    (void)tmp;
    (void)dydx;
    RT_BY_WIDTH(mc_v, s, d, ss, ds, ht, 0);
}
void RT_AVX2 rt_mc_luma_vert_qpel_avx2(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t ht, int32_t wd, uint8_t *tmp, int32_t dydx) {
    (void)tmp;
    RT_BY_WIDTH(mc_v, s, d, ss, ds, ht, 1 + ((dydx >> 3) & 1));
}
void RT_AVX2 rt_mc_luma_qpel_qpel_avx2(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t ht, int32_t wd, uint8_t *tmp, int32_t dydx) {
    (void)tmp;
    RT_BY_WIDTH(mc_diag, s, d, ss, ds, ht, dydx);
}
void RT_AVX2 rt_mc_luma_hpel_hpel_avx2(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t ht, int32_t wd, uint8_t *tmp, int32_t dydx) {
    (void)tmp;
    (void)dydx;
    RT_BY_WIDTH(mc_j_v, s, d, ss, ds, ht, 0);
}
void RT_AVX2 rt_mc_luma_qpel_hpel_avx2(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t ht, int32_t wd, uint8_t *tmp, int32_t dydx) {
    (void)tmp;
    RT_BY_WIDTH(mc_j_v, s, d, ss, ds, ht, 1 + ((dydx & 3) >> 1));
}
void RT_AVX2 rt_mc_luma_hpel_qpel_avx2(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t ht, int32_t wd, uint8_t *tmp, int32_t dydx) {
    (void)tmp;
    RT_BY_WIDTH(mc_j_h, s, d, ss, ds, ht, 1 + ((dydx >> 3) & 1));
}

/* Chroma sample interpolation (8.4.2.2.2) on libavc's interleaved chroma rows (U V U V ...):
 * out = ((8 - dx)(8 - dy) a + dx (8 - dy) b + (8 - dx) dy c + dx dy d + 32) >> 6, with a, b
 * the sample and its right neighbour (two bytes on) and c, d the same one row down. wd is in
 * chroma samples per plane (row bytes = 2 * wd). The weights sum to 64, so a zero weight
 * drops out exactly: an integer vector is a copy, a vector with dx or dy zero a two-tap
 * filter. Products by pmaddubsw on byte pairs (weights 0..64 fit a signed byte, a pair sums
 * to at most 255 * 64). Reads stay within the rows and bytes the formula uses. */
static inline RT_AVX2 __m256i ld2x16(const uint8_t *p, int32_t s) {
    return _mm256_inserti128_si256(_mm256_castsi128_si256(_mm_loadu_si128((const __m128i *)p)), _mm_loadu_si128((const __m128i *)(p + s)), 1);
}
static inline RT_AVX2 void st2x16(uint8_t *d, int32_t s, __m256i v) {
    _mm_storeu_si128((__m128i *)d, _mm256_castsi256_si128(v));
    _mm_storeu_si128((__m128i *)(d + s), _mm256_extracti128_si256(v, 1));
}
/* (x + 32) >> 6 for two vectors of 16-bit sums, packed to bytes. */
static inline RT_AVX2 __m256i rnd6x2(__m256i lo, __m256i hi) {
    const __m256i r = _mm256_set1_epi16(32);
    return _mm256_packus_epi16(_mm256_srai_epi16(_mm256_add_epi16(lo, r), 6), _mm256_srai_epi16(_mm256_add_epi16(hi, r), 6));
}

/* Rows of 16 bytes (wd 8), two rows per step (one per 128-bit lane). ht is even. */
static inline RT_AVX2 void mc_chroma16(const uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int dx, int dy, int ht) {
    const int A = (8 - dx) * (8 - dy), B = dx * (8 - dy), C = (8 - dx) * dy, D = dx * dy;
    if (!dx && !dy) {
        for (int y = 0; y < ht; y++) _mm_storeu_si128((__m128i *)(d + y * ds), _mm_loadu_si128((const __m128i *)(s + y * ss)));
        return;
    }
    if (!dy) {
        const __m256i w = _mm256_set1_epi16((int16_t)((B << 8) | A));
        for (int y = 0; y < ht; y += 2, s += 2 * ss, d += 2 * ds) {
            __m256i a = ld2x16(s, ss), b = ld2x16(s + 2, ss);
            st2x16(d, ds, rnd6x2(_mm256_maddubs_epi16(_mm256_unpacklo_epi8(a, b), w), _mm256_maddubs_epi16(_mm256_unpackhi_epi8(a, b), w)));
        }
        return;
    }
    if (!dx) {
        const __m256i w = _mm256_set1_epi16((int16_t)((C << 8) | A));
        for (int y = 0; y < ht; y += 2, s += 2 * ss, d += 2 * ds) {
            __m256i a = ld2x16(s, ss), c = ld2x16(s + ss, ss);
            st2x16(d, ds, rnd6x2(_mm256_maddubs_epi16(_mm256_unpacklo_epi8(a, c), w), _mm256_maddubs_epi16(_mm256_unpackhi_epi8(a, c), w)));
        }
        return;
    }
    const __m256i wab = _mm256_set1_epi16((int16_t)((B << 8) | A)), wcd = _mm256_set1_epi16((int16_t)((D << 8) | C));
    /* Horizontal pairs of rows (y, y + 1) in the two lanes, low and high halves of the row. */
    __m256i a = ld2x16(s, ss), b = ld2x16(s + 2, ss);
    __m256i pl = _mm256_unpacklo_epi8(a, b), ph = _mm256_unpackhi_epi8(a, b);
    for (int y = 0; y < ht; y += 2, s += 2 * ss, d += 2 * ds) {
        /* Rows y + 2 and y + 3; the last step reads row ht only (lane 1 repeats it). */
        const uint8_t *n = s + 2 * ss;
        int32_t step = y + 2 < ht ? ss : 0;
        a = ld2x16(n, step);
        b = ld2x16(n + 2, step);
        __m256i nl = _mm256_unpacklo_epi8(a, b), nh = _mm256_unpackhi_epi8(a, b);
        /* Rows (y + 1, y + 2): lane 1 of the current pair and lane 0 of the next. */
        __m256i ql = _mm256_permute2x128_si256(pl, nl, 0x21), qh = _mm256_permute2x128_si256(ph, nh, 0x21);
        __m256i lo = _mm256_add_epi16(_mm256_maddubs_epi16(pl, wab), _mm256_maddubs_epi16(ql, wcd));
        __m256i hi = _mm256_add_epi16(_mm256_maddubs_epi16(ph, wab), _mm256_maddubs_epi16(qh, wcd));
        st2x16(d, ds, rnd6x2(lo, hi));
        pl = nl;
        ph = nh;
    }
}

/* Rows of 8 bytes (wd 4), two rows per step (one per 128-bit lane). Each row is one 16-byte
 * load (as libavc's SSSE3 function reads it) shuffled into the 8 pairs (x, x + 2). ht is even. */
static inline RT_AVX2 void mc_chroma8(const uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int dx, int dy, int ht) {
    const int A = (8 - dx) * (8 - dy), B = dx * (8 - dy), C = (8 - dx) * dy, D = dx * dy;
    if (!dx && !dy) {
        for (int y = 0; y < ht; y++) _mm_storel_epi64((__m128i *)(d + y * ds), _mm_loadl_epi64((const __m128i *)(s + y * ss)));
        return;
    }
    const __m256i pairs = _mm256_setr_epi8(0, 2, 1, 3, 2, 4, 3, 5, 4, 6, 5, 7, 6, 8, 7, 9, 0, 2, 1, 3, 2, 4, 3, 5, 4, 6, 5, 7, 6, 8, 7, 9);
    if (!dx) {
        const __m256i w = _mm256_set1_epi16((int16_t)((C << 8) | A));
        for (int y = 0; y < ht; y += 2, s += 2 * ss, d += 2 * ds) {
            __m256i v = _mm256_maddubs_epi16(_mm256_unpacklo_epi8(ld2x16(s, ss), ld2x16(s + ss, ss)), w);
            v = _mm256_packus_epi16(_mm256_srai_epi16(_mm256_add_epi16(v, _mm256_set1_epi16(32)), 6), v);
            _mm_storel_epi64((__m128i *)d, _mm256_castsi256_si128(v));
            _mm_storel_epi64((__m128i *)(d + ds), _mm256_extracti128_si256(v, 1));
        }
        return;
    }
    const __m256i wab = _mm256_set1_epi16((int16_t)((B << 8) | A)), wcd = _mm256_set1_epi16((int16_t)((D << 8) | C));
    __m256i p = _mm256_shuffle_epi8(ld2x16(s, ss), pairs);
    for (int y = 0; y < ht; y += 2, s += 2 * ss, d += 2 * ds) {
        __m256i v = _mm256_maddubs_epi16(p, wab);
        if (dy) {
            /* Rows y + 2 and y + 3 (the last step: row ht twice). */
            __m256i n = _mm256_shuffle_epi8(ld2x16(s + 2 * ss, y + 2 < ht ? ss : 0), pairs);
            v = _mm256_add_epi16(v, _mm256_maddubs_epi16(_mm256_permute2x128_si256(p, n, 0x21), wcd));
            p = n;
        } else if (y + 2 < ht) {
            p = _mm256_shuffle_epi8(ld2x16(s + 2 * ss, ss), pairs);
        }
        v = _mm256_packus_epi16(_mm256_srai_epi16(_mm256_add_epi16(v, _mm256_set1_epi16(32)), 6), v);
        _mm_storel_epi64((__m128i *)d, _mm256_castsi256_si128(v));
        _mm_storel_epi64((__m128i *)(d + ds), _mm256_extracti128_si256(v, 1));
    }
}

/* libavc's ih264_inter_pred_chroma_ft. 2-wide blocks (4 x 4 luma partitions) in C. */
void RT_AVX2 rt_mc_chroma_avx2(uint8_t *s, uint8_t *d, int32_t ss, int32_t ds, int32_t dx, int32_t dy, int32_t ht, int32_t wd) {
    if (wd == 8 && !(ht & 1)) {
        mc_chroma16(s, d, ss, ds, dx, dy, ht);
        return;
    }
    if (wd == 4 && !(ht & 1)) {
        mc_chroma8(s, d, ss, ds, dx, dy, ht);
        return;
    }
    const int A = (8 - dx) * (8 - dy), B = dx * (8 - dy), C = (8 - dx) * dy, D = dx * dy;
    for (int y = 0; y < ht; y++, s += ss, d += ds)
        for (int x = 0; x < 2 * wd; x++) d[x] = (uint8_t)((A * s[x] + B * s[x + 2] + C * s[x + ss] + D * s[x + ss + 2] + 32) >> 6);
}

#endif
