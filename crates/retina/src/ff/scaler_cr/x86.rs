//! AVX2 and AVX-512 versions of the two passes. They give the same bytes as the scalar code:
//! the horizontal dot products are exact 32-bit sums (`pmaddwd` of zero-extended samples and
//! 16-bit coefficients), and the vertical fast path is `pmulhw` plus a wrapping 16-bit add.

use super::{hrow16_scalar, hrow_scalar, vfast_scalar, Dither, Filter};
use std::arch::x86_64::*;

/// Four horizontal sums of 8 i32 each, reduced to [Σa, Σb, Σc, Σd].
#[inline(always)]
unsafe fn reduce4(a: __m256i, b: __m256i, c: __m256i, d: __m256i) -> __m128i {
    let h = _mm256_hadd_epi32(_mm256_hadd_epi32(a, b), _mm256_hadd_epi32(c, d));
    _mm_add_epi32(_mm256_castsi256_si128(h), _mm256_extracti128_si256::<1>(h))
}

/// Σ src[s..s + pad]·cp[..pad] as 8 partial i32 sums, 16 taps per step (`pad` is a multiple of 8).
#[inline(always)]
unsafe fn dot_avx2(sp: *const u8, cp: *const i16, pad: usize) -> __m256i {
    let mut a = _mm256_setzero_si256();
    let mut j = 0;
    while j + 16 <= pad {
        let x = _mm256_cvtepu8_epi16(_mm_loadu_si128(sp.add(j) as *const __m128i));
        let c = _mm256_loadu_si256(cp.add(j) as *const __m256i);
        a = _mm256_add_epi32(a, _mm256_madd_epi16(x, c));
        j += 16;
    }
    if j < pad {
        let x = _mm_cvtepu8_epi16(_mm_loadl_epi64(sp.add(j) as *const __m128i));
        let c = _mm_loadu_si128(cp.add(j) as *const __m128i);
        a = _mm256_add_epi32(a, _mm256_inserti128_si256::<0>(_mm256_setzero_si256(), _mm_madd_epi16(x, c)));
    }
    a
}

/// The same with 32 taps per step first.
#[inline(always)]
unsafe fn dot_avx512(sp: *const u8, cp: *const i16, pad: usize) -> __m256i {
    let mut z = _mm512_setzero_si512();
    let mut j = 0;
    while j + 32 <= pad {
        let x = _mm512_cvtepu8_epi16(_mm256_loadu_si256(sp.add(j) as *const __m256i));
        let c = _mm512_loadu_si512(cp.add(j) as *const __m512i);
        z = _mm512_add_epi32(z, _mm512_madd_epi16(x, c));
        j += 32;
    }
    let a = _mm256_add_epi32(_mm512_castsi512_si256(z), _mm512_extracti64x4_epi64::<1>(z));
    _mm256_add_epi32(a, dot_avx2(sp.add(j), cp.add(j), pad - j))
}

/// Rows with 4 taps: 8 outputs per step, 4 source bytes each.
#[inline(always)]
unsafe fn hrow4(src: &[u8], f: &Filter, out: &mut [i16]) -> usize {
    let d = out.len();
    let sp = src.as_ptr();
    let order = _mm256_setr_epi32(0, 1, 4, 5, 2, 3, 6, 7);
    let mut i = 0;
    debug_assert!(f.fit4 <= d && f.first[..f.fit4].iter().all(|&x| x + 4 <= src.len()));
    while i + 8 <= f.fit4 {
        let s = &f.first[i..i + 8];
        let mut q = [0i32; 8];
        for (q, &s) in q.iter_mut().zip(s) {
            *q = (sp.add(s) as *const i32).read_unaligned();
        }
        let a = _mm256_cvtepu8_epi16(_mm_loadu_si128(q.as_ptr() as *const __m128i));
        let b = _mm256_cvtepu8_epi16(_mm_loadu_si128(q.as_ptr().add(4) as *const __m128i));
        let ca = _mm256_loadu_si256(f.coef.as_ptr().add(i * 4) as *const __m256i);
        let cb = _mm256_loadu_si256(f.coef.as_ptr().add(i * 4 + 16) as *const __m256i);
        // Lanes [o0 o1 o4 o5 | o2 o3 o6 o7], then in order.
        let h = _mm256_hadd_epi32(_mm256_madd_epi16(a, ca), _mm256_madd_epi16(b, cb));
        let h = _mm256_srai_epi32::<7>(_mm256_permutevar8x32_epi32(h, order));
        let r = _mm_packs_epi32(_mm256_castsi256_si128(h), _mm256_extracti128_si256::<1>(h));
        _mm_storeu_si128(out.as_mut_ptr().add(i) as *mut __m128i, r);
        i += 8;
    }
    i
}

