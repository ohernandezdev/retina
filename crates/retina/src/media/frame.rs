//! Picture plumbing: planar views, area downscaling, rotation, YUV <-> RGB.

use crate::util::Rgb;

/// A borrowed planar 4:2:0 picture with strides.
#[derive(Clone, Copy)]
pub struct Planes<'a> {
    pub w: usize,
    pub h: usize,
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub sy: usize,
    pub suv: usize,
    /// The alpha plane (luma-sized, stride `sy`) of a VP8/VP9 stream decoded with its alpha.
    pub a: Option<&'a [u8]>,
    /// A high bit depth picture as the decoder made it: only for consumers that asked for it
    /// (`Video::hi_ok`); [`Yuv::from_planes`] and [`Planes::eight`] give its 8-bit version.
    /// `y`, `u` and `v` are then empty, or (hardware decoders, which convert as they copy the
    /// picture out) already hold that 8-bit version, rounded as [`Hi::to_yuv`] rounds.
    pub hi: Option<Hi<'a>>,
}

/// High bit depth 4:2:0 planes: `depth` bits (9 to 16) in `u16`, strides in samples.
#[derive(Clone, Copy)]
pub struct Hi<'a> {
    pub y: &'a [u16],
    pub u: &'a [u16],
    pub v: &'a [u16],
    pub sy: usize,
    pub suv: usize,
    pub depth: u32,
}

/// `dst[i] = min((src[i] + round) >> shift, 255)` for one row (high bit depth to 8 bits, as
/// FFmpeg converts without dithering). SSE2 / NEON 16 samples at a time: a saturating add
/// then the shift gives the same value (sums past 65535 shift to 255 or more, which the
/// packing saturates to 255 as `min` does).
pub fn to8_row(src: &[u16], dst: &mut [u8], shift: u32, round: u32) {
    let n = src.len().min(dst.len());
    // SAFETY: `dst` holds at least `n` bytes.
    unsafe { to8_raw(src, dst.as_mut_ptr(), n, shift, round) }
}

/// `to8_row` into `n` bytes at `dst` (which may be uninitialised), from `src[..n]`.
///
/// # Safety
///
/// `dst` is valid for `n` writes; `src` holds at least `n` samples.
unsafe fn to8_raw(src: &[u16], dst: *mut u8, n: usize, shift: u32, round: u32) {
    let n = n.min(src.len());
    let mut i = 0;
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // AVX2 is available; loads and stores stay inside the first `n` elements.
        i = to8_avx2(src, dst, n, shift, round);
    }
    #[cfg(target_arch = "x86_64")]
    // SSE2 is part of x86-64; loads and stores stay inside the first `n` elements.
    {
        use std::arch::x86_64::*;
        let r = _mm_set1_epi16(round as u16 as i16);
        let sh = _mm_cvtsi32_si128(shift as i32);
        while i + 16 <= n {
            let a = _mm_loadu_si128(src.as_ptr().add(i) as *const __m128i);
            let b = _mm_loadu_si128(src.as_ptr().add(i + 8) as *const __m128i);
            let a = _mm_srl_epi16(_mm_adds_epu16(a, r), sh);
            let b = _mm_srl_epi16(_mm_adds_epu16(b, r), sh);
            _mm_storeu_si128(dst.add(i) as *mut __m128i, _mm_packus_epi16(a, b));
            i += 16;
        }
    }
    #[cfg(target_arch = "aarch64")]
    // NEON is part of AArch64; loads and stores stay inside the first `n` elements.
    {
        use std::arch::aarch64::*;
        let r = vdupq_n_u16(round as u16);
        let sh = vdupq_n_s16(-(shift as i16));
        while i + 16 <= n {
            let a = vshlq_u16(vqaddq_u16(vld1q_u16(src.as_ptr().add(i)), r), sh);
            let b = vshlq_u16(vqaddq_u16(vld1q_u16(src.as_ptr().add(i + 8)), r), sh);
            vst1q_u8(dst.add(i), vcombine_u8(vqmovn_u16(a), vqmovn_u16(b)));
            i += 16;
        }
    }
    for k in i..n {
        *dst.add(k) = ((src[k] as u32 + round) >> shift).min(255) as u8;
    }
}

#[cfg(target_arch = "x86_64")]
fn avx2() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::is_x86_feature_detected!("avx2"))
}

