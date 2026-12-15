//! Picture resampling as libswscale does it: separable filters whose support widens with the
//! downscale factor, coefficients in 14-bit fixed point, kernels bicubic (B=0, C=0.6, FFmpeg's
//! default), bilinear, lanczos (3 lobes), area and nearest. Luma and each chroma plane of 4:2:0
//! are resampled on their own grids, as swscale does for `yuv420p` to `yuv420p`.

use super::filter::{Img, Pix};
use crate::media::frame::Yuv;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kernel {
    Bicubic,
    Bilinear,
    Lanczos,
    Area,
    Neighbor,
    FastBilinear,
}

impl Kernel {
    /// `flags=lanczos+accurate_rnd`: one kernel and swscale's switches. The switches change at
    /// most the rounding: Retina's is fixed.
    pub fn parse(flags: &str) -> anyhow::Result<Kernel> {
        let mut kernel = None;
        for f in flags.split(['+', '|', ' ']).filter(|f| !f.is_empty()) {
            let k = match f.trim() {
                "bicubic" => Kernel::Bicubic,
                "bilinear" => Kernel::Bilinear,
                "fast_bilinear" => Kernel::FastBilinear,
                "lanczos" => Kernel::Lanczos,
                "area" => Kernel::Area,
                "neighbor" | "point" => Kernel::Neighbor,
                "accurate_rnd" | "full_chroma_int" | "full_chroma_inp" | "bitexact" => {
                    super::filters::note(&format!("scale: flags={f} changes nothing: Retina has one rounding (within 1 of FFmpeg's)"));
                    continue;
                }
                "print_info" | "unstable" => continue,
                "spline" | "gauss" | "sinc" | "bicublin" | "experimental" => {
                    return Err(super::args::unsupported(format!("scale: flags={f} is not supported (bicubic, bilinear, lanczos, area and neighbor are)")))
                }
                _ => anyhow::bail!("scale: unknown flag '{f}'"),
            };
            kernel.get_or_insert(k);
        }
        Ok(kernel.unwrap_or(Kernel::Bicubic))
    }
    /// Support radius in source pixels at scale 1.
    fn radius(&self) -> f64 {
        match self {
            Kernel::Bicubic => 2.0,
            Kernel::Bilinear | Kernel::FastBilinear => 1.0,
            Kernel::Lanczos => 3.0,
            Kernel::Area => 0.5,
            Kernel::Neighbor => 0.5,
        }
    }
    fn weight(&self, x: f64) -> f64 {
        let a = x.abs();
        match self {
            Kernel::Bicubic => {
                let (b, c) = (0.0, 0.6);
                if a < 1.0 {
                    ((12.0 - 9.0 * b - 6.0 * c) * a * a * a + (-18.0 + 12.0 * b + 6.0 * c) * a * a + (6.0 - 2.0 * b)) / 6.0
                } else if a < 2.0 {
                    ((-b - 6.0 * c) * a * a * a + (6.0 * b + 30.0 * c) * a * a + (-12.0 * b - 48.0 * c) * a + (8.0 * b + 24.0 * c)) / 6.0
                } else {
                    0.0
                }
            }
            Kernel::Bilinear | Kernel::FastBilinear => (1.0 - a).max(0.0),
            Kernel::Lanczos => {
                if a < 1e-9 {
                    1.0
                } else if a < 3.0 {
                    let p = std::f64::consts::PI * a;
                    3.0 * p.sin() * (p / 3.0).sin() / (p * p)
                } else {
                    0.0
                }
            }
            Kernel::Area | Kernel::Neighbor => {
                if a < 0.5 {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }
}

const BITS: i32 = 14;
const ONE: i32 = 1 << BITS;

/// Per output sample: first source index and its fixed-point weights (sum = 1 << 14).
struct Filter1d {
    start: Vec<usize>,
    taps: usize,
    w: Vec<i32>,
}

/// `offset`: where the destination grid starts relative to the source's, in source samples
/// (0 for luma; chroma uses it for 4:2:0 siting).
fn filter_1d(src: usize, dst: usize, k: Kernel, offset: f64) -> Filter1d {
    let ratio = src as f64 / dst as f64;
    if k == Kernel::Neighbor || (src == dst && offset == 0.0) {
        let start = (0..dst).map(|i| (((i as f64 + 0.5) * ratio) as usize).min(src - 1)).collect();
        return Filter1d { start, taps: 1, w: vec![ONE; dst] };
    }
    let scale = ratio.max(1.0);
    let radius = k.radius() * scale;
    let taps = ((radius * 2.0).ceil() as usize + 1).max(1).min(src.max(1) + 1);
    let mut start = Vec::with_capacity(dst);
    let mut w = Vec::with_capacity(dst * taps);
    for i in 0..dst {
        let center = (i as f64 + 0.5) * ratio - 0.5 + offset;
        let first = (center - radius).ceil() as isize;
        let mut ws = vec![0f64; taps];
        for (t, wt) in ws.iter_mut().enumerate() {
            let x = first + t as isize;
            *wt = k.weight((x as f64 - center) / scale);
        }
        let sum: f64 = ws.iter().sum();
        // Clamp taps that fall outside the picture onto its edge pixels (swscale's edge
        // handling) by folding their weight into the nearest valid tap.
        let mut folded = vec![0f64; taps];
        let lo = first.max(0).min(src as isize - 1);
        for (t, wt) in ws.iter().enumerate() {
            let x = (first + t as isize).clamp(0, src as isize - 1);
            folded[(x - lo).clamp(0, taps as isize - 1) as usize] += wt / sum;
        }
        // Integer weights that sum to exactly ONE.
        let mut iw: Vec<i32> = folded.iter().map(|v| (v * ONE as f64).round() as i32).collect();
        let err = ONE - iw.iter().sum::<i32>();
        if err != 0 {
            let (m, _) = iw.iter().enumerate().max_by_key(|(_, v)| v.abs()).unwrap();
            iw[m] += err;
        }
        start.push(lo as usize);
        w.extend(iw);
    }
    trim(Filter1d { start, taps, w })
}

/// Drop the tap columns that are zero for every output sample (an exact 2:1 area or bilinear
/// downscale has a third tap of weight 0 everywhere): the same sums with fewer multiplies.
fn trim(f: Filter1d) -> Filter1d {
    let n = f.start.len();
    if f.taps <= 1 || n == 0 {
        return f;
    }
    let col_zero = |t: usize| (0..n).all(|i| f.w[i * f.taps + t] == 0);
    let lead = (0..f.taps).take_while(|&t| col_zero(t)).count();
    if lead == f.taps {
        return f;
    }
    let tail = (lead..f.taps).rev().take_while(|&t| col_zero(t)).count();
    let taps = f.taps - lead - tail;
    if taps == f.taps {
        return f;
    }
    let w = (0..n).flat_map(|i| f.w[i * f.taps + lead..i * f.taps + lead + taps].iter().copied()).collect();
    Filter1d { start: f.start.iter().map(|s| s + lead).collect(), taps, w }
}

/// Whether the hot loops below may run their AVX2 builds. They use integer arithmetic, or
/// plain f64 multiplies and adds without FMA, so either build gives the same bytes.
#[inline]
fn avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// Declares `$avx(args)`: the `#[inline(always)]` function `$base` compiled with AVX2.
macro_rules! avx2_build {
    ($avx:ident, $base:ident $(::<$c:ident>)?, ($($a:ident : $t:ty),*)) => {
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = "avx2")]
        unsafe fn $avx$(<const $c: usize>)?($($a: $t),*) {
            $base$(::<$c>)?($($a),*)
        }
        #[cfg(not(target_arch = "x86_64"))]
        unsafe fn $avx$(<const $c: usize>)?($($a: $t),*) {
            $base$(::<$c>)?($($a),*)
        }
    };
}

avx2_build!(hrow_avx2, hrow::<T>, (row: &[u8], out: &mut [i16], fx: &Filter1d));

/// The horizontal pass of one row: the unrolled loop for 1 to 8 taps, AVX2 when available.
fn hrow_dispatch(row: &[u8], out: &mut [i16], fx: &Filter1d) {
    macro_rules! go {
        ($t:literal) => {
            if avx2() {
                unsafe { hrow_avx2::<$t>(row, out, fx) }
            } else {
                hrow::<$t>(row, out, fx)
            }
        };
    }
    match fx.taps {
        1 => go!(1),
        2 => go!(2),
        3 => go!(3),
        4 => go!(4),
        5 => go!(5),
        6 => go!(6),
        7 => go!(7),
        8 => go!(8),
        _ => hrow_any(row, out, fx),
    }
}

/// One output row of the vertical pass.
#[inline(always)]
fn vrow(o: &mut [u8], acc: &mut [i32], tmp: &[i16], dw: usize, s0: usize, ws: &[i32], max_y: usize) {
    acc.iter_mut().for_each(|a| *a = 0);
    for (t, &wt) in ws.iter().enumerate() {
        if wt == 0 {
            continue;
        }
        let r = (s0 + t).min(max_y);
        let row = &tmp[r * dw..(r + 1) * dw];
        for (a, &v) in acc.iter_mut().zip(row) {
            *a += v as i32 * wt;
        }
    }
    let round = 1 << (BITS + 6 - 1);
    for (d, &a) in o.iter_mut().zip(acc.iter()) {
        *d = ((a + round) >> (BITS + 6)).clamp(0, 255) as u8;
    }
}

avx2_build!(vrow_avx2, vrow, (o: &mut [u8], acc: &mut [i32], tmp: &[i16], dw: usize, s0: usize, ws: &[i32], max_y: usize));

/// One output row of the horizontal pass with `T` taps (`T` known at compile time, so the
/// inner loop unrolls); the generic loop handles other counts and the right edge.
#[inline(always)]
fn hrow<const T: usize>(row: &[u8], out: &mut [i16], fx: &Filter1d) {
    let sw = row.len();
    for (i, o) in out.iter_mut().enumerate() {
        let s0 = fx.start[i];
        let ws: &[i32; T] = fx.w[i * T..(i + 1) * T].try_into().unwrap();
        let acc = if s0 + T <= sw {
            let px: &[u8; T] = row[s0..s0 + T].try_into().unwrap();
            let mut acc = 0i32;
            for t in 0..T {
                acc += px[t] as i32 * ws[t];
            }
            acc
        } else {
            let mut acc = 0i32;
            for t in 0..T {
                acc += row[(s0 + t).min(sw - 1)] as i32 * ws[t];
            }
            acc
        };
        *o = ((acc + (1 << (BITS - 7))) >> (BITS - 6)) as i16;
    }
}

fn hrow_any(row: &[u8], out: &mut [i16], fx: &Filter1d) {
    let sw = row.len();
    for (i, o) in out.iter_mut().enumerate() {
        let s0 = fx.start[i];
        let ws = &fx.w[i * fx.taps..(i + 1) * fx.taps];
        let mut acc = 0i32;
        if s0 + fx.taps <= sw {
            for (t, &wt) in ws.iter().enumerate() {
                acc += row[s0 + t] as i32 * wt;
            }
        } else {
            for (t, &wt) in ws.iter().enumerate() {
                acc += row[(s0 + t).min(sw - 1)] as i32 * wt;
            }
        }
        *o = ((acc + (1 << (BITS - 7))) >> (BITS - 6)) as i16;
    }
}

/// Filters by (source size, destination size, kernel, offset): every frame of a stream asks
/// for the same ones.
fn cached_filter(src: usize, dst: usize, k: Kernel, offset: f64) -> std::sync::Arc<Filter1d> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    type Key = (usize, usize, u8, u64);
    static CACHE: Mutex<Option<HashMap<Key, Arc<Filter1d>>>> = Mutex::new(None);
    let key = (src, dst, k as u8, offset.to_bits());
    if let Some(f) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return f.clone();
    }
    let f = Arc::new(filter_1d(src, dst, k, offset));
    let mut c = CACHE.lock().unwrap();
    let m = c.get_or_insert_with(HashMap::new);
    if m.len() > 64 {
        m.clear();
    }
    m.insert(key, f.clone());
    f
}

