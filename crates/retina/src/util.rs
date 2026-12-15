//! Small shared pieces: deterministic RNG, RGB images, geometry.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// PCG64 (XSL-RR 128/64). The only source of randomness in the generators.
#[derive(Clone)]
pub struct Pcg64 {
    state: u128,
    inc: u128,
}

const PCG_MULT: u128 = 0x2360_ED05_1FC6_5DA4_4385_DF64_9FCC_F645;

impl Pcg64 {
    pub fn new(seed: u64, stream: u64) -> Self {
        let mut r = Pcg64 { state: 0, inc: ((stream as u128) << 1) | 1 };
        r.next_u64();
        r.state = r.state.wrapping_add(seed as u128 | ((seed as u128) << 64));
        r.next_u64();
        r
    }
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_mul(PCG_MULT).wrapping_add(self.inc);
        let rot = (self.state >> 122) as u32;
        let xored = ((self.state >> 64) as u64) ^ (self.state as u64);
        xored.rotate_right(rot)
    }
    /// Uniform in [0, 1).
    pub fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.f64()
    }
    /// Uniform integer in [0, n).
    pub fn below(&mut self, n: usize) -> usize {
        ((self.f64() * n as f64) as usize).min(n.saturating_sub(1))
    }
    pub fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
    pub fn chance(&mut self, p: f64) -> bool {
        self.f64() < p
    }
    /// Approximately N(0, 1): sum of 4 uniforms, variance-normalised.
    pub fn gauss(&mut self) -> f64 {
        let s: f64 = (0..4).map(|_| self.f64()).sum();
        (s - 2.0) * 1.732_050_8
    }
}

/// Axis-aligned rectangle in pixels, `x1`/`y1` exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Rect {
    pub fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Rect { x0, y0, x1, y1 }
    }
    pub fn from_arr(a: [i32; 4]) -> Self {
        Rect::new(a[0], a[1], a[2], a[3])
    }
    pub fn arr(&self) -> [i32; 4] {
        [self.x0, self.y0, self.x1, self.y1]
    }
    pub fn w(&self) -> i32 {
        (self.x1 - self.x0).max(0)
    }
    pub fn h(&self) -> i32 {
        (self.y1 - self.y0).max(0)
    }
    pub fn area(&self) -> i64 {
        self.w() as i64 * self.h() as i64
    }
    pub fn intersect(&self, o: &Rect) -> Rect {
        Rect::new(self.x0.max(o.x0), self.y0.max(o.y0), self.x1.min(o.x1), self.y1.min(o.y1))
    }
    pub fn union(&self, o: &Rect) -> Rect {
        Rect::new(self.x0.min(o.x0), self.y0.min(o.y0), self.x1.max(o.x1), self.y1.max(o.y1))
    }
    pub fn iou(&self, o: &Rect) -> f64 {
        let i = self.intersect(o).area() as f64;
        let u = self.area() as f64 + o.area() as f64 - i;
        if u <= 0.0 {
            0.0
        } else {
            i / u
        }
    }
    /// Fraction of `inner` that lies inside `self`.
    pub fn contains_frac(&self, inner: &Rect) -> f64 {
        let a = inner.area() as f64;
        if a <= 0.0 {
            0.0
        } else {
            self.intersect(inner).area() as f64 / a
        }
    }
    pub fn pad(&self, p: i32) -> Rect {
        Rect::new(self.x0 - p, self.y0 - p, self.x1 + p, self.y1 + p)
    }
    pub fn clamp(&self, w: i32, h: i32) -> Rect {
        Rect::new(self.x0.clamp(0, w), self.y0.clamp(0, h), self.x1.clamp(0, w), self.y1.clamp(0, h))
    }
    /// Gap between two rectangles (0 when they touch or overlap), Chebyshev.
    pub fn gap(&self, o: &Rect) -> i32 {
        let dx = (o.x0 - self.x1).max(self.x0 - o.x1).max(0);
        let dy = (o.y0 - self.y1).max(self.y0 - o.y1).max(0);
        dx.max(dy)
    }
    pub fn center(&self) -> (f64, f64) {
        ((self.x0 + self.x1) as f64 * 0.5, (self.y0 + self.y1) as f64 * 0.5)
    }
}