/// `to8_row` 32 samples at a time; returns how many it did.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn to8_avx2(src: &[u16], dst: *mut u8, n: usize, shift: u32, round: u32) -> usize {
    use std::arch::x86_64::*;
    let r = _mm256_set1_epi16(round as u16 as i16);
    let sh = _mm_cvtsi32_si128(shift as i32);
    let mut i = 0;
    while i + 32 <= n {
        let a = _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i);
        let b = _mm256_loadu_si256(src.as_ptr().add(i + 16) as *const __m256i);
        let a = _mm256_srl_epi16(_mm256_adds_epu16(a, r), sh);
        let b = _mm256_srl_epi16(_mm256_adds_epu16(b, r), sh);
        // packus works within 128-bit lanes: put the 32 bytes back in order.
        let p = _mm256_permute4x64_epi64(_mm256_packus_epi16(a, b), 0b11_01_10_00);
        _mm256_storeu_si256(dst.add(i) as *mut __m256i, p);
        i += 32;
    }
    i
}

impl Hi<'_> {
    /// The 8-bit picture (`w` x `h`), rounded as FFmpeg converts without dithering. Bands of
    /// rows on rayon's threads, unless the caller already works on several pictures at once.
    pub fn to_yuv(&self, w: usize, h: usize) -> Yuv {
        use rayon::prelude::*;
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let shift = self.depth.saturating_sub(8);
        let round = if shift > 0 { 1u32 << (shift - 1) } else { 0 };
        let serial = crate::ff::scale::serial() || w * h < 1 << 18;
        // Every byte of each plane is written once, from the samples: no zeroing of 12 MB per
        // 4K picture first. Bands of 32 rows.
        let band = |dst: &mut [std::mem::MaybeUninit<u8>], pw: usize, src: &[u16], ss: usize| {
            if pw == 0 {
                return;
            }
            let rows = 32;
            let f = |(i, chunk): (usize, &mut [std::mem::MaybeUninit<u8>])| {
                for (k, d) in chunk.chunks_exact_mut(pw).enumerate() {
                    let r = i * rows + k;
                    // SAFETY: `d` holds `pw` bytes; `to8_raw` writes exactly those.
                    unsafe { to8_raw(&src[r * ss..r * ss + pw], d.as_mut_ptr() as *mut u8, pw, shift, round) };
                }
            };
            if serial {
                dst.chunks_mut(pw * rows).enumerate().for_each(f);
            } else {
                dst.par_chunks_mut(pw * rows).enumerate().for_each(f);
            }
        };
        let plane = |pw: usize, ph: usize, src: &[u16], ss: usize| -> Vec<u8> {
            let mut v: Vec<u8> = Vec::with_capacity(pw * ph);
            band(&mut v.spare_capacity_mut()[..pw * ph], pw, src, ss);
            // SAFETY: `band` wrote all of the first `pw * ph` bytes (every row of every band).
            unsafe { v.set_len(pw * ph) };
            v
        };
        Yuv { w, h, y: plane(w, h, self.y, self.sy), u: plane(cw, ch, self.u, self.suv), v: plane(cw, ch, self.v, self.suv) }
    }
}

impl<'a> Planes<'a> {
    /// The planes as 8 bits: `self` when they are, else the conversion kept in `keep`.
    pub fn eight<'b>(&'b self, keep: &'b mut Option<Yuv>) -> Planes<'b>
    where
        'a: 'b,
    {
        match self.hi {
            None => *self,
            Some(_) if !self.y.is_empty() => Planes { hi: None, ..*self },
            Some(hi) => {
                let y = keep.insert(hi.to_yuv(self.w, self.h));
                Planes { a: self.a, ..y.planes() }
            }
        }
    }
}

