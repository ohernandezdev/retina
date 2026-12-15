//! NEON versions of the two passes, byte-identical to the scalar code: exact 32-bit dot
//! products (`smlal` of zero-extended samples and 16-bit coefficients) horizontally, and the
//! top halves of the 32-bit products added with a wrapping 16-bit add vertically.

use super::{hrow16_scalar, hrow_scalar, vfast_scalar, Dither, Filter};
use std::arch::aarch64::*;

/// Σ src[s..s + pad]·cp[..pad] as 4 partial i32 sums, 8 taps per step (`pad` is a multiple of 8).
#[inline(always)]
unsafe fn dot(sp: *const u8, cp: *const i16, pad: usize) -> int32x4_t {
    let mut a0 = vdupq_n_s32(0);
    let mut a1 = vdupq_n_s32(0);
    let mut j = 0;
    while j + 16 <= pad {
        let b = vld1q_u8(sp.add(j));
        let x0 = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(b)));
        let x1 = vreinterpretq_s16_u16(vmovl_high_u8(b));
        let c0 = vld1q_s16(cp.add(j));
        let c1 = vld1q_s16(cp.add(j + 8));
        a0 = vmlal_s16(a0, vget_low_s16(x0), vget_low_s16(c0));
        a1 = vmlal_high_s16(a1, x0, c0);
        a0 = vmlal_s16(a0, vget_low_s16(x1), vget_low_s16(c1));
        a1 = vmlal_high_s16(a1, x1, c1);
        j += 16;
    }
    if j < pad {
        let x = vreinterpretq_s16_u16(vmovl_u8(vld1_u8(sp.add(j))));
        let c = vld1q_s16(cp.add(j));
        a0 = vmlal_s16(a0, vget_low_s16(x), vget_low_s16(c));
        a1 = vmlal_high_s16(a1, x, c);
    }
    vaddq_s32(a0, a1)
}

/// A box of 8 equal coefficients `c` over src[8i..8i + 8], for the first `n` outputs:
/// Σ src·c = c·Σ src exactly. 4 outputs per step.
#[inline(always)]
unsafe fn box8(src: &[u8], c: i16, n: usize, out: &mut [i16]) -> usize {
    let mut i = 0;
    while i + 4 <= n && 8 * i + 32 <= src.len() {
        let a = vpaddlq_u16(vpaddlq_u8(vld1q_u8(src.as_ptr().add(8 * i))));
        let b = vpaddlq_u16(vpaddlq_u8(vld1q_u8(src.as_ptr().add(8 * i + 16))));
        let s4 = vreinterpretq_s32_u32(vpaddq_u32(a, b));
        let r = vshrq_n_s32::<7>(vmulq_n_s32(s4, c as i32));
        vst1_s16(out.as_mut_ptr().add(i), vqmovn_s32(r));
        i += 4;
    }
    i
}

/// Rows with 4 taps: 4 outputs per step, 4 source bytes each.
#[inline(always)]
unsafe fn hrow4(src: &[u8], f: &Filter, out: &mut [i16]) -> usize {
    let ld = |s: usize| u32::from_le_bytes([src[s], src[s + 1], src[s + 2], src[s + 3]]);
    let mut i = 0;
    while i + 4 <= f.fit4 {
        let s = &f.first[i..i + 4];
        let lo = vcreate_u8(ld(s[0]) as u64 | (ld(s[1]) as u64) << 32);
        let hi = vcreate_u8(ld(s[2]) as u64 | (ld(s[3]) as u64) << 32);
        let x0 = vreinterpretq_s16_u16(vmovl_u8(lo));
        let x1 = vreinterpretq_s16_u16(vmovl_u8(hi));
        let c0 = vld1q_s16(f.coef.as_ptr().add(i * 4));
        let c1 = vld1q_s16(f.coef.as_ptr().add(i * 4 + 8));
        // [o0 o0 o1 o1] and [o2 o2 o3 o3] halves, then pairwise sums.
        let p0 = vpaddq_s32(vmull_s16(vget_low_s16(x0), vget_low_s16(c0)), vmull_high_s16(x0, c0));
        let p1 = vpaddq_s32(vmull_s16(vget_low_s16(x1), vget_low_s16(c1)), vmull_high_s16(x1, c1));
        let r = vpaddq_s32(p0, p1);
        vst1_s16(out.as_mut_ptr().add(i), vqmovn_s32(vshrq_n_s32::<7>(r)));
        i += 4;
    }
    i
}

