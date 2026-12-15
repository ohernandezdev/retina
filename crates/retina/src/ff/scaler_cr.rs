//! Byte-exact 4:2:0 resampling to 8-bit: the same bytes as FFmpeg 8.0.1's `scale` filter on
//! x86-64 at default flags, for bicubic, bilinear, Lanczos, area and point (`neighbor`), from
//! 8-bit sources and from 9 to 12-bit ones.
//!
//! Each direction of each plane gets a separable integer filter (first source index plus N
//! signed 16-bit coefficients per destination sample), built by [`crate::ff::scaler_design`].
//! A horizontal pass turns every source row
//! into 15-bit intermediates; a vertical pass turns those into 8-bit samples. Tests compare the
//! output to raw frame hashes from `ffmpeg`.
//!
//! Deep sources: the horizontal shift is depth − 1 instead of 7 (measured black-box), and the
//! vertical pass rounds with the position-dependent offsets of
//! [`crate::ff::scaler_design::deep_offset`] (measured from the binary) instead of the constant 64.
//!
//! Out of scope (`plan` returns `None`, the caller uses `ff::scale`): filters of 256 taps or
//! more, zero sizes. The caller handles `fast_bilinear`, RGB, alpha and sources deeper than
//! 12 bits ([`handles`]).

use crate::ff::scaler_design::{deep_offset, design, Design, Dir};
use crate::media::frame::{Planes, Yuv};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// The resampling kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Algo {
    Bicubic,
    Bilinear,
    Lanczos,
    Area,
    /// Nearest neighbour (FFmpeg's `flags=neighbor`).
    Point,
}

/// The filter of one direction of one plane.
#[derive(Debug)]
struct Filter {
    /// Taps per destination sample (N).
    taps: usize,
    /// First source index of each destination sample (inside the plane after the edge fix).
    first: Vec<usize>,
    /// `taps` coefficients per destination sample, summing to 2^14 (horizontal) or 2^12.
    coef: Vec<i16>,
    /// `taps` rounded up to a multiple of 8: the stride of `cpad`.
    pad: usize,
    /// `coef` with each sample's coefficients zero-padded to `pad` (for SIMD dot products).
    cpad: Vec<i16>,
    /// Leading destination samples whose first 4 / `pad` source reads stay inside the row
    /// (SIMD loads need no bounds checks before these).
    fit4: usize,
    fitp: usize,
    /// Box filter of 8 (an integer 8x area downscale): the coefficient every tap of the leading
    /// `box8.1` samples shares, each reading the 8 samples from 8·i.
    box8: Option<(i16, usize)>,
}

/// Everything needed to resample one picture size to another.
#[derive(Debug)]
pub struct Plan {
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    luma_h: Filter,
    luma_v: Filter,
    chroma_h: Filter,
    chroma_v: Filter,
}

/// The filter of one direction (`scaler_design`), plus the padded copy and bounds the SIMD
/// passes use. `None` when the direction is out of scope.
fn build(s: usize, d: usize, algo: Algo, dir: Dir) -> Option<Filter> {
    let Design { taps, first: starts, coef } = design(s, d, algo, dir)?;
    let pad = taps.next_multiple_of(8);
    let mut cpad = vec![0i16; d * pad];
    for (dst, src) in cpad.chunks_exact_mut(pad).zip(coef.chunks_exact(taps)) {
        dst[..taps].copy_from_slice(src);
    }
    let fit = |k: usize| starts.iter().take_while(|&&f| f + k <= s).count();
    let (fit4, fitp) = (fit(4), fit(pad));
    let box8 = if taps == 8 {
        let c = coef[0];
        let n = (0..d).take_while(|&i| starts[i] == 8 * i && coef[i * 8..i * 8 + 8].iter().all(|&x| x == c)).count();
        (n >= 8).then_some((c, n))
    } else {
        None
    };
    Some(Filter { taps, first: starts, coef, pad, cpad, fit4, fitp, box8 })
}

