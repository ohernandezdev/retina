/* Retina's AVX2 kernels for libavc against libavc's C functions: random inputs shaped to
 * reach every branch, compared sample for sample, then timed. Part of Retina (MIT).
 * Build and run: scripts/avc-kernels/run.sh */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include "ih264_typedefs.h"
#include "ih264_deblk_edge_filters.h"
#include "ih264_inter_pred_filters.h"
#include "retina_avc_simd.h"

static uint64_t rs = 88172645463325252ull;
static inline uint32_t rnd(void) {
    rs ^= rs << 13;
    rs ^= rs >> 7;
    rs ^= rs << 17;
    return (uint32_t)(rs >> 11);
}

#define W 64
#define H 48
static uint8_t A[W * H], B[W * H];

/* A block of smooth content with steps and noise of a random size, so the filter conditions
 * (|p0 - q0| < alpha ...) come out both ways. */
static void fill(uint8_t *p) {
    int base = rnd() % 256, noise = 1 + rnd() % (rnd() % 4 == 0 ? 255 : 12), step = rnd() % 3 == 0 ? (int)(rnd() % 80) - 40 : 0;
    int extreme = rnd() % 8 == 0;
    for (int y = 0; y < H; y++)
        for (int x = 0; x < W; x++) {
            int v = base + (int)(rnd() % noise) - noise / 2 + (x >= W / 2 ? step : 0) + (y >= H / 2 ? step : 0);
            if (extreme) v = rnd() % 2 ? 0 : 255;
            p[y * W + x] = (uint8_t)(v < 0 ? 0 : v > 255 ? 255 : v);
        }
}

static uint32_t rand_bs(void) {
    uint32_t bs = 0;
    for (int i = 0; i < 4; i++) {
        uint32_t b = rnd() % 16 == 0 ? rnd() % 5 : rnd() % 4;
        bs = bs << 8 | b;
    }
    return bs;
}

static int check(const char *name, int n, void (*one)(int)) {
    int bad = 0;
    for (int i = 0; i < n; i++) {
        fill(A);
        memcpy(B, A, sizeof A);
        one(i);
        if (memcmp(A, B, sizeof A)) {
            if (bad++ < 3) {
                for (int k = 0; k < W * H; k++)
                    if (A[k] != B[k]) {
                        printf("  %s: case %d first diff at x=%d y=%d ref=%d got=%d\n", name, i, k % W, k / W, A[k], B[k]);
                        break;
                    }
            }
        }
    }
    printf("%-28s %d cases, %d differ\n", name, n, bad);
    return bad;
}

static uint8_t tab[8], tab2[8];
static int alpha, beta, alpha2, beta2;
static uint32_t bs;
static void params(void) {
    for (int i = 0; i < 8; i++) {
        tab[i] = rnd() % 26;
        tab2[i] = rnd() % 26;
    }
    alpha = rnd() % 8 == 0 ? (int)(rnd() % 256) : (int)(rnd() % 64);
    beta = rnd() % 8 == 0 ? (int)(rnd() % 19) : (int)(rnd() % 12);
    alpha2 = rnd() % 64;
    beta2 = rnd() % 12;
    bs = rand_bs();
}

#define OFS (16 * W + 16)
static void t_luma_horz(int i) { (void)i; params(); ih264_deblk_luma_horz_bslt4(A + OFS, W, alpha, beta, bs, tab); rt_deblk_luma_horz_bslt4_avx2(B + OFS, W, alpha, beta, bs, tab); }
static void t_luma_vert(int i) { (void)i; params(); ih264_deblk_luma_vert_bslt4(A + OFS, W, alpha, beta, bs, tab); rt_deblk_luma_vert_bslt4_avx2(B + OFS, W, alpha, beta, bs, tab); }
static void t_chroma_horz(int i) {
    (void)i;
    params();
    ih264_deblk_chroma_horz_bslt4(A + OFS, W, alpha, beta, alpha2, beta2, bs, tab, tab2);
    rt_deblk_chroma_horz_bslt4_avx2(B + OFS, W, alpha, beta, alpha2, beta2, bs, tab, tab2);
}
static void t_chroma_vert(int i) {
    (void)i;
    params();
    ih264_deblk_chroma_vert_bslt4(A + OFS, W, alpha, beta, alpha2, beta2, bs, tab, tab2);
    rt_deblk_chroma_vert_bslt4_avx2(B + OFS, W, alpha, beta, alpha2, beta2, bs, tab, tab2);
}