/// Average `kx x ky` blocks (the last block of a row or column may be partial).
fn box_reduce(src: &[u8], sw: usize, sh: usize, stride: usize, kx: usize, ky: usize) -> (Vec<u8>, usize, usize) {
    let (ow, oh) = (sw.div_ceil(kx), sh.div_ceil(ky));
    let mut out = vec![0u8; ow * oh];
    let mut acc = vec![0u32; ow];
    for oy in 0..oh {
        acc.iter_mut().for_each(|a| *a = 0);
        let y0 = oy * ky;
        let rows = ky.min(sh - y0);
        for r in 0..rows {
            let row = &src[(y0 + r) * stride..(y0 + r) * stride + sw];
            let full = sw / kx;
            for (ox, a) in acc.iter_mut().enumerate().take(full) {
                let seg = &row[ox * kx..ox * kx + kx];
                *a += seg.iter().map(|&v| v as u32).sum::<u32>();
            }
            if full < ow {
                *acc.last_mut().unwrap() += row[full * kx..].iter().map(|&v| v as u32).sum::<u32>();
            }
        }
        let o = &mut out[oy * ow..(oy + 1) * ow];
        for (ox, (d, &a)) in o.iter_mut().zip(&acc).enumerate() {
            let cols = if ox * kx + kx <= sw { kx } else { sw - ox * kx };
            let n = (cols * rows) as u32;
            *d = ((a + n / 2) / n) as u8;
        }
    }
    (out, ow, oh)
}