type Key = (usize, usize, usize, usize, Algo);

fn cache() -> &'static Mutex<HashMap<Key, Option<Arc<Plan>>>> {
    static C: OnceLock<Mutex<HashMap<Key, Option<Arc<Plan>>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The plan for `sw×sh → dw×dh` with `algo`, or `None` when this module does not handle it.
/// `chroma_left` is accepted and ignored: FFmpeg 8.0.1 samples 4:2:0 chroma at the block
/// centre whatever the stream declares.
pub fn plan(sw: usize, sh: usize, dw: usize, dh: usize, algo: Algo, chroma_left: bool) -> Option<Arc<Plan>> {
    let _ = chroma_left;
    let key = (sw, sh, dw, dh, algo);
    if let Some(p) = cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return p.clone();
    }
    let made = make(sw, sh, dw, dh, algo).map(Arc::new);
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    if c.len() >= 64 {
        c.clear();
    }
    c.insert(key, made.clone());
    made
}

fn make(sw: usize, sh: usize, dw: usize, dh: usize, algo: Algo) -> Option<Plan> {
    let (scw, sch, dcw, dch) = (sw.div_ceil(2), sh.div_ceil(2), dw.div_ceil(2), dh.div_ceil(2));
    Some(Plan {
        sw,
        sh,
        dw,
        dh,
        luma_h: build(sw, dw, algo, Dir::Horizontal)?,
        luma_v: build(sh, dh, algo, Dir::Vertical)?,
        chroma_h: build(scw, dcw, algo, Dir::Horizontal)?,
        chroma_v: build(sch, dch, algo, Dir::Vertical)?,
    })
}

// ---------------------------------------------------------------- passes

/// The instruction set the passes use, picked once per process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Isa {
    Scalar,
    #[cfg(target_arch = "x86_64")]
    Avx2,
    #[cfg(target_arch = "x86_64")]
    Avx512,
    #[cfg(target_arch = "aarch64")]
    Neon,
}

/// `RETINA_SCALER_ISA=scalar|avx2` caps it (for A/B timing); it never goes above what the
/// CPU has.
fn isa() -> Isa {
    static I: OnceLock<Isa> = OnceLock::new();
    *I.get_or_init(|| {
        let cap = std::env::var("RETINA_SCALER_ISA").unwrap_or_default();
        if cap == "scalar" {
            return Isa::Scalar;
        }
        #[cfg(target_arch = "x86_64")]
        {
            if cap != "avx2" && std::arch::is_x86_feature_detected!("avx512bw") && std::arch::is_x86_feature_detected!("avx512f") {
                return Isa::Avx512;
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                return Isa::Avx2;
            }
        }
        #[cfg(target_arch = "aarch64")]
        if std::arch::is_aarch64_feature_detected!("neon") {
            return Isa::Neon;
        }
        Isa::Scalar
    })
}

/// One horizontal output sample: Σ src·c >> 7, at most 32767. Taps past the row
/// end read the last sample.
#[inline(always)]
fn hdot(src: &[u8], s0: usize, c: &[i16]) -> i16 {
    let v: i32 = if s0 + c.len() <= src.len() {
        src[s0..s0 + c.len()].iter().zip(c).map(|(&a, &b)| a as i32 * b as i32).sum()
    } else {
        let last = src.len() - 1;
        c.iter().enumerate().map(|(j, &b)| src[(s0 + j).min(last)] as i32 * b as i32).sum()
    };
    (v >> 7).min(32767) as i16
}

/// Horizontal outputs `from..to` of one row, without SIMD.
fn hrow_scalar(src: &[u8], f: &Filter, out: &mut [i16], from: usize) {
    let n = f.taps;
    for (i, o) in out.iter_mut().enumerate().skip(from) {
        *o = hdot(src, f.first[i], &f.coef[i * n..(i + 1) * n]);
    }
}