static ih264_inter_pred_chroma_ft *rt_mc_chroma_fn;
#define rt_mc_chroma rt_mc_chroma_fn
static void t_chroma_mc(int i) {
    (void)i;
    static const int wds[3] = {2, 4, 8};
    int wd = wds[rnd() % 3], ht = wd == 2 ? 2 << (rnd() % 2) : wd == 4 ? 2 << (rnd() % 3) : 4 << (rnd() % 2);
    int dx = rnd() % 8, dy = rnd() % 8;
    uint8_t *src = A + 8 * W + 8 + (rnd() % 8);
    ih264_inter_pred_chroma(src, A + 2 * W + 40, W, W, dx, dy, ht, wd);
    rt_mc_chroma(B + 8 * W + 8 + (src - A - 8 * W - 8), B + 2 * W + 40, W, W, dx, dy, ht, wd);
}
/* Every luma position, width and height against libavc's C table. */
static ih264_inter_pred_luma_ft *const c_luma[16] = {
    ih264_inter_pred_luma_copy, ih264_inter_pred_luma_horz_qpel, ih264_inter_pred_luma_horz, ih264_inter_pred_luma_horz_qpel,
    ih264_inter_pred_luma_vert_qpel, ih264_inter_pred_luma_horz_qpel_vert_qpel, ih264_inter_pred_luma_horz_hpel_vert_qpel,
    ih264_inter_pred_luma_horz_qpel_vert_qpel, ih264_inter_pred_luma_vert, ih264_inter_pred_luma_horz_qpel_vert_hpel,
    ih264_inter_pred_luma_horz_hpel_vert_hpel, ih264_inter_pred_luma_horz_qpel_vert_hpel, ih264_inter_pred_luma_vert_qpel,
    ih264_inter_pred_luma_horz_qpel_vert_qpel, ih264_inter_pred_luma_horz_hpel_vert_qpel, ih264_inter_pred_luma_horz_qpel_vert_qpel};
static ih264_inter_pred_luma_ft *const rt_luma[16] = {
    ih264_inter_pred_luma_copy, rt_mc_luma_horz_qpel_avx2, rt_mc_luma_horz_avx2, rt_mc_luma_horz_qpel_avx2,
    rt_mc_luma_vert_qpel_avx2, rt_mc_luma_qpel_qpel_avx2, rt_mc_luma_hpel_qpel_avx2, rt_mc_luma_qpel_qpel_avx2,
    rt_mc_luma_vert_avx2, rt_mc_luma_qpel_hpel_avx2, rt_mc_luma_hpel_hpel_avx2, rt_mc_luma_qpel_hpel_avx2,
    rt_mc_luma_vert_qpel_avx2, rt_mc_luma_qpel_qpel_avx2, rt_mc_luma_hpel_qpel_avx2, rt_mc_luma_qpel_qpel_avx2};
static ih264_inter_pred_luma_ft *const ssse3_luma[16] = {
    ih264_inter_pred_luma_copy_ssse3, ih264_inter_pred_luma_horz_qpel_ssse3, ih264_inter_pred_luma_horz_ssse3, ih264_inter_pred_luma_horz_qpel_ssse3,
    ih264_inter_pred_luma_vert_qpel_ssse3, ih264_inter_pred_luma_horz_qpel_vert_qpel_ssse3, ih264_inter_pred_luma_horz_hpel_vert_qpel_ssse3,
    ih264_inter_pred_luma_horz_qpel_vert_qpel_ssse3, ih264_inter_pred_luma_vert_ssse3, ih264_inter_pred_luma_horz_qpel_vert_hpel_ssse3,
    ih264_inter_pred_luma_horz_hpel_vert_hpel_ssse3, ih264_inter_pred_luma_horz_qpel_vert_hpel_ssse3, ih264_inter_pred_luma_vert_qpel_ssse3,
    ih264_inter_pred_luma_horz_qpel_vert_qpel_ssse3, ih264_inter_pred_luma_horz_hpel_vert_qpel_ssse3, ih264_inter_pred_luma_horz_qpel_vert_qpel_ssse3};