/// Resample one 8-bit plane (`sw x sh`, row stride `stride`) to `dw x dh`.
///
/// A downscale of 4x or more first averages whole blocks (a cheap, exact low-pass), then the
/// kernel works on a picture at most four times the target: 4K to 480 px costs a few
/// milliseconds instead of a 40-tap filter per pixel. The result stays within a few levels of
/// a direct resample (PSNR over 40 dB against FFmpeg's swscale on the test footage).
pub fn plane(src: &[u8], sw: usize, sh: usize, stride: usize, dw: usize, dh: usize, k: Kernel, off: (f64, f64)) -> Vec<u8> {
    let (rx, ry) = (sw as f64 / dw as f64, sh as f64 / dh as f64);
    if k != Kernel::Neighbor && (rx >= 4.0 || ry >= 4.0) && off == (0.0, 0.0) {
        let kx = ((rx / 2.0).floor() as usize).max(1);
        let ky = ((ry / 2.0).floor() as usize).max(1);
        let (b, bw, bh) = box_reduce(src, sw, sh, stride, kx, ky);
        return plane(&b, bw, bh, bw, dw, dh, k, off);
    }
    if sw == dw && sh == dh && off == (0.0, 0.0) {
        let mut o = Vec::with_capacity(dw * dh);
        for r in 0..sh {
            o.extend_from_slice(&src[r * stride..r * stride + sw]);
        }
        return o;
    }
    let fx = cached_filter(sw, dw, k, off.0);
    let fy = cached_filter(sh, dh, k, off.1);
    // Horizontal pass into 16-bit intermediates (value << 6 keeps 6 fraction bits), rows in
    // parallel (one thread when the caller already works on several pictures at once).
    use rayon::prelude::*;
    let mut tmp = vec![0i16; dw * sh];
    let hrow = |(r, out): (usize, &mut [i16])| {
        let row = &src[r * stride..r * stride + sw];
        hrow_dispatch(row, out, &fx)
    };
    if serial() {
        tmp.chunks_mut(dw.max(1)).enumerate().for_each(hrow);
    } else {
        tmp.par_chunks_mut(dw.max(1)).enumerate().for_each(hrow);
    }
    // Vertical pass, output rows in parallel.
    let mut out = vec![0u8; dw * dh];
    let max_y = sh - 1;
    let simd = avx2();
    let vrow_one = |acc: &mut Vec<i32>, (j, o): (usize, &mut [u8])| {
        let s0 = fy.start[j];
        let ws = &fy.w[j * fy.taps..(j + 1) * fy.taps];
        if simd {
            unsafe { vrow_avx2(o, acc, &tmp, dw, s0, ws, max_y) }
        } else {
            vrow(o, acc, &tmp, dw, s0, ws, max_y)
        }
    };
    if serial() {
        let mut acc = vec![0i32; dw];
        out.chunks_mut(dw.max(1)).enumerate().for_each(|x| vrow_one(&mut acc, x));
    } else {
        out.par_chunks_mut(dw.max(1)).enumerate().for_each_init(|| vec![0i32; dw], vrow_one);
    }
    out
}