/// The horizontal pass of one source row into `out` (one 15-bit sample per destination column).
fn hrow(isa: Isa, src: &[u8], f: &Filter, out: &mut [i16]) {
    match isa {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `isa()` saw AVX2 (and AVX-512 F/BW for `Avx512`) on this CPU.
        Isa::Avx2 => unsafe { x86::hrow_avx2(src, f, out) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: as above.
        Isa::Avx512 => unsafe { x86::hrow_avx512(src, f, out) },
        #[cfg(target_arch = "aarch64")]
        // SAFETY: `isa()` saw NEON on this CPU.
        Isa::Neon => unsafe { neon::hrow(src, f, out) },
        Isa::Scalar => hrow_scalar(src, f, out, 0),
    }
}

/// The horizontal pass of one row of deep (9 to 12-bit) samples: Σ src·c >> (depth − 1), at
/// most 32767, so the intermediates are 15-bit as for 8-bit sources.
fn hrow16(isa: Isa, src: &[u16], f: &Filter, out: &mut [i16], shift: u32) {
    match isa {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `isa()` saw AVX2 on this CPU.
        Isa::Avx2 => unsafe { x86::hrow16_avx2(src, f, out, shift) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `isa()` saw AVX2, AVX-512F and AVX-512BW on this CPU.
        Isa::Avx512 => unsafe { x86::hrow16_avx512(src, f, out, shift) },
        #[cfg(target_arch = "aarch64")]
        // SAFETY: `isa()` saw NEON on this CPU.
        Isa::Neon => unsafe { neon::hrow16(src, f, out, shift) },
        Isa::Scalar => hrow16_scalar(src, f, out, shift, 0),
    }
}

/// Deep horizontal outputs `from..` without SIMD.
fn hrow16_scalar(src: &[u16], f: &Filter, out: &mut [i16], shift: u32, from: usize) {
    let n = f.taps;
    let last = src.len() - 1;
    for (i, o) in out.iter_mut().enumerate().skip(from) {
        let s0 = f.first[i];
        let c = &f.coef[i * n..(i + 1) * n];
        let v: i32 = c.iter().enumerate().map(|(j, &b)| src[(s0 + j).min(last)] as i32 * b as i32).sum();
        *o = (v >> shift).min(32767) as i16;
    }
}

/// The samples of one source plane.
#[derive(Clone, Copy)]
enum Src<'a> {
    Bytes(&'a [u8]),
    /// Deep samples and the horizontal shift (depth − 1).
    Words(&'a [u16], u32),
}

/// Per-thread state of the vertical pass.
struct Scratch {
    a32: Vec<i32>,
    /// Start (in `tmp`) of each intermediate row a tap reads.
    rows: Vec<usize>,
}

impl Scratch {
    fn new(w: usize) -> Scratch {
        Scratch { a32: vec![0; w], rows: Vec::new() }
    }
}

/// How one output row is accumulated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum VMode {
    /// One tap: (sample + 64) >> 7.
    Single,
    /// 32-bit sum started at 64·2^12, >> 19.
    Exact,
    /// 16-bit accumulator of the top halves of the products, >> 3.
    Fast,
}

/// The rounding offset of the vertical pass in 1/128 of an output level, per column modulo 8:
/// 64 for 8-bit sources.
type Dither = [i16; 8];

const ROUND: Dither = [64; 8];

/// The 16-bit accumulator's start values for `n` taps, per column modulo 8.
fn fast_start(d: &Dither, n: usize) -> Dither {
    d.map(|v| ((v as i32 + 8 * (n as i32 - 1)) >> 4) as i16)
}

/// Fast-mode output columns `from..` without SIMD.
fn vfast_scalar(tmp: &[i16], rows: &[usize], c: &[i16], start: &Dither, out: &mut [u8], from: usize) {
    for (x, o) in out.iter_mut().enumerate().skip(from) {
        let mut a = start[x % 8];
        for (&r, &cj) in rows.iter().zip(c) {
            a = a.wrapping_add(((tmp[r + x] as i32 * cj as i32) >> 16) as i16);
        }
        *o = (a >> 3).clamp(0, 255) as u8;
    }
}

/// One output row of the vertical pass.
#[allow(clippy::too_many_arguments)]
fn vrow(isa: Isa, tmp: &[i16], w: usize, nrows: usize, f: &Filter, y: usize, mode: VMode, d: &Dither, out: &mut [u8], s: &mut Scratch) {
    let n = f.taps;
    let s0 = f.first[y];
    let c = &f.coef[y * n..(y + 1) * n];
    s.rows.clear();
    s.rows.extend((0..n).map(|j| (s0 + j).min(nrows - 1) * w));
    match mode {
        VMode::Single => {
            let r = s.rows[0];
            for (x, (o, &t)) in out.iter_mut().zip(&tmp[r..r + w]).enumerate() {
                *o = ((t as i32 + d[x % 8] as i32) >> 7).clamp(0, 255) as u8;
            }
        }
        VMode::Exact => {
            let acc = &mut s.a32[..w];
            for (x, a) in acc.iter_mut().enumerate() {
                *a = (d[x % 8] as i32) << 12;
            }
            for (&r, &cj) in s.rows.iter().zip(c) {
                let cj = cj as i32;
                for (a, &t) in acc.iter_mut().zip(&tmp[r..r + w]) {
                    *a = a.wrapping_add(t as i32 * cj);
                }
            }
            for (o, &a) in out.iter_mut().zip(acc.iter()) {
                *o = (a >> 19).clamp(0, 255) as u8;
            }
        }
        VMode::Fast => {
            let start = fast_start(d, n);
            match isa {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: `isa()` saw AVX2 on this CPU; every row start plus `w` lies inside `tmp`.
                Isa::Avx2 | Isa::Avx512 => unsafe { x86::vfast_avx2(tmp, &s.rows, c, &start, out) },
                #[cfg(target_arch = "aarch64")]
                // SAFETY: `isa()` saw NEON on this CPU; every row start plus `w` lies inside `tmp`.
                Isa::Neon => unsafe { neon::vfast(tmp, &s.rows, c, &start, out) },
                Isa::Scalar => vfast_scalar(tmp, &s.rows, c, &start, out, 0),
            }
        }
    }
}

/// Resample one plane. `exact_from`: first output row that takes the exact vertical sum.
#[allow(clippy::too_many_arguments)]
fn plane(isa: Isa, src: Src, stride: usize, sw: usize, sh: usize, dw: usize, dh: usize, hf: &Filter, vf: &Filter, exact_from: usize, index: usize) -> Vec<u8> {
    use rayon::prelude::*;
    let serial = crate::ff::scale::serial();
    // The intermediate plane is reused across calls on this thread: a fresh one per picture
    // costs page faults that showed in the timings.
    let mut tmp = TMP.take();
    tmp.clear();
    tmp.resize(dw * sh, 0);
    let hjob = |(r, out): (usize, &mut [i16])| match src {
        Src::Bytes(b) => hrow(isa, &b[r * stride..r * stride + sw], hf, out),
        Src::Words(w, shift) => hrow16(isa, &w[r * stride..r * stride + sw], hf, out, shift),
    };
    if serial {
        tmp.chunks_mut(dw).enumerate().for_each(hjob);
    } else {
        tmp.par_chunks_mut(dw).enumerate().for_each(hjob);
    }
    let mut out = vec![0u8; dw * dh];
    let mode = |y: usize| {
        if vf.taps == 1 {
            VMode::Single
        } else if y >= exact_from {
            VMode::Exact
        } else {
            VMode::Fast
        }
    };
    // Deep sources: the position-dependent rounding offsets (`scaler_design::deep_offset`).
    let dither = |y: usize| match src {
        Src::Bytes(_) => ROUND,
        Src::Words(..) => std::array::from_fn(|k| deep_offset(index, k, y) as i16),
    };
    let vjob = |s: &mut Scratch, (y, o): (usize, &mut [u8])| vrow(isa, &tmp, dw, sh, vf, y, mode(y), &dither(y), o, s);
    if serial {
        let mut s = Scratch::new(dw);
        out.chunks_mut(dw).enumerate().for_each(|x| vjob(&mut s, x));
    } else {
        out.par_chunks_mut(dw).enumerate().for_each_init(|| Scratch::new(dw), vjob);
    }
    // Up to 8 MB stays per thread (any downscale of 4K); larger planes are freed.
    if tmp.capacity() <= 1 << 22 {
        TMP.set(tmp);
    }
    out
}

thread_local! {
    static TMP: std::cell::Cell<Vec<i16>> = const { std::cell::Cell::new(Vec::new()) };
}

/// Resample only the luma plane of a 4:2:0 picture with a plan made for its size.
pub fn scale_luma(p: &Planes, plan: &Plan) -> Vec<u8> {
    debug_assert_eq!((p.w, p.h), (plan.sw, plan.sh));
    let (sw, sh, dw, dh) = (plan.sw, plan.sh, plan.dw, plan.dh);
    let (y, _, _, sy, _) = sources(p);
    plane(isa(), y, sy, sw, sh, dw, dh, &plan.luma_h, &plan.luma_v, dh.saturating_sub(2), 0)
}

/// Whether `scale_planes` handles this picture: 8-bit, or 9 to 12-bit samples.
pub fn handles(p: &Planes) -> bool {
    p.hi.is_none_or(|h| (9..=12).contains(&h.depth))
}

/// The planes as samples, with their strides (in samples).
fn sources<'a>(p: &Planes<'a>) -> (Src<'a>, Src<'a>, Src<'a>, usize, usize) {
    match p.hi {
        None => (Src::Bytes(p.y), Src::Bytes(p.u), Src::Bytes(p.v), p.sy, p.suv),
        Some(h) => {
            assert!((9..=12).contains(&h.depth), "scaler_cr: {}-bit samples", h.depth);
            let s = h.depth - 1;
            (Src::Words(h.y, s), Src::Words(h.u, s), Src::Words(h.v, s), h.sy, h.suv)
        }
    }
}

/// Resample a 4:2:0 picture with a plan made for its size, into 8-bit planes.
pub fn scale_planes(p: &Planes, plan: &Plan) -> Yuv {
    scale_planes_with(isa(), p, plan)
}

fn scale_planes_with(isa: Isa, p: &Planes, plan: &Plan) -> Yuv {
    debug_assert_eq!((p.w, p.h), (plan.sw, plan.sh));
    let (sw, sh, dw, dh) = (plan.sw, plan.sh, plan.dw, plan.dh);
    let (scw, sch, dcw, dch) = (sw.div_ceil(2), sh.div_ceil(2), dw.div_ceil(2), dh.div_ceil(2));
    let (ys, us, vs, sy, suv) = sources(p);
    // The last two luma rows, and the chroma rows from ceil((H_out - 2) / 2), take
    // the exact sum.
    let luma_exact = dh.saturating_sub(2);
    let chroma_exact = if dh >= 2 { (dh - 2).div_ceil(2) } else { 0 };
    let y = plane(isa, ys, sy, sw, sh, dw, dh, &plan.luma_h, &plan.luma_v, luma_exact, 0);
    let u = plane(isa, us, suv, scw, sch, dcw, dch, &plan.chroma_h, &plan.chroma_v, chroma_exact, 1);
    let v = plane(isa, vs, suv, scw, sch, dcw, dch, &plan.chroma_h, &plan.chroma_v, chroma_exact, 2);
    Yuv { w: dw, h: dh, y, u, v }
}

#[cfg(target_arch = "aarch64")]
mod neon;
#[cfg(test)]
mod tests;
#[cfg(target_arch = "x86_64")]
mod x86;