static uint8_t tmpbuf[4096] __attribute__((aligned(32)));
static int luma_dydx = -1;
static void t_luma_mc(int i) {
    (void)i;
    static const int sz[3] = {4, 8, 16};
    int wd = sz[rnd() % 3], ht = sz[rnd() % 3];
    int dydx = luma_dydx >= 0 ? luma_dydx : (int)(rnd() % 16);
    int ox = 8 + rnd() % 8, oy = 8 + rnd() % 4;
    /* Destination outside the source rows read (rows 0..5). */
    c_luma[dydx](A + oy * W + ox, A + 2 + 0 * W, W, W, ht, wd, tmpbuf, dydx);
    rt_luma[dydx](B + oy * W + ox, B + 2 + 0 * W, W, W, ht, wd, tmpbuf, dydx);
}
static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec * 1e-9;
}

typedef void luma_fn(UWORD8 *, WORD32, WORD32, WORD32, UWORD32, const UWORD8 *);
typedef void chroma_fn(UWORD8 *, WORD32, WORD32, WORD32, WORD32, WORD32, UWORD32, const UWORD8 *, const UWORD8 *);
static void time_luma(const char *name, luma_fn *f) {
    fill(A);
    for (int i = 0; i < 8; i++) tab[i] = 4;
    double t0 = now();
    for (int i = 0; i < 2000000; i++) f(A + OFS, W, 40, 6, 0x02020202, tab);
    double t1 = now();
    /* Independent calls: 8 edges 4 samples apart in a 64-wide block, no output feeds an input
     * within a round (throughput). */
    for (int i = 0; i < 250000; i++)
        for (int e = 0; e < 8; e++) f(A + 8 * W + 4 + (e & 1) * 32 + (e >> 1) * 8 * W * 0 + (e >> 1) * 4, W, 40, 6, 0x02020202, tab);
    printf("  %-34s %6.2f ns/call dependent, %6.2f mixed\n", name, (t1 - t0) / 2000000 * 1e9, (now() - t1) / 2000000 * 1e9);
}
static void time_chroma(const char *name, chroma_fn *f) {
    fill(A);
    for (int i = 0; i < 8; i++) tab[i] = tab2[i] = 4;
    double t0 = now();
    for (int i = 0; i < 2000000; i++) f(A + OFS, W, 40, 6, 40, 6, 0x02020202, tab, tab2);
    printf("  %-34s %6.2f ns/call\n", name, (now() - t0) / 2000000 * 1e9);
}