/// An owned, tightly packed 4:2:0 picture (chroma is `ceil(w/2) × ceil(h/2)`).
#[derive(Clone, Debug)]
pub struct Yuv {
    pub w: usize,
    pub h: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl Yuv {
    pub fn new(w: usize, h: usize) -> Yuv {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        Yuv { w, h, y: vec![16; w * h], u: vec![128; cw * ch], v: vec![128; cw * ch] }
    }
    pub fn planes(&self) -> Planes<'_> {
        Planes { w: self.w, h: self.h, y: &self.y, u: &self.u, v: &self.v, sy: self.w, suv: self.w.div_ceil(2), a: None, hi: None }
    }
    pub fn from_planes(p: &Planes) -> Yuv {
        if let Some(hi) = p.hi.filter(|_| p.y.is_empty()) {
            return hi.to_yuv(p.w, p.h);
        }
        let (cw, ch) = (p.w.div_ceil(2), p.h.div_ceil(2));
        let mut o = Yuv { w: p.w, h: p.h, y: Vec::with_capacity(p.w * p.h), u: Vec::with_capacity(cw * ch), v: Vec::with_capacity(cw * ch) };
        for r in 0..p.h {
            o.y.extend_from_slice(&p.y[r * p.sy..r * p.sy + p.w]);
        }
        for r in 0..ch {
            o.u.extend_from_slice(&p.u[r * p.suv..r * p.suv + cw]);
            o.v.extend_from_slice(&p.v[r * p.suv..r * p.suv + cw]);
        }
        o
    }
    /// Flip left to right (a mirrored track matrix).
    pub fn hflip(&self) -> Yuv {
        let flip = |p: &[u8], w: usize| -> Vec<u8> { p.chunks_exact(w.max(1)).flat_map(|r| r.iter().rev().copied()).collect() };
        let cw = self.w.div_ceil(2);
        Yuv { w: self.w, h: self.h, y: flip(&self.y, self.w), u: flip(&self.u, cw), v: flip(&self.v, cw) }
    }
    /// `Yuv::from_planes(p).rotate(deg)` without the intermediate copy.
    pub fn rotated_from_planes(p: &Planes, deg: i32) -> Yuv {
        if deg == 0 || p.hi.is_some() {
            return Yuv::from_planes(p).rotate(deg);
        }
        let (cw, ch) = (p.w.div_ceil(2), p.h.div_ceil(2));
        let (nw, nh) = if deg == 180 { (p.w, p.h) } else { (p.h, p.w) };
        Yuv { w: nw, h: nh, y: rot_strided(p.y, p.sy, p.w, p.h, deg), u: rot_strided(p.u, p.suv, cw, ch, deg), v: rot_strided(p.v, p.suv, cw, ch, deg) }
    }
    /// Rotate clockwise by 90, 180 or 270 degrees (display rotation).
    pub fn rotate(&self, deg: i32) -> Yuv {
        if deg == 0 {
            return self.clone();
        }
        let (cw, ch) = (self.w.div_ceil(2), self.h.div_ceil(2));
        let (nw, nh) = if deg == 180 { (self.w, self.h) } else { (self.h, self.w) };
        Yuv { w: nw, h: nh, y: rot(&self.y, self.w, self.h, deg), u: rot(&self.u, cw, ch, deg), v: rot(&self.v, cw, ch, deg) }
    }
}

fn rot(p: &[u8], w: usize, h: usize, deg: i32) -> Vec<u8> {
    rot_strided(p, w, w, h, deg)
}

/// Transpose a 16 x 16 block (rows `stride` apart, read from the last row up when `up`) into
/// `o` (rows `ostride` apart): o[i][k] = p[k][i] (p[15 - k][i] when `up`).
#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn transpose16(p: *const u8, stride: usize, up: bool, o: *mut u8, ostride: isize) {
    use std::arch::x86_64::*;
    let mut r = [_mm_setzero_si128(); 16];
    for (k, v) in r.iter_mut().enumerate() {
        let row = if up { 15 - k } else { k };
        *v = _mm_loadu_si128(p.add(row * stride) as *const __m128i);
    }
    // Four rounds of interleaving: bytes, 16-bit pairs, 32-bit groups, 64-bit halves.
    let mut a = [_mm_setzero_si128(); 16];
    for i in 0..8 {
        a[2 * i] = _mm_unpacklo_epi8(r[2 * i], r[2 * i + 1]);
        a[2 * i + 1] = _mm_unpackhi_epi8(r[2 * i], r[2 * i + 1]);
    }
    let mut b = [_mm_setzero_si128(); 16];
    for i in 0..4 {
        for j in 0..2 {
            b[4 * i + 2 * j] = _mm_unpacklo_epi16(a[4 * i + j], a[4 * i + 2 + j]);
            b[4 * i + 2 * j + 1] = _mm_unpackhi_epi16(a[4 * i + j], a[4 * i + 2 + j]);
        }
    }
    let mut c = [_mm_setzero_si128(); 16];
    for i in 0..2 {
        for j in 0..4 {
            c[8 * i + 2 * j] = _mm_unpacklo_epi32(b[8 * i + j], b[8 * i + 4 + j]);
            c[8 * i + 2 * j + 1] = _mm_unpackhi_epi32(b[8 * i + j], b[8 * i + 4 + j]);
        }
    }
    for j in 0..8 {
        let lo = _mm_unpacklo_epi64(c[j], c[8 + j]);
        let hi = _mm_unpackhi_epi64(c[j], c[8 + j]);
        let (r0, r1) = transposed_rows(j);
        _mm_storeu_si128(o.offset(r0 as isize * ostride) as *mut __m128i, lo);
        _mm_storeu_si128(o.offset(r1 as isize * ostride) as *mut __m128i, hi);
    }
}