thread_local! {
    static SERIAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with the resamplers on this thread only: for callers that already process several
/// pictures in parallel (a frame-threaded decoder's threads), where splitting each picture's
/// rows over the shared pool only adds contention.
pub fn serially<R>(f: impl FnOnce() -> R) -> R {
    let was = SERIAL.with(|c| c.replace(true));
    let r = f();
    SERIAL.with(|c| c.set(was));
    r
}

pub(crate) fn serial() -> bool {
    SERIAL.with(|c| c.get())
}

/// Resample a 4:2:0 picture.
pub fn yuv(y: &Yuv, w: usize, h: usize, k: Kernel) -> Yuv {
    let (cw, ch) = (y.w.div_ceil(2), y.h.div_ceil(2));
    let (dcw, dch) = (w.div_ceil(2), h.div_ceil(2));
    // MPEG-2 style chroma siting (left, centred vertically): the chroma sample sits on the
    // first luma column, so its grid is shifted by a quarter chroma sample horizontally.
    let ox = if cw != dcw && (cw as f64 / dcw as f64) < 4.0 { 0.25 * (cw as f64 / dcw as f64) - 0.25 } else { 0.0 };
    Yuv {
        w,
        h,
        y: plane(&y.y, y.w, y.h, y.w, w, h, k, (0.0, 0.0)),
        u: plane(&y.u, cw, ch, cw, dcw, dch, k, (ox, 0.0)),
        v: plane(&y.v, cw, ch, cw, dcw, dch, k, (ox, 0.0)),
    }
}

/// Resample a decoder's strided 4:2:0 planes straight into an owned picture (no full-size copy).
pub fn from_planes(p: &crate::media::frame::Planes, w: usize, h: usize, k: Kernel) -> Yuv {
    let (cw, ch) = (p.w.div_ceil(2), p.h.div_ceil(2));
    let (dcw, dch) = (w.div_ceil(2), h.div_ceil(2));
    let ox = if cw != dcw && (cw as f64 / dcw as f64) < 4.0 { 0.25 * (cw as f64 / dcw as f64) - 0.25 } else { 0.0 };
    Yuv {
        w,
        h,
        y: plane(p.y, p.w, p.h, p.sy, w, h, k, (0.0, 0.0)),
        u: plane(p.u, cw, ch, p.suv, dcw, dch, k, (ox, 0.0)),
        v: plane(p.v, cw, ch, p.suv, dcw, dch, k, (ox, 0.0)),
    }
}

/// Resample packed pixels (`bpp` bytes each) channel by channel.
pub fn packed(data: &[u8], w: usize, h: usize, bpp: usize, dw: usize, dh: usize, k: Kernel) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * bpp];
    for c in 0..bpp {
        let ch: Vec<u8> = data.iter().skip(c).step_by(bpp).copied().collect();
        let r = plane(&ch, w, h, w, dw, dh, k, (0.0, 0.0));
        for (i, v) in r.into_iter().enumerate() {
            out[i * bpp + c] = v;
        }
    }
    out
}