/// A box of 8 equal coefficients `c` over src[8i..8i + 8], for the first `n` outputs:
/// Σ src·c = c·Σ src exactly, and `psadbw` against zero sums 8 bytes. 4 outputs per step.
#[inline(always)]
unsafe fn box8(src: &[u8], c: i16, n: usize, out: &mut [i16]) -> usize {
    let (zero, cv) = (_mm256_setzero_si256(), _mm_set1_epi32(c as i32));
    let pick = _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6);
    let mut i = 0;
    while i + 4 <= n && 8 * i + 32 <= src.len() {
        let sums = _mm256_sad_epu8(_mm256_loadu_si256(src.as_ptr().add(8 * i) as *const __m256i), zero);
        let s4 = _mm256_castsi256_si128(_mm256_permutevar8x32_epi32(sums, pick));
        let r = _mm_srai_epi32::<7>(_mm_mullo_epi32(s4, cv));
        _mm_storel_epi64(out.as_mut_ptr().add(i) as *mut __m128i, _mm_packs_epi32(r, r));
        i += 4;
    }
    i
}

/// Any tap count: 4 outputs per step. `P` is the padded tap count when known at compile time
/// (0: read `f.pad`).
#[inline(always)]
unsafe fn hrow_n<const WIDE: bool, const P: usize>(src: &[u8], f: &Filter, out: &mut [i16]) -> usize {
    let pad = if P == 0 { f.pad } else { P };
    let sp = src.as_ptr();
    let cp = f.cpad.as_ptr();
    debug_assert!(f.fitp <= out.len() && f.first[..f.fitp].iter().all(|&x| x + pad <= src.len()));
    let mut i = 0;
    while i + 4 <= f.fitp {
        let s = f.first.as_ptr().add(i);
        let mut acc = [_mm256_setzero_si256(); 4];
        for (k, a) in acc.iter_mut().enumerate() {
            let (x, c) = (sp.add(*s.add(k)), cp.add((i + k) * pad));
            *a = if WIDE { dot_avx512(x, c, pad) } else { dot_avx2(x, c, pad) };
        }
        let r = reduce4(acc[0], acc[1], acc[2], acc[3]);
        let r = _mm_packs_epi32(_mm_srai_epi32::<7>(r), _mm_setzero_si128());
        _mm_storel_epi64(out.as_mut_ptr().add(i) as *mut __m128i, r);
        i += 4;
    }
    i
}

/// `hrow_n` with the common padded tap counts unrolled.
#[inline(always)]
unsafe fn hrow_any<const WIDE: bool>(src: &[u8], f: &Filter, out: &mut [i16]) -> usize {
    match f.pad {
        8 => hrow_n::<WIDE, 8>(src, f, out),
        16 => hrow_n::<WIDE, 16>(src, f, out),
        24 => hrow_n::<WIDE, 24>(src, f, out),
        32 => hrow_n::<WIDE, 32>(src, f, out),
        40 => hrow_n::<WIDE, 40>(src, f, out),
        48 => hrow_n::<WIDE, 48>(src, f, out),
        _ => hrow_n::<WIDE, 0>(src, f, out),
    }
}

/// The horizontal pass of one row with AVX2.
///
/// # Safety
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn hrow_avx2(src: &[u8], f: &Filter, out: &mut [i16]) {
    let done = if let Some((c, n)) = f.box8 {
        box8(src, c, n, out)
    } else if f.taps == 4 {
        hrow4(src, f, out)
    } else {
        hrow_any::<false>(src, f, out)
    };
    hrow_scalar(src, f, out, done);
}

/// The horizontal pass of one row with AVX-512 for long filters.
///
/// # Safety
/// The CPU must support AVX2, AVX-512F and AVX-512BW.
#[target_feature(enable = "avx2,avx512f,avx512bw")]
pub(super) unsafe fn hrow_avx512(src: &[u8], f: &Filter, out: &mut [i16]) {
    let done = if let Some((c, n)) = f.box8 {
        box8(src, c, n, out)
    } else if f.taps == 4 {
        hrow4(src, f, out)
    } else if f.pad >= 32 {
        hrow_any::<true>(src, f, out)
    } else {
        hrow_any::<false>(src, f, out)
    };
    hrow_scalar(src, f, out, done);
}