/// 8-bit RGB image, row-major.
#[derive(Clone)]
pub struct Rgb {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

impl Rgb {
    pub fn new(w: usize, h: usize) -> Self {
        Rgb { w, h, data: vec![0; w * h * 3] }
    }
    pub fn crop(&self, r: &Rect) -> Rgb {
        let r = r.clamp(self.w as i32, self.h as i32);
        let (cw, ch) = (r.w() as usize, r.h() as usize);
        let mut out = Rgb::new(cw, ch);
        for y in 0..ch {
            let s = ((r.y0 as usize + y) * self.w + r.x0 as usize) * 3;
            out.data[y * cw * 3..(y + 1) * cw * 3].copy_from_slice(&self.data[s..s + cw * 3]);
        }
        out
    }
    /// Box-filter resize (area average when shrinking, nearest-box when enlarging).
    pub fn resize(&self, nw: usize, nh: usize) -> Rgb {
        if nw == self.w && nh == self.h {
            return self.clone();
        }
        let (nw, nh) = (nw.max(1), nh.max(1));
        // Horizontal pass into f32, then vertical.
        let wx = box_weights(self.w, nw);
        let wy = box_weights(self.h, nh);
        let mut tmp = vec![0f32; nw * self.h * 3];
        for y in 0..self.h {
            let row = &self.data[y * self.w * 3..(y + 1) * self.w * 3];
            for (x, taps) in wx.iter().enumerate() {
                let mut acc = [0f32; 3];
                for &(sx, wgt) in taps {
                    for c in 0..3 {
                        acc[c] += row[sx * 3 + c] as f32 * wgt;
                    }
                }
                tmp[(y * nw + x) * 3..(y * nw + x) * 3 + 3].copy_from_slice(&acc);
            }
        }
        let mut out = Rgb::new(nw, nh);
        for (y, taps) in wy.iter().enumerate() {
            for x in 0..nw {
                let mut acc = [0f32; 3];
                for &(sy, wgt) in taps {
                    for c in 0..3 {
                        acc[c] += tmp[(sy * nw + x) * 3 + c] * wgt;
                    }
                }
                for c in 0..3 {
                    out.data[(y * nw + x) * 3 + c] = acc[c].round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        out
    }
    pub fn luma(&self) -> Vec<u8> {
        self.data.chunks_exact(3).map(|p| ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8).collect()
    }
    /// Write the image as a PNG through a new temporary file renamed over `path`
    /// ([`crate::media::write_new`]): a symlink planted at `path` is replaced, never followed.
    pub fn write_png(&self, path: &Path) -> Result<()> {
        let mut bytes = Vec::with_capacity(self.data.len() / 2 + 1024);
        {
            let mut enc = png::Encoder::new(&mut bytes, self.w as u32, self.h as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            let mut w = enc.write_header()?;
            w.write_image_data(&self.data)?;
            w.finish()?;
        }
        crate::media::write_new(path, &bytes).with_context(|| format!("write {}", path.display()))
    }
}

/// For each destination sample, the source samples and weights of a box filter.
fn box_weights(src: usize, dst: usize) -> Vec<Vec<(usize, f32)>> {
    let scale = src as f64 / dst as f64;
    (0..dst)
        .map(|d| {
            let a = d as f64 * scale;
            let b = (d as f64 + 1.0) * scale;
            let (i0, i1) = (a.floor() as usize, (b.ceil() as usize).min(src));
            let mut taps = Vec::with_capacity(i1 - i0);
            let mut total = 0.0;
            for i in i0..i1.max(i0 + 1) {
                let ov = (b.min(i as f64 + 1.0) - a.max(i as f64)).max(0.0);
                if ov > 1e-9 {
                    taps.push((i.min(src - 1), ov as f32));
                    total += ov;
                }
            }
            if taps.is_empty() {
                taps.push((i0.min(src - 1), 1.0));
                total = 1.0;
            }
            for t in &mut taps {
                t.1 /= total as f32;
            }
            taps
        })
        .collect()
}

pub fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let m = v.len() / 2;
    let (_, x, _) = v.select_nth_unstable_by(m, |a, b| a.total_cmp(b));
    *x
}

pub fn median_f64(v: &[f64]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    s[s.len() / 2]
}

pub fn percentile(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    s[(((s.len() - 1) as f64) * p).round() as usize]
}

pub fn sha256_file(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    Ok(Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
}

/// Development: with `RETINA_TIMING` set, print how long the process has run at a named point
/// (stderr). Used to see where an `analyze` spends its time.
pub fn phase(name: &str) {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let t0 = *START.get_or_init(std::time::Instant::now);
    if std::env::var_os("RETINA_TIMING").is_some() {
        eprintln!("[timing] {:>8.2} s  {name}", t0.elapsed().as_secs_f64());
    }
}