pub fn img(i: &Img, w: usize, h: usize, k: Kernel) -> Img {
    match i {
        Img::Yuv(y) => Img::Yuv(yuv(y, w, h, k)),
        Img::Packed { pix, w: sw, h: sh, data } => {
            let bpp = match pix {
                Pix::Rgb24 => 3,
                Pix::Rgba => 4,
                _ => 1,
            };
            Img::Packed { pix: *pix, w, h, data: packed(data, *sw, *sh, bpp, w, h, k) }
        }
        #[allow(unreachable_patterns)]
        _ => i.clone(),
    }
}

/// Coefficients of a YUV -> RGB matrix (Kr, Kb).
fn kr_kb(matrix: u32) -> (f64, f64) {
    match matrix {
        1 => (0.2126, 0.0722),
        9 | 10 => (0.2627, 0.0593),
        _ => (0.299, 0.114),
    }
}

/// 4:2:0 to packed RGB24, chroma upsampled bilinearly (centred siting), as swscale's default
/// `yuv420p -> rgb24` path does. FFmpeg 8 picks the matrix from the frame's colour space.
pub fn yuv_to_rgb(y: &Yuv, full: bool, matrix: u32) -> Vec<u8> {
    let (w, h) = (y.w, y.h);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (kr, kb) = kr_kb(matrix);
    let kg = 1.0 - kr - kb;
    let (ys, yo, cs) = if full { (1.0, 0.0, 1.0) } else { (255.0 / 219.0, 16.0, 255.0 / 224.0) };
    // 16.16 integer coefficients.
    let f = |x: f64| (x * 65536.0).round() as i32;
    let cy = f(ys);
    let crv = f(2.0 * (1.0 - kr) * cs);
    let cbu = f(2.0 * (1.0 - kb) * cs);
    let cgu = f(2.0 * (1.0 - kb) * kb / kg * cs);
    let cgv = f(2.0 * (1.0 - kr) * kr / kg * cs);
    let yo = yo as i32;
    let mut out = vec![0u8; w * h * 3];
    // Chroma upsampled to full size (bilinear, chroma centred between luma pairs vertically,
    // co-sited horizontally on even columns), then converted; one output row per task.
    let k = Yuv2Rgb { cy, crv, cbu, cgu, cgv, yo };
    let simd = avx2();
    use rayon::prelude::*;
    out.par_chunks_mut((w * 3).max(1)).enumerate().for_each_init(
        || (vec![0i32; cw], vec![0i32; cw], vec![0i32; w], vec![0i32; w]),
        |(cu, cv, uu, vv), (yy, row)| {
            let fy = (yy as f64 + 0.5) / 2.0 - 0.5;
            let y0 = fy.floor().clamp(0.0, (ch - 1) as f64) as usize;
            let y1 = (y0 + 1).min(ch - 1);
            let ay = ((fy - y0 as f64).clamp(0.0, 1.0) * 256.0) as i32;
            let c = [&y.u[y0 * cw..y0 * cw + cw], &y.u[y1 * cw..y1 * cw + cw], &y.v[y0 * cw..y0 * cw + cw], &y.v[y1 * cw..y1 * cw + cw]];
            let yrow = &y.y[yy * w..yy * w + w];
            if simd {
                unsafe { yuv2rgb_row_avx2(row, yrow, c, ay, cu, cv, uu, vv, &k) }
            } else {
                yuv2rgb_row(row, yrow, c, ay, cu, cv, uu, vv, &k)
            }
        },
    );
    out
}