int main(int argc, char **argv) {
    int n = argc > 1 ? atoi(argv[1]) : 1000000;
    int bad = 0;
    bad += check("deblk_luma_horz_bslt4", n, t_luma_horz);
    bad += check("deblk_luma_vert_bslt4", n, t_luma_vert);
    bad += check("deblk_chroma_horz_bslt4", n, t_chroma_horz);
    bad += check("deblk_chroma_vert_bslt4", n, t_chroma_vert);
    rt_mc_chroma_fn = ih264_inter_pred_chroma_avx2;
    bad += check("upstream inter_pred_chroma_avx2", n, t_chroma_mc);
    rt_mc_chroma_fn = rt_mc_chroma_avx2;
    bad += check("mc_chroma retina avx2", n, t_chroma_mc);
    for (int i = 0; i < 16; i++) rt_mc_luma_set_fallback(i, ssse3_luma[i]);
    for (luma_dydx = 1; luma_dydx < 16; luma_dydx++) {
        char nm[40];
        snprintf(nm, sizeof nm, "mc_luma dydx=%d", luma_dydx);
        bad += check(nm, n / 4, t_luma_mc);
    }
    printf("timing:\n");
    {
        static const int sz[3] = {4, 8, 16};
        for (int dydx = 1; dydx < 16; dydx++) {
            if (dydx == 3 || dydx == 7 || dydx == 11 || dydx == 12 || dydx == 13 || dydx == 14 || dydx == 15) continue;
            for (int k = 0; k < 3; k += 1) {
                int wd = sz[k], ht = sz[k];
                fill(A);
                double t0 = now();
                for (int i = 0; i < 300000; i++) ssse3_luma[dydx](A + 12 * W + 12 + (i & 3), A + 30 * W + 8, W, W, ht, wd, tmpbuf, dydx);
                double t1 = now();
                for (int i = 0; i < 300000; i++) rt_luma[dydx](A + 12 * W + 12 + (i & 3), A + 30 * W + 8, W, W, ht, wd, tmpbuf, dydx);
                double t2 = now();
                printf("  mc dydx=%2d %2dx%-2d ssse3 %6.1f ns  retina %6.1f ns\n", dydx, wd, ht, (t1 - t0) / 300000 * 1e9, (t2 - t1) / 300000 * 1e9);
            }
        }
    }
    {
        /* Chroma MC per block size and kind of vector (integer, one axis, both). */
        static const int sz[3][2] = {{8, 8}, {8, 4}, {4, 4}};
        static const int v[4][2] = {{0, 0}, {3, 0}, {0, 5}, {3, 5}};
        for (int k = 0; k < 3; k++)
            for (int m = 0; m < 4; m++) {
                int wd = sz[k][0], ht = sz[k][1], dx = v[m][0], dy = v[m][1];
                fill(A);
                /* Fastest of 15 rounds of 100000 calls each (a loaded host). */
                double best[2] = {1e9, 1e9};
                for (int r = 0; r < 15; r++) {
                    double t0 = now();
                    for (int i = 0; i < 100000; i++) ih264_inter_pred_chroma_ssse3(A + 12 * W + 12 + 2 * (i & 3), A + 30 * W + 8, W, W, dx, dy, ht, wd);
                    double t1 = now();
                    for (int i = 0; i < 100000; i++) rt_mc_chroma_avx2(A + 12 * W + 12 + 2 * (i & 3), A + 30 * W + 8, W, W, dx, dy, ht, wd);
                    double t2 = now();
                    if (t1 - t0 < best[0]) best[0] = t1 - t0;
                    if (t2 - t1 < best[1]) best[1] = t2 - t1;
                }
                printf("  mc_chroma %dx%d dx=%d dy=%d ssse3 %5.1f ns  retina %5.1f ns\n", wd, ht, dx, dy, best[0] * 1e4, best[1] * 1e4);
            }
    }
    time_luma("luma_vert_bslt4 C", ih264_deblk_luma_vert_bslt4);
    time_luma("luma_vert_bslt4 ssse3", ih264_deblk_luma_vert_bslt4_ssse3);
    time_luma("luma_vert_bslt4 retina avx2", rt_deblk_luma_vert_bslt4_avx2);
    time_luma("luma_horz_bslt4 ssse3", ih264_deblk_luma_horz_bslt4_ssse3);
    time_luma("luma_horz_bslt4 retina avx2", rt_deblk_luma_horz_bslt4_avx2);
    time_chroma("chroma_vert_bslt4 ssse3", ih264_deblk_chroma_vert_bslt4_ssse3);
    time_chroma("chroma_vert_bslt4 retina avx2", rt_deblk_chroma_vert_bslt4_avx2);
    time_chroma("chroma_horz_bslt4 ssse3", ih264_deblk_chroma_horz_bslt4_ssse3);
    time_chroma("chroma_horz_bslt4 retina avx2", rt_deblk_chroma_horz_bslt4_avx2);
    printf("%s\n", bad ? "FAIL" : "PASS");
    return bad != 0;
}