/// Which two output rows the j-th pair of the last interleaving round holds.
#[cfg(target_arch = "x86_64")]
#[inline]
fn transposed_rows(j: usize) -> (usize, usize) {
    // After the byte, 16-bit and 32-bit rounds, c[j] holds columns 2j and 2j+1 of rows 0-7
    // (and c[8 + j] of rows 8-15): the 64-bit round makes columns 2j and 2j+1 whole.
    (2 * j, 2 * j + 1)
}

/// Rotate the source samples of columns `xs` and rows `ys` into `o` (90 or 270 degrees).
#[cfg(target_arch = "x86_64")]
fn rot_region(p: &[u8], stride: usize, w: usize, h: usize, deg: i32, xs: std::ops::Range<usize>, ys: std::ops::Range<usize>, o: &mut [u8]) {
    for y in ys {
        for x in xs.clone() {
            let v = p[y * stride + x];
            if deg == 90 {
                o[x * h + (h - 1 - y)] = v;
            } else {
                o[(w - 1 - x) * h + y] = v;
            }
        }
    }
}

/// `rot` of a plane whose rows are `stride` samples apart.
fn rot_strided(p: &[u8], stride: usize, w: usize, h: usize, deg: i32) -> Vec<u8> {
    let mut o = vec![0u8; w * h];
    #[cfg(target_arch = "x86_64")]
    if (deg == 90 || deg == 270) && w >= 16 && h >= 16 && p.len() >= stride * (h - 1) + w {
        // 16 x 16 blocks through SSE2 registers; the edges below by the tiled loop.
        let (w16, h16) = (w / 16 * 16, h / 16 * 16);
        for y0 in (0..h16).step_by(16) {
            for x0 in (0..w16).step_by(16) {
                // SAFETY: the block lies inside the plane (y0 + 15 < h, x0 + 15 < w), and
                // its transposed rows inside `o` (h x w samples).
                unsafe {
                    if deg == 90 {
                        // New row x, columns h-1-y: rows read bottom-up land in order.
                        transpose16(p.as_ptr().add(y0 * stride + x0), stride, true, o.as_mut_ptr().add(x0 * h + (h - 16 - y0)), h as isize);
                    } else {
                        // New row w-1-x (upwards as x grows), columns y.
                        transpose16(p.as_ptr().add(y0 * stride + x0), stride, false, o.as_mut_ptr().add((w - 1 - x0) * h + y0), -(h as isize));
                    }
                }
            }
        }
        // The right and bottom edges, sample by sample.
        rot_region(p, stride, w, h, deg, w16..w, 0..h, &mut o);
        rot_region(p, stride, w, h, deg, 0..w16, h16..h, &mut o);
        return o;
    }
    // 90 and 270 degrees go tile by tile (32 x 32 samples): the column-wise writes of a
    // plain loop miss the cache on every sample of a large picture.
    const T: usize = 32;
    match deg {
        90 => {
            // New size h × w; new(x, y) = old(y, h - 1 - x).
            for y0 in (0..h).step_by(T) {
                let y1 = (y0 + T).min(h);
                for x0 in (0..w).step_by(T) {
                    let x1 = (x0 + T).min(w);
                    for x in x0..x1 {
                        let row = &mut o[x * h..x * h + h];
                        for y in y0..y1 {
                            row[h - 1 - y] = p[y * stride + x];
                        }
                    }
                }
            }
        }
        180 => {
            for y in 0..h {
                for x in 0..w {
                    o[w * h - 1 - (y * w + x)] = p[y * stride + x];
                }
            }
        }
        _ => {
            for y0 in (0..h).step_by(T) {
                let y1 = (y0 + T).min(h);
                for x0 in (0..w).step_by(T) {
                    let x1 = (x0 + T).min(w);
                    for x in x0..x1 {
                        let row = &mut o[(w - 1 - x) * h..(w - 1 - x) * h + h];
                        for y in y0..y1 {
                            row[y] = p[y * stride + x];
                        }
                    }
                }
            }
        }
    }
    o
}