/// The 16.16 coefficients of a YUV -> RGB conversion.
struct Yuv2Rgb {
    cy: i32,
    crv: i32,
    cbu: i32,
    cgu: i32,
    cgv: i32,
    yo: i32,
}

/// `((c as i64 * v as i64) >> 8) as i32` in 32-bit arithmetic, exactly: with v = 256 vh + vl
/// (0 <= vl < 256), c v / 256 floors to c vh + (c vl >> 8). |v| < 2^15 and c < 2^18 here.
#[inline(always)]
fn mulsh8(c: i32, v: i32) -> i32 {
    c * (v >> 8) + ((c * (v & 255)) >> 8)
}

/// One RGB24 row: chroma blended vertically (weight `ay` of 256 on the lower row), then
/// horizontally (even columns on a chroma sample, odd ones halfway to the next, the last
/// repeated), then converted. The same integers as blending the four samples at once.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn yuv2rgb_row(row: &mut [u8], yrow: &[u8], c: [&[u8]; 4], ay: i32, cu: &mut [i32], cv: &mut [i32], uu: &mut [i32], vv: &mut [i32], k: &Yuv2Rgb) {
    let (w, cw) = (yrow.len(), cu.len());
    for (a, (p, q)) in cu.iter_mut().zip(c[0].iter().zip(c[1])) {
        *a = a_blend(*p, *q, ay);
    }
    for (a, (p, q)) in cv.iter_mut().zip(c[2].iter().zip(c[3])) {
        *a = a_blend(*p, *q, ay);
    }
    // Horizontal blend (value << 16) and the shift to `u << 8` of the 8-bit formula.
    for (src, dst) in [(&*cu, &mut *uu), (&*cv, &mut *vv)] {
        for xx in 0..w {
            let x0 = (xx / 2).min(cw - 1);
            let x1 = (x0 + 1).min(cw - 1);
            let up = if xx % 2 == 0 { src[x0] * 256 } else { src[x0] * 128 + src[x1] * 128 };
            dst[xx] = (up - (128 << 16) + 128) >> 8;
        }
    }
    for xx in 0..w {
        let l = (yrow[xx] as i32 - k.yo) * k.cy;
        let (u, v) = (uu[xx], vv[xx]);
        let r = (l + mulsh8(k.crv, v) + 32768) >> 16;
        let g = (l - mulsh8(k.cgu, u) - mulsh8(k.cgv, v) + 32768) >> 16;
        let b = (l + mulsh8(k.cbu, u) + 32768) >> 16;
        row[xx * 3] = r.clamp(0, 255) as u8;
        row[xx * 3 + 1] = g.clamp(0, 255) as u8;
        row[xx * 3 + 2] = b.clamp(0, 255) as u8;
    }
}

#[inline(always)]
fn a_blend(a: u8, b: u8, ay: i32) -> i32 {
    a as i32 * (256 - ay) + b as i32 * ay
}

avx2_build!(yuv2rgb_row_avx2, yuv2rgb_row, (row: &mut [u8], yrow: &[u8], c: [&[u8]; 4], ay: i32, cu: &mut [i32], cv: &mut [i32], uu: &mut [i32], vv: &mut [i32], k: &Yuv2Rgb));

/// `x.round().clamp(0.0, 255.0) as u8` without the libm call `round` is on baseline x86-64:
/// truncating x + 0.5 rounds halves up, the same as `round` for the non-negative values here.
#[inline(always)]
fn rnd(x: f64) -> u8 {
    if x <= 0.0 {
        0
    } else {
        ((x + 0.5) as i32).min(255) as u8
    }
}