/// Any tap count: 4 outputs per step.
#[inline(always)]
unsafe fn hrow_n(src: &[u8], f: &Filter, out: &mut [i16]) -> usize {
    let pad = f.pad;
    let sp = src.as_ptr();
    let cp = f.cpad.as_ptr();
    let mut i = 0;
    while i + 4 <= f.fitp {
        let s = &f.first[i..i + 4];
        let d0 = dot(sp.add(s[0]), cp.add(i * pad), pad);
        let d1 = dot(sp.add(s[1]), cp.add((i + 1) * pad), pad);
        let d2 = dot(sp.add(s[2]), cp.add((i + 2) * pad), pad);
        let d3 = dot(sp.add(s[3]), cp.add((i + 3) * pad), pad);
        let ab = vpaddq_s32(d0, d1);
        let cd = vpaddq_s32(d2, d3);
        let r = vpaddq_s32(ab, cd);
        vst1_s16(out.as_mut_ptr().add(i), vqmovn_s32(vshrq_n_s32::<7>(r)));
        i += 4;
    }
    i
}

/// The horizontal pass of one row.
///
/// # Safety
/// The CPU must support NEON.
#[target_feature(enable = "neon")]
pub(super) unsafe fn hrow(src: &[u8], f: &Filter, out: &mut [i16]) {
    let done = if let Some((c, n)) = f.box8 {
        box8(src, c, n, out)
    } else if f.taps == 4 {
        hrow4(src, f, out)
    } else {
        hrow_n(src, f, out)
    };
    hrow_scalar(src, f, out, done);
}

/// The horizontal pass of one row of 9 to 12-bit samples: Σ src·c >> `shift`, 4 outputs per
/// step.
///
/// # Safety
/// The CPU must support NEON.
#[target_feature(enable = "neon")]
pub(super) unsafe fn hrow16(src: &[u16], f: &Filter, out: &mut [i16], shift: u32) {
    let pad = f.pad;
    let (sp, cp) = (src.as_ptr(), f.cpad.as_ptr());
    let sh = vdupq_n_s32(-(shift as i32));
    let mut i = 0;
    while i + 4 <= f.fitp {
        let s = &f.first[i..i + 4];
        let mut acc = [vdupq_n_s32(0); 4];
        for (k, a) in acc.iter_mut().enumerate() {
            let (x, c) = (sp.add(s[k]), cp.add((i + k) * pad));
            let mut j = 0;
            while j < pad {
                let v = vreinterpretq_s16_u16(vld1q_u16(x.add(j)));
                let cc = vld1q_s16(c.add(j));
                *a = vmlal_s16(*a, vget_low_s16(v), vget_low_s16(cc));
                *a = vmlal_high_s16(*a, v, cc);
                j += 8;
            }
        }
        let r = vpaddq_s32(vpaddq_s32(acc[0], acc[1]), vpaddq_s32(acc[2], acc[3]));
        vst1_s16(out.as_mut_ptr().add(i), vqmovn_s32(vshlq_s32(r, sh)));
        i += 4;
    }
    hrow16_scalar(src, f, out, shift, i);
}

/// The fast vertical path over a whole row.
///
/// # Safety
/// The CPU must support NEON, and `r + out.len() <= tmp.len()` for every `r` in `rows`.
#[target_feature(enable = "neon")]
pub(super) unsafe fn vfast(tmp: &[i16], rows: &[usize], c: &[i16], st: &Dither, out: &mut [u8]) {
    let w = out.len();
    // Column x takes st[x % 8]; every step starts at a multiple of 8.
    let start = vld1q_s16(st.as_ptr());
    let tp = tmp.as_ptr();
    let mut x = 0;
    while x + 16 <= w {
        let (mut a0, mut a1) = (start, start);
        for (&r, &cj) in rows.iter().zip(c) {
            if cj == 0 {
                continue;
            }
            let cv = vdup_n_s16(cj);
            let t0 = vld1q_s16(tp.add(r + x));
            let t1 = vld1q_s16(tp.add(r + x + 8));
            let h0 = vshrn_high_n_s32::<16>(vshrn_n_s32::<16>(vmull_s16(vget_low_s16(t0), cv)), vmull_high_n_s16(t0, cj));
            let h1 = vshrn_high_n_s32::<16>(vshrn_n_s32::<16>(vmull_s16(vget_low_s16(t1), cv)), vmull_high_n_s16(t1, cj));
            a0 = vaddq_s16(a0, h0);
            a1 = vaddq_s16(a1, h1);
        }
        let b = vqmovun_high_s16(vqmovun_s16(vshrq_n_s16::<3>(a0)), vshrq_n_s16::<3>(a1));
        vst1q_u8(out.as_mut_ptr().add(x), b);
        x += 16;
    }
    vfast_scalar(tmp, rows, c, st, out, x);
}