/// Weights of an area (box) resampler from `n` source samples to `m`, 16.16 fixed point:
/// for every output sample, the first source index and the weights of the sources it covers.
fn area_taps(n: usize, m: usize) -> Vec<(usize, Vec<u32>)> {
    let scale = n as f64 / m as f64;
    (0..m)
        .map(|i| {
            let (a, b) = (i as f64 * scale, (i + 1) as f64 * scale);
            let first = a.floor() as usize;
            let last = (b.ceil() as usize).min(n).max(first + 1);
            let mut w: Vec<f64> = (first..last).map(|k| (b.min(k as f64 + 1.0) - a.max(k as f64)).max(0.0)).collect();
            let s: f64 = w.iter().sum();
            w.iter_mut().for_each(|x| *x /= s);
            // Integer weights that sum to exactly 65536.
            let mut iw: Vec<u32> = w.iter().map(|x| (x * 65536.0).round() as u32).collect();
            let sum: u32 = iw.iter().sum();
            let big = iw.iter().enumerate().max_by_key(|(_, v)| **v).map(|(k, _)| k).unwrap_or(0);
            iw[big] = (iw[big] as i64 + 65536 - sum as i64) as u32;
            (first, iw)
        })
        .collect()
}

/// Area-downscale (or upscale by replication) one plane to `dw × dh`.
pub fn scale_plane(src: &[u8], sw: usize, sh: usize, stride: usize, dw: usize, dh: usize) -> Vec<u8> {
    AreaScale::new(sw, sh, dw, dh).apply(src, stride)
}

struct AreaScale {
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    horizontal: Vec<(usize, Vec<u32>)>,
    vertical: Vec<(usize, Vec<u32>)>,
    used_rows: Vec<bool>,
}

impl AreaScale {
    fn new(sw: usize, sh: usize, dw: usize, dh: usize) -> Self {
        let mut plan = Self { sw, sh, dw, dh, horizontal: vec![], vertical: vec![], used_rows: vec![] };
        if sw == dw && sh == dh {
            return plan;
        }
        plan.horizontal = area_taps(sw, dw);
        // Vertical weights at 14 bits so that the sums stay in u32.
        plan.vertical = area_taps(sh, dh)
            .into_iter()
            .map(|(f, w)| {
                let mut w: Vec<u32> = w.iter().map(|x| (x + 2) >> 2).collect();
                let s: u32 = w.iter().sum();
                let big = w.iter().enumerate().max_by_key(|(_, v)| **v).map(|(k, _)| k).unwrap_or(0);
                w[big] = (w[big] as i64 + 16384 - s as i64) as u32;
                (f, w)
            })
            .collect();
        plan.used_rows = vec![false; sh];
        for (first, w) in &plan.vertical {
            plan.used_rows[*first..*first + w.len()].fill(true);
        }
        plan
    }

    fn apply(&self, src: &[u8], stride: usize) -> Vec<u8> {
        let Self { sw, sh, dw, dh, .. } = *self;
        if sw == dw && sh == dh {
            let mut o = Vec::with_capacity(dw * dh);
            for r in 0..sh {
                o.extend_from_slice(&src[r * stride..r * stride + sw]);
            }
            return o;
        }
        // Horizontal pass, only on the source rows the output uses; results at 8.8 fixed point.
        let mut tmp = vec![0u32; dw * sh];
        for r in 0..sh {
            if !self.used_rows[r] {
                continue;
            }
            let row = &src[r * stride..r * stride + sw];
            let out = &mut tmp[r * dw..(r + 1) * dw];
            for (sample, (first, weights)) in out.iter_mut().zip(&self.horizontal) {
                let input = &row[*first..*first + weights.len()];
                let acc: u32 = match (input, weights.as_slice()) {
                    ([a], [x]) => u32::from(*a) * x,
                    ([a, b], [x, y]) => u32::from(*a) * x + u32::from(*b) * y,
                    ([a, b, c], [x, y, z]) => u32::from(*a) * x + u32::from(*b) * y + u32::from(*c) * z,
                    ([a, b, c, d], [x, y, z, t]) => u32::from(*a) * x + u32::from(*b) * y + u32::from(*c) * z + u32::from(*d) * t,
                    _ => input.iter().zip(weights).map(|(&v, &w)| u32::from(v) * w).sum(),
                };
                *sample = acc >> 8;
            }
        }
        let mut o = vec![0u8; dw * dh];
        let mut acc = vec![0u32; dw];
        for (y, (first, w)) in self.vertical.iter().enumerate() {
            acc.iter_mut().for_each(|a| *a = 0);
            for (k, &wk) in w.iter().enumerate() {
                let row = &tmp[(first + k) * dw..(first + k + 1) * dw];
                for (a, &v) in acc.iter_mut().zip(row) {
                    *a += v * wk;
                }
            }
            for (o, &a) in o[y * dw..(y + 1) * dw].iter_mut().zip(&acc) {
                *o = ((a + (1 << 21)) >> 22).min(255) as u8;
            }
        }
        o
    }
}

