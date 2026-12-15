/* Retina's C wrappers over libavc and libhevc. Part of Retina (MIT). */
#ifndef RETINA_ITTIAM_H
#define RETINA_ITTIAM_H
#include <stddef.h>
#include <stdint.h>

/* One decoded picture, 8-bit 4:2:0 planar; valid during the callback only. */
typedef struct {
    const uint8_t *y, *u, *v;
    uint32_t w, h, sy, suv;
    uint32_t ts;
    /* 8: one byte per sample; 9 to 16: two bytes (native endian), strides in samples. */
    uint32_t depth;
} rt_pic;

typedef void (*rt_cb)(void *ctx, const rt_pic *p);

enum { RT_ARCH_GENERIC = 0, RT_ARCH_SSSE3 = 1, RT_ARCH_SSE42 = 2, RT_ARCH_AVX2 = 3, RT_ARCH_NEON = 4 };

/* The decoders' processor value for a Retina level: on AArch64 NEON (the build's assembly or,
 * on macOS, the C the selectors keep) unless the generic C is asked for. */
#if defined(ARMV8)
#define RT_AVC_ARCH(a) ((a) == RT_ARCH_GENERIC ? ARCH_ARM_NONEON : ARCH_ARMV8_GENERIC)
#define RT_HEVC_ARCH(a) RT_AVC_ARCH(a)
#else
#define RT_AVC_ARCH(a) ((a) == RT_ARCH_AVX2 ? ARCH_X86_AVX2 : (a) == RT_ARCH_SSE42 ? ARCH_X86_SSE42 : (a) == RT_ARCH_SSSE3 ? ARCH_X86_SSSE3 : ARCH_X86_GENERIC)
#define RT_HEVC_ARCH(a) ((a) == RT_ARCH_AVX2 ? ARCH_X86_SSE42 : (a) == RT_ARCH_SSE42 ? ARCH_X86_SSE42 : (a) == RT_ARCH_SSSE3 ? ARCH_X86_SSSE3 : ARCH_X86_GENERIC)
#endif

void *rt_avc_open(int cores, int arch);
int rt_avc_decode(void *d, const uint8_t *data, size_t len, uint32_t ts, rt_cb cb, void *ctx);
void rt_avc_flush(void *d, rt_cb cb, void *ctx);
void rt_avc_close(void *d);
void rt_avc_avx2(void *d, uint32_t mask);

void *rt_hevc_open(int cores, int arch);
int rt_hevc_decode(void *d, const uint8_t *data, size_t len, uint32_t ts, rt_cb cb, void *ctx);
void rt_hevc_flush(void *d, rt_cb cb, void *ctx);
void rt_hevc_close(void *d);
void rt_hevc_release(void *d, const uint8_t *y);
void rt_hevc_set_reads(void *d, int reads);
void rt_hevc_set_async(void *d, int nsets, int async);
#endif