/// Packed RGB24 to 4:2:0 (chroma averaged over 2x2), limited or full range.
pub fn rgb_to_yuv(data: &[u8], w: usize, h: usize, full: bool, matrix: u32) -> Yuv {
    let (kr, kb) = kr_kb(matrix);
    let kg = 1.0 - kr - kb;
    let (ys, yo, cs) = if full { (1.0, 0.0, 1.0) } else { (219.0 / 255.0, 16.0, 224.0 / 255.0) };
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut o = Yuv { w, h, y: vec![0; w * h], u: vec![0; cw * ch], v: vec![0; cw * ch] };
    let k = Rgb2Yuv { kr, kg, kb, ys, yo, cs };
    let simd = avx2();
    use rayon::prelude::*;
    o.y.par_chunks_mut(w.max(1)).enumerate().for_each(|(row, ys_row)| {
        let src = &data[row * w * 3..(row + 1) * w * 3];
        if simd {
            unsafe { rgb2y_row_avx2(ys_row, src, &k) }
        } else {
            rgb2y_row(ys_row, src, &k)
        }
    });
    o.u.par_chunks_mut(cw.max(1)).zip(o.v.par_chunks_mut(cw.max(1))).enumerate().for_each(|(cy, (urow, vrow))| {
        let r0 = &data[cy * 2 * w * 3..(cy * 2 + 1) * w * 3];
        let r1 = if cy * 2 + 1 < h { Some(&data[(cy * 2 + 1) * w * 3..(cy * 2 + 2) * w * 3]) } else { None };
        if simd {
            unsafe { rgb2uv_row_avx2(urow, vrow, r0, r1, w, &k) }
        } else {
            rgb2uv_row(urow, vrow, r0, r1, w, &k)
        }
    });
    o
}

/// The f64 coefficients of an RGB -> YUV conversion.
struct Rgb2Yuv {
    kr: f64,
    kg: f64,
    kb: f64,
    ys: f64,
    yo: f64,
    cs: f64,
}

#[inline(always)]
fn rgb2y_row(out: &mut [u8], src: &[u8], k: &Rgb2Yuv) {
    for (o, p) in out.iter_mut().zip(src.chunks_exact(3)) {
        let (r, g, b) = (p[0] as f64, p[1] as f64, p[2] as f64);
        *o = rnd((k.kr * r + k.kg * g + k.kb * b) * k.ys + k.yo);
    }
}

avx2_build!(rgb2y_row_avx2, rgb2y_row, (out: &mut [u8], src: &[u8], k: &Rgb2Yuv));

/// One chroma row from the mean of each 2x2 block (the sums are exact integers, so the f64
/// means are the same as summing f64 samples).
#[inline(always)]
fn rgb2uv_row(urow: &mut [u8], vrow: &mut [u8], r0: &[u8], r1: Option<&[u8]>, w: usize, k: &Rgb2Yuv) {
    for cx in 0..urow.len() {
        let (mut sr, mut sg, mut sb, mut n) = (0u32, 0u32, 0u32, 0u32);
        for row in [Some(r0), r1].into_iter().flatten() {
            for x in [cx * 2, cx * 2 + 1] {
                if x < w {
                    sr += row[x * 3] as u32;
                    sg += row[x * 3 + 1] as u32;
                    sb += row[x * 3 + 2] as u32;
                    n += 1;
                }
            }
        }
        let n = n as f64;
        let (r, g, b) = (sr as f64 / n, sg as f64 / n, sb as f64 / n);
        let l = k.kr * r + k.kg * g + k.kb * b;
        let u = (b - l) / (2.0 * (1.0 - k.kb));
        let v = (r - l) / (2.0 * (1.0 - k.kr));
        urow[cx] = rnd(u * k.cs + 128.0);
        vrow[cx] = rnd(v * k.cs + 128.0);
    }
}