/// Area-resample a 4:2:0 picture to `w × h` (any size; chroma `ceil(w/2) × ceil(h/2)`).
pub fn resize_yuv(p: &Planes, w: usize, h: usize) -> Yuv {
    let (cw, ch) = (p.w.div_ceil(2), p.h.div_ceil(2));
    Yuv {
        w,
        h,
        y: scale_plane(p.y, p.w, p.h, p.sy, w, h),
        u: scale_plane(p.u, cw, ch, p.suv, w.div_ceil(2), h.div_ceil(2)),
        v: scale_plane(p.v, cw, ch, p.suv, w.div_ceil(2), h.div_ceil(2)),
    }
}

/// Luma as full-range grey (what `-pix_fmt gray` delivers): limited range is expanded.
pub fn gray(p: &Planes, full_range: bool, dw: usize, dh: usize) -> Vec<u8> {
    let mut g = scale_plane(p.y, p.w, p.h, p.sy, dw, dh);
    if !full_range {
        let lut = expand_lut();
        g.iter_mut().for_each(|v| *v = lut[*v as usize]);
    }
    g
}

fn expand_lut() -> [u8; 256] {
    let mut l = [0u8; 256];
    for (i, v) in l.iter_mut().enumerate() {
        *v = (((i as i32 - 16) * 255 * 2 + 219) / (219 * 2)).clamp(0, 255) as u8;
    }
    l
}

/// Limited-range 4:2:0 at `dw × dh` (both even), whatever the source range.
pub fn yuv420(p: &Planes, full_range: bool, dw: usize, dh: usize) -> Yuv {
    Yuv420Scaler::new(p.w, p.h, dw, dh).apply(p, full_range)
}

pub(crate) struct Yuv420Scaler {
    luma: AreaScale,
    chroma: AreaScale,
}

impl Yuv420Scaler {
    pub(crate) fn new(sw: usize, sh: usize, dw: usize, dh: usize) -> Self {
        Self { luma: AreaScale::new(sw, sh, dw, dh), chroma: AreaScale::new(sw.div_ceil(2), sh.div_ceil(2), dw / 2, dh / 2) }
    }

    pub(crate) fn apply(&self, p: &Planes, full_range: bool) -> Yuv {
        if (p.w, p.h) != (self.luma.sw, self.luma.sh) {
            return yuv420(p, full_range, self.luma.dw, self.luma.dh);
        }
        let mut o = Yuv { w: self.luma.dw, h: self.luma.dh, y: self.luma.apply(p.y, p.sy), u: self.chroma.apply(p.u, p.suv), v: self.chroma.apply(p.v, p.suv) };
        if full_range {
            o.y.iter_mut().for_each(|v| *v = (16 + (*v as u32 * 219 + 127) / 255) as u8);
            for c in [&mut o.u, &mut o.v] {
                c.iter_mut().for_each(|v| *v = (128 + ((*v as i32 - 128) * 224 + if *v >= 128 { 127 } else { -127 }) / 255) as u8);
            }
        }
        o
    }
}

/// Colour conversion coefficients, 16.16: (r_v, g_u, g_v, b_u) for the given matrix.
fn coeffs(matrix: u32) -> (i32, i32, i32, i32) {
    match matrix {
        // BT.709
        1 => (103206, 12276, 30679, 121609),
        // BT.2020 non-constant
        9 => (96639, 10784, 37444, 123299),
        // BT.601
        _ => (91881, 22554, 46802, 116130),
    }
}

