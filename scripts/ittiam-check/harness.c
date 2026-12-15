/* Part of Retina (MIT). Architecture check (scripts/ittiam-check/check.sh): decode an Annex B stream (an AUD before every access unit) with Retina's
 * libavc/libhevc wrappers and write the pictures as raw yuv420p to stdout.
 * usage: harness avc|avcmt|hevc ARCH(0 generic, 4 neon) THREADS FILE */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include "retina_ittiam.h"
void *rt_avc_mt_open(int k, int arch);
int rt_avc_mt_decode(void *h, const uint8_t *d, size_t n, uint32_t ts, rt_cb cb, void *ctx);
void rt_avc_mt_flush(void *h, rt_cb cb, void *ctx);
void rt_avc_mt_close(void *h);
static long frames;
static void cb(void *ctx, const rt_pic *p) {
    (void)ctx;
    int px = p->depth > 8 ? 2 : 1;
    uint32_t cw = (p->w + 1) / 2, ch = (p->h + 1) / 2;
    for (uint32_t r = 0; r < p->h; r++) fwrite(p->y + (size_t)r * p->sy * px, px, p->w, stdout);
    for (uint32_t r = 0; r < ch; r++) fwrite(p->u + (size_t)r * p->suv * px, px, cw, stdout);
    for (uint32_t r = 0; r < ch; r++) fwrite(p->v + (size_t)r * p->suv * px, px, cw, stdout);
    frames++;
}
static int is_aud(const uint8_t *b, size_t i, size_t n, int hevc) {
    if (i + 4 >= n || b[i] || b[i + 1] || b[i + 2] != 1) return 0;
    return hevc ? ((b[i + 3] >> 1) & 63) == 35 : (b[i + 3] & 31) == 9;
}
int main(int argc, char **argv) {
    if (argc < 5) return 2;
    int hevc = !strcmp(argv[1], "hevc"), mt = !strcmp(argv[1], "avcmt"), arch = atoi(argv[2]), th = atoi(argv[3]);
    FILE *f = fopen(argv[4], "rb");
    if (!f) return 2;
    fseek(f, 0, SEEK_END);
    size_t n = ftell(f);
    fseek(f, 0, SEEK_SET);
    uint8_t *b = malloc(n + 16);
    if (fread(b, 1, n, f) != n) return 2;
    void *d = hevc ? rt_hevc_open(th, arch) : mt ? rt_avc_mt_open(th, arch) : rt_avc_open(th, arch);
    if (!d) return 3;
    size_t start = 0;
    uint32_t ts = 0;
    for (size_t i = 1; i <= n; i++) {
        if (i == n || is_aud(b, i, n, hevc)) {
            /* 00 00 01 found at i: a 4-byte start code begins one byte earlier */
            size_t end = (i < n && i > 0 && b[i - 1] == 0) ? i - 1 : i;
            if (end > start) {
                if (hevc) rt_hevc_decode(d, b + start, end - start, ts, cb, 0);
                else if (mt) rt_avc_mt_decode(d, b + start, end - start, ts, cb, 0);
                else rt_avc_decode(d, b + start, end - start, ts, cb, 0);
                ts++;
            }
            start = end;
        }
    }
    if (hevc) rt_hevc_flush(d, cb, 0), rt_hevc_close(d);
    else if (mt) rt_avc_mt_flush(d, cb, 0), rt_avc_mt_close(d);
    else rt_avc_flush(d, cb, 0), rt_avc_close(d);
    fprintf(stderr, "frames %ld\n", frames);
    return 0;
}