avx2_build!(rgb2uv_row_avx2, rgb2uv_row, (urow: &mut [u8], vrow: &mut [u8], r0: &[u8], r1: Option<&[u8]>, w: usize, k: &Rgb2Yuv));

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weights_sum_and_flat_field() {
        let src = vec![100u8; 64 * 48];
        let out = plane(&src, 64, 48, 64, 20, 15, Kernel::Bicubic, (0.0, 0.0));
        assert!(out.iter().all(|&v| v == 100));
        let out = plane(&src, 64, 48, 64, 200, 150, Kernel::Lanczos, (0.0, 0.0));
        assert!(out.iter().all(|&v| v == 100));
    }
    #[test]
    fn mulsh8_is_the_i64_product_shifted() {
        for c in [1, 7, 65536, 104_597, 132_201, 262_143] {
            for v in (-32768..32768).step_by(7) {
                assert_eq!(mulsh8(c, v) as i64, (c as i64 * v as i64) >> 8, "c {c} v {v}");
            }
        }
    }

    /// The AVX2 builds and the plain ones give the same bytes (integer arithmetic, f64 without FMA).
    #[test]
    fn avx2_builds_match_the_plain_ones() {
        if !avx2() {
            return;
        }
        let (w, h) = (37usize, 9usize);
        let mut seed = 12345u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as u8
        };
        let y = Yuv { w, h, y: (0..w * h).map(|_| rnd()).collect(), u: (0..19 * 5).map(|_| rnd()).collect(), v: (0..19 * 5).map(|_| rnd()).collect() };
        for (full, m) in [(false, 1), (true, 6), (false, 9)] {
            let k = Yuv2Rgb { cy: 76309, crv: 104_597, cbu: 132_201, cgu: 25_675, cgv: 53_279, yo: if full { 0 } else { 16 } };
            for yy in 0..h {
                let (cw, ay) = (19usize, (yy as i32 * 37) % 256);
                let c = [&y.u[0..cw], &y.u[cw..2 * cw], &y.v[0..cw], &y.v[cw..2 * cw]];
                let (mut a, mut b) = (vec![0u8; w * 3], vec![0u8; w * 3]);
                let bufs = || (vec![0i32; cw], vec![0i32; cw], vec![0i32; w], vec![0i32; w]);
                let (mut c1, mut c2, mut c3, mut c4) = bufs();
                yuv2rgb_row(&mut a, &y.y[yy * w..yy * w + w], c, ay, &mut c1, &mut c2, &mut c3, &mut c4, &k);
                let (mut d1, mut d2, mut d3, mut d4) = bufs();
                unsafe { yuv2rgb_row_avx2(&mut b, &y.y[yy * w..yy * w + w], c, ay, &mut d1, &mut d2, &mut d3, &mut d4, &k) };
                assert_eq!(a, b);
            }
            let rgb = yuv_to_rgb(&y, full, m);
            let (kr, kb) = kr_kb(m);
            let k = Rgb2Yuv { kr, kg: 1.0 - kr - kb, kb, ys: 219.0 / 255.0, yo: 16.0, cs: 224.0 / 255.0 };
            for row in 0..h {
                let src = &rgb[row * w * 3..(row + 1) * w * 3];
                let (mut a, mut b) = (vec![0u8; w], vec![0u8; w]);
                rgb2y_row(&mut a, src, &k);
                unsafe { rgb2y_row_avx2(&mut b, src, &k) };
                assert_eq!(a, b);
            }
        }
        let fx = filter_1d(w, 11, Kernel::Lanczos, 0.0);
        let (mut a, mut b) = (vec![0i16; 11], vec![0i16; 11]);
        hrow_any(&y.y[..w], &mut a, &fx);
        hrow_dispatch(&y.y[..w], &mut b, &fx);
        assert_eq!(a, b);
    }

    /// An exact 2:1 area downscale has a zero third tap everywhere: trimmed to two, same sums.
    #[test]
    fn trim_drops_zero_columns_only() {
        let f = filter_1d(3840, 1920, Kernel::Area, 0.0);
        assert_eq!(f.taps, 2);
        assert!(f.w.chunks(2).all(|c| c.iter().sum::<i32>() == ONE));
        let src: Vec<u8> = (0..64 * 4).map(|i| (i * 37 % 251) as u8).collect();
        let out = plane(&src, 64, 4, 64, 32, 2, Kernel::Area, (0.0, 0.0));
        // Each output is the mean of a 2x2 block (rounded).
        for (j, o) in out.iter().enumerate() {
            let (x, y) = (j % 32 * 2, j / 32 * 2);
            let s: u32 = [src[y * 64 + x], src[y * 64 + x + 1], src[(y + 1) * 64 + x], src[(y + 1) * 64 + x + 1]].iter().map(|&v| v as u32).sum();
            assert!((*o as i32 - (s as f64 / 4.0).round() as i32).abs() <= 1);
        }
    }

    #[test]
    fn rgb_roundtrip() {
        let mut d = vec![0u8; 4 * 4 * 3];
        for (i, p) in d.chunks_exact_mut(3).enumerate() {
            p.copy_from_slice(&[(i * 13) as u8, 200, 50]);
        }
        let y = rgb_to_yuv(&d, 4, 4, false, 1);
        let back = yuv_to_rgb(&y, false, 1);
        // Chroma is averaged, so only luma-dominant error remains; within a few levels on green.
        for (a, b) in d.chunks_exact(3).zip(back.chunks_exact(3)) {
            assert!((a[1] as i32 - b[1] as i32).abs() <= 30);
        }
    }
}