/// Planar YUV to packed RGB at native size. `matrix` as in the SPS (1 = BT.709, else BT.601).
pub fn to_rgb(p: &Planes, full_range: bool, matrix: u32) -> Rgb {
    let (rv, gu, gv, bu) = coeffs(matrix);
    let mut img = Rgb::new(p.w, p.h);
    // Limited range: scale luma by 255/219 and chroma by 255/224.
    let (ys, cs, yo) = if full_range { (65536, 65536, 0) } else { (76309, 74584, 16) };
    for y in 0..p.h {
        let yr = &p.y[y * p.sy..y * p.sy + p.w];
        let ur = &p.u[(y / 2) * p.suv..];
        let vr = &p.v[(y / 2) * p.suv..];
        let out = &mut img.data[y * p.w * 3..(y + 1) * p.w * 3];
        for x in 0..p.w {
            let l = (yr[x] as i32 - yo) * ys;
            let u = ((ur[x / 2] as i32 - 128) * cs) >> 16;
            let v = ((vr[x / 2] as i32 - 128) * cs) >> 16;
            let r = (l + rv * v + 32768) >> 16;
            let g = (l - gu * u - gv * v + 32768) >> 16;
            let b = (l + bu * u + 32768) >> 16;
            out[x * 3] = r.clamp(0, 255) as u8;
            out[x * 3 + 1] = g.clamp(0, 255) as u8;
            out[x * 3 + 2] = b.clamp(0, 255) as u8;
        }
    }
    img
}

/// Packed RGB to limited-range BT.601 4:2:0 (chroma averaged over 2×2), for the encoder.
pub fn from_rgb(img: &Rgb) -> Yuv {
    let (w, h) = (img.w, img.h);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut o = Yuv { w, h, y: vec![0; w * h], u: vec![0; cw * ch], v: vec![0; cw * ch] };
    for (i, px) in img.data.chunks_exact(3).enumerate() {
        let (r, g, b) = (px[0] as i32, px[1] as i32, px[2] as i32);
        o.y[i] = ((16829 * r + 33039 * g + 6416 * b + (16 << 16) + 32768) >> 16) as u8;
    }
    for cy in 0..ch {
        for cx in 0..cw {
            let (mut r, mut g, mut b, mut n) = (0i32, 0i32, 0i32, 0i32);
            for dy in 0..2 {
                for dx in 0..2 {
                    let (x, y) = (cx * 2 + dx, cy * 2 + dy);
                    if x < w && y < h {
                        let p = &img.data[(y * w + x) * 3..];
                        r += p[0] as i32;
                        g += p[1] as i32;
                        b += p[2] as i32;
                        n += 1;
                    }
                }
            }
            let (r, g, b) = (r / n, g / n, b / n);
            o.u[cy * cw + cx] = ((-9714 * r - 19070 * g + 28784 * b + (128 << 16) + 32768) >> 16).clamp(0, 255) as u8;
            o.v[cy * cw + cx] = ((28784 * r - 24103 * g - 4681 * b + (128 << 16) + 32768) >> 16).clamp(0, 255) as u8;
        }
    }
    o
}

/// Bilinear resize of an RGB image (any direction); area when shrinking by 2× or more.
pub fn resize_rgb(img: &Rgb, nw: usize, nh: usize) -> Rgb {
    if img.w == nw && img.h == nh {
        return img.clone();
    }
    if nw * 2 <= img.w && nh * 2 <= img.h {
        let mut out = Rgb::new(nw, nh);
        let mut planes = [vec![0u8; img.w * img.h], vec![0u8; img.w * img.h], vec![0u8; img.w * img.h]];
        for (i, px) in img.data.chunks_exact(3).enumerate() {
            for c in 0..3 {
                planes[c][i] = px[c];
            }
        }
        let scaled: Vec<Vec<u8>> = planes.iter().map(|p| scale_plane(p, img.w, img.h, img.w, nw, nh)).collect();
        for i in 0..nw * nh {
            for c in 0..3 {
                out.data[i * 3 + c] = scaled[c][i];
            }
        }
        return out;
    }
    let mut out = Rgb::new(nw, nh);
    let (sx, sy) = (img.w as f32 / nw as f32, img.h as f32 / nh as f32);
    for y in 0..nh {
        let fy = ((y as f32 + 0.5) * sy - 0.5).clamp(0.0, (img.h - 1) as f32);
        let (y0, ty) = (fy.floor() as usize, fy.fract());
        let y1 = (y0 + 1).min(img.h - 1);
        for x in 0..nw {
            let fx = ((x as f32 + 0.5) * sx - 0.5).clamp(0.0, (img.w - 1) as f32);
            let (x0, tx) = (fx.floor() as usize, fx.fract());
            let x1 = (x0 + 1).min(img.w - 1);
            for c in 0..3 {
                let p = |xx: usize, yy: usize| img.data[(yy * img.w + xx) * 3 + c] as f32;
                let v = (p(x0, y0) * (1.0 - tx) + p(x1, y0) * tx) * (1.0 - ty) + (p(x0, y1) * (1.0 - tx) + p(x1, y1) * tx) * ty;
                out.data[(y * nw + x) * 3 + c] = (v + 0.5) as u8;
            }
        }
    }
    out
}