/// Dot products over 16-bit samples (zero-extended 8-bit rows, or 9 to 12-bit ones, which fit
/// `pmaddwd`'s signed lanes): Σ src·c >> `count`, 4 outputs per step.
#[inline(always)]
unsafe fn w16_n<const P: usize>(src: &[u16], f: &Filter, out: &mut [i16], count: __m128i) -> usize {
    let pad = if P == 0 { f.pad } else { P };
    let (sp, cp) = (src.as_ptr(), f.cpad.as_ptr());
    debug_assert!(f.fitp <= out.len() && f.first[..f.fitp].iter().all(|&x| x + pad <= src.len()));
    let mut i = 0;
    while i + 4 <= f.fitp {
        let s = f.first.as_ptr().add(i);
        let mut acc = [_mm256_setzero_si256(); 4];
        for (k, a) in acc.iter_mut().enumerate() {
            let (x, c) = (sp.add(*s.add(k)), cp.add((i + k) * pad));
            let mut j = 0;
            while j + 16 <= pad {
                let v = _mm256_madd_epi16(_mm256_loadu_si256(x.add(j) as *const __m256i), _mm256_loadu_si256(c.add(j) as *const __m256i));
                *a = _mm256_add_epi32(*a, v);
                j += 16;
            }
            if j < pad {
                let v = _mm_madd_epi16(_mm_loadu_si128(x.add(j) as *const __m128i), _mm_loadu_si128(c.add(j) as *const __m128i));
                *a = _mm256_add_epi32(*a, _mm256_inserti128_si256::<0>(_mm256_setzero_si256(), v));
            }
        }
        let r = reduce4(acc[0], acc[1], acc[2], acc[3]);
        let r = _mm_packs_epi32(_mm_sra_epi32(r, count), _mm_setzero_si128());
        _mm_storel_epi64(out.as_mut_ptr().add(i) as *mut __m128i, r);
        i += 4;
    }
    i
}

#[inline(always)]
unsafe fn w16_any(src: &[u16], f: &Filter, out: &mut [i16], shift: u32) -> usize {
    let count = _mm_cvtsi32_si128(shift as i32);
    match f.pad {
        8 => w16_n::<8>(src, f, out, count),
        16 => w16_n::<16>(src, f, out, count),
        24 => w16_n::<24>(src, f, out, count),
        32 => w16_n::<32>(src, f, out, count),
        40 => w16_n::<40>(src, f, out, count),
        48 => w16_n::<48>(src, f, out, count),
        _ => w16_n::<0>(src, f, out, count),
    }
}

/// `w16_n` with 32 taps per AVX-512 step first (filters of 32 taps or more: downscales by 8
/// or more). The same exact 32-bit sums, added in another order (integer addition).
#[inline(always)]
unsafe fn w16_n512<const P: usize>(src: &[u16], f: &Filter, out: &mut [i16], count: __m128i) -> usize {
    let pad = if P == 0 { f.pad } else { P };
    let (sp, cp) = (src.as_ptr(), f.cpad.as_ptr());
    debug_assert!(f.fitp <= out.len() && f.first[..f.fitp].iter().all(|&x| x + pad <= src.len()));
    let mut i = 0;
    while i + 4 <= f.fitp {
        let s = f.first.as_ptr().add(i);
        let mut acc = [_mm256_setzero_si256(); 4];
        for (k, a) in acc.iter_mut().enumerate() {
            let (x, c) = (sp.add(*s.add(k)), cp.add((i + k) * pad));
            let mut z = _mm512_setzero_si512();
            let mut j = 0;
            while j + 32 <= pad {
                z = _mm512_add_epi32(z, _mm512_madd_epi16(_mm512_loadu_si512(x.add(j) as *const __m512i), _mm512_loadu_si512(c.add(j) as *const __m512i)));
                j += 32;
            }
            *a = _mm256_add_epi32(_mm512_castsi512_si256(z), _mm512_extracti64x4_epi64::<1>(z));
            if j + 16 <= pad {
                let v = _mm256_madd_epi16(_mm256_loadu_si256(x.add(j) as *const __m256i), _mm256_loadu_si256(c.add(j) as *const __m256i));
                *a = _mm256_add_epi32(*a, v);
                j += 16;
            }
            if j < pad {
                let v = _mm_madd_epi16(_mm_loadu_si128(x.add(j) as *const __m128i), _mm_loadu_si128(c.add(j) as *const __m128i));
                *a = _mm256_add_epi32(*a, _mm256_inserti128_si256::<0>(_mm256_setzero_si256(), v));
            }
        }
        let r = reduce4(acc[0], acc[1], acc[2], acc[3]);
        let r = _mm_packs_epi32(_mm_sra_epi32(r, count), _mm_setzero_si128());
        _mm_storel_epi64(out.as_mut_ptr().add(i) as *mut __m128i, r);
        i += 4;
    }
    i
}