/// One RGB colour to limited-range Y, U, V with the given matrix (1 = BT.709, else BT.601).
pub fn rgb_to_yuv_px(r: u8, g: u8, b: u8, matrix: u32) -> (u8, u8, u8) {
    let (kr, kb) = if matrix == 1 { (0.2126, 0.0722) } else { (0.299, 0.114) };
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let y = kr * r + (1.0 - kr - kb) * g + kb * b;
    let u = (b - y) / (2.0 * (1.0 - kb));
    let v = (r - y) / (2.0 * (1.0 - kr));
    let c = |x: f64| x.round().clamp(0.0, 255.0) as u8;
    (c(16.0 + 219.0 * y), c(128.0 + 224.0 * u), c(128.0 + 224.0 * v))
}

/// Blend an RGBA overlay (straight alpha) into a limited-range 4:2:0 picture at `(x0, y0)`.
pub fn blend_rgba(dst: &mut Yuv, ov: &[u8], ow: usize, oh: usize, x0: i64, y0: i64, opacity: f32, matrix: u32) {
    let (w, h) = (dst.w as i64, dst.h as i64);
    let cw = dst.w.div_ceil(2);
    // Chroma accumulators per 2x2 block touched.
    let mut chroma: std::collections::HashMap<(usize, usize), (f32, f32, f32)> = Default::default();
    for oy in 0..oh {
        let y = y0 + oy as i64;
        if y < 0 || y >= h {
            continue;
        }
        for ox in 0..ow {
            let x = x0 + ox as i64;
            if x < 0 || x >= w {
                continue;
            }
            let p = &ov[(oy * ow + ox) * 4..(oy * ow + ox) * 4 + 4];
            let a = p[3] as f32 / 255.0 * opacity;
            if a <= 0.0 {
                continue;
            }
            let (py, pu, pv) = rgb_to_yuv_px(p[0], p[1], p[2], matrix);
            let i = (y * w + x) as usize;
            dst.y[i] = (dst.y[i] as f32 * (1.0 - a) + py as f32 * a).round() as u8;
            let e = chroma.entry(((x / 2) as usize, (y / 2) as usize)).or_insert((0.0, 0.0, 0.0));
            e.0 += a / 4.0;
            e.1 += pu as f32 * a / 4.0;
            e.2 += pv as f32 * a / 4.0;
        }
    }
    for ((cx, cy), (a, u, v)) in chroma {
        let i = cy * cw + cx;
        if i < dst.u.len() && a > 0.0 {
            let a = a.min(1.0);
            dst.u[i] = (dst.u[i] as f32 * (1.0 - a) + u).round().clamp(0.0, 255.0) as u8;
            dst.v[i] = (dst.v[i] as f32 * (1.0 - a) + v).round().clamp(0.0, 255.0) as u8;
        }
    }
}

#[cfg(test)]
mod rot_tests {
    use super::*;

    fn naive(p: &[u8], w: usize, h: usize, deg: i32) -> Vec<u8> {
        let mut o = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let v = p[y * w + x];
                match deg {
                    90 => o[x * h + (h - 1 - y)] = v,
                    180 => o[w * h - 1 - (y * w + x)] = v,
                    _ => o[(w - 1 - x) * h + y] = v,
                }
            }
        }
        o
    }

    #[test]
    fn tiled_rotation_matches_the_plain_loop() {
        for (w, h) in [(1, 1), (3, 5), (16, 16), (31, 33), (64, 32), (70, 45), (161, 97)] {
            let p: Vec<u8> = (0..w * h).map(|i| (i * 7 + i / 13) as u8).collect();
            for deg in [90, 180, 270] {
                assert_eq!(rot(&p, w, h, deg), naive(&p, w, h, deg), "{w}x{h} {deg}");
            }
            // A strided source gives the same result.
            let stride = w + 9;
            let mut q = vec![0u8; stride * h];
            for y in 0..h {
                q[y * stride..y * stride + w].copy_from_slice(&p[y * w..y * w + w]);
            }
            for deg in [90, 180, 270] {
                assert_eq!(rot_strided(&q, stride, w, h, deg), naive(&p, w, h, deg), "{w}x{h} {deg} strided");
            }
        }
    }
}