/// Deep rows with 4 taps (upscales and small downscales): 8 outputs per step, the 4 samples
/// of each read as one 64-bit word, as `hrow4` does for bytes.
#[inline(always)]
unsafe fn w16_4(src: &[u16], f: &Filter, out: &mut [i16], count: __m128i) -> usize {
    let d = out.len();
    let sp = src.as_ptr();
    let order = _mm256_setr_epi32(0, 1, 4, 5, 2, 3, 6, 7);
    let mut i = 0;
    debug_assert!(f.fit4 <= d && f.first[..f.fit4].iter().all(|&x| x + 4 <= src.len()));
    while i + 8 <= f.fit4 {
        let s = &f.first[i..i + 8];
        let q = |k: usize| (sp.add(s[k]) as *const i64).read_unaligned();
        let a = _mm256_setr_epi64x(q(0), q(1), q(2), q(3));
        let b = _mm256_setr_epi64x(q(4), q(5), q(6), q(7));
        let ca = _mm256_loadu_si256(f.coef.as_ptr().add(i * 4) as *const __m256i);
        let cb = _mm256_loadu_si256(f.coef.as_ptr().add(i * 4 + 16) as *const __m256i);
        // Lanes [o0 o1 o4 o5 | o2 o3 o6 o7], then in order.
        let h = _mm256_hadd_epi32(_mm256_madd_epi16(a, ca), _mm256_madd_epi16(b, cb));
        let h = _mm256_sra_epi32(_mm256_permutevar8x32_epi32(h, order), count);
        let r = _mm_packs_epi32(_mm256_castsi256_si128(h), _mm256_extracti128_si256::<1>(h));
        _mm_storeu_si128(out.as_mut_ptr().add(i) as *mut __m128i, r);
        i += 8;
    }
    i
}

/// The horizontal pass of one row of 9 to 12-bit samples: Σ src·c >> `shift`.
///
/// # Safety
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn hrow16_avx2(src: &[u16], f: &Filter, out: &mut [i16], shift: u32) {
    let done = if f.taps == 4 { w16_4(src, f, out, _mm_cvtsi32_si128(shift as i32)) } else { w16_any(src, f, out, shift) };
    hrow16_scalar(src, f, out, shift, done);
}

/// The same with AVX-512 for filters of 32 taps or more.
///
/// # Safety
/// The CPU must support AVX2, AVX-512F and AVX-512BW.
#[target_feature(enable = "avx2,avx512f,avx512bw")]
pub(super) unsafe fn hrow16_avx512(src: &[u16], f: &Filter, out: &mut [i16], shift: u32) {
    let count = _mm_cvtsi32_si128(shift as i32);
    let done = match f.pad {
        _ if f.taps == 4 => w16_4(src, f, out, count),
        32 => w16_n512::<32>(src, f, out, count),
        40 => w16_n512::<40>(src, f, out, count),
        48 => w16_n512::<48>(src, f, out, count),
        64 => w16_n512::<64>(src, f, out, count),
        p if p > 32 => w16_n512::<0>(src, f, out, count),
        _ => w16_any(src, f, out, shift),
    };
    hrow16_scalar(src, f, out, shift, done);
}

/// The fast vertical path (16-bit accumulator of `pmulhw` products) over a whole row.
///
/// # Safety
/// The CPU must support AVX2, and `r + out.len() <= tmp.len()` for every `r` in `rows`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn vfast_avx2(tmp: &[i16], rows: &[usize], c: &[i16], st: &Dither, out: &mut [u8]) {
    let w = out.len();
    // Column x takes st[x % 8]; every step starts at a multiple of 8.
    let start8 = _mm_loadu_si128(st.as_ptr() as *const __m128i);
    let start = _mm256_set_m128i(start8, start8);
    let tp = tmp.as_ptr();
    let mut x = 0;
    while x + 32 <= w {
        let (mut a0, mut a1) = (start, start);
        for (&r, &cj) in rows.iter().zip(c) {
            if cj == 0 {
                continue;
            }
            let cv = _mm256_set1_epi16(cj);
            let p = tp.add(r + x);
            a0 = _mm256_add_epi16(a0, _mm256_mulhi_epi16(_mm256_loadu_si256(p as *const __m256i), cv));
            a1 = _mm256_add_epi16(a1, _mm256_mulhi_epi16(_mm256_loadu_si256(p.add(16) as *const __m256i), cv));
        }
        let b = _mm256_packus_epi16(_mm256_srai_epi16::<3>(a0), _mm256_srai_epi16::<3>(a1));
        let b = _mm256_permute4x64_epi64::<0b11_01_10_00>(b);
        _mm256_storeu_si256(out.as_mut_ptr().add(x) as *mut __m256i, b);
        x += 32;
    }
    while x + 8 <= w {
        let mut a = start8;
        for (&r, &cj) in rows.iter().zip(c) {
            if cj == 0 {
                continue;
            }
            let t = _mm_loadu_si128(tp.add(r + x) as *const __m128i);
            a = _mm_add_epi16(a, _mm_mulhi_epi16(t, _mm_set1_epi16(cj)));
        }
        let b = _mm_packus_epi16(_mm_srai_epi16::<3>(a), _mm_setzero_si128());
        _mm_storel_epi64(out.as_mut_ptr().add(x) as *mut __m128i, b);
        x += 8;
    }
    vfast_scalar(tmp, rows, c, st, out, x);
}
