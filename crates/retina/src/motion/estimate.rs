//! Pixel motion between two pictures (RM-03): point correspondences by block matching or by
//! pyramidal optical flow, and one robust fit of translation and uniform scale over them.
//!
//! Everything here works on luma planes in **working pixels**: index coordinates where pixel
//! `(i, j)` has its centre at `(i, j)`. The caller converts to media pixels. The two point
//! trackers are interchangeable: they get the same points, the same windows and the same validity
//! checks (normalized cross-correlation and a forward-backward check), and their vectors go
//! through the same fits, so a comparison measures the trackers alone.
//!
//! Matching is normalized per window (zero mean, unit contrast): a uniform change of brightness or
//! contrast inside a window does not move a match. Brightness is measured apart, from the matched
//! windows' means and contrasts.
//!
//! Nothing here reads files, labels or timing: only pictures and boxes.

use crate::util::Pcg64;
use rayon::prelude::*;

/// The point tracker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Exhaustive zero-mean normalized cross-correlation over a small window at each pyramid
    /// level, coarse to fine, with a parabolic sub-pixel fit.
    Block,
    /// Pyramidal Lucas-Kanade (iterative Gauss-Newton on each level), with each window
    /// normalized to the template's mean and contrast.
    Flow,
}

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Method::Block => "block",
            Method::Flow => "flow",
        }
    }
    pub fn parse(s: &str) -> Option<Method> {
        match s {
            "block" => Some(Method::Block),
            "flow" => Some(Method::Flow),
            _ => None,
        }
    }
}

/// The default tracker, chosen by the rule fixed in bench/motion/rm03/README.md: on the
/// development scenes the two trackers' failures and coverage were within the rule's margins
/// (flow had fewer failures), and flow used about a sixth of block matching's CPU per pair.
pub const DEFAULT_METHOD: Method = Method::Flow;

/// Pyramid levels at most (level 0 is the working picture).
pub const MAX_LEVELS: usize = 5;
/// The top level's shorter side is at least this many pixels.
pub const MIN_TOP_SIDE: usize = 16;
/// Window radius of the global grid's points (a 15x15 window).
pub const GLOBAL_RADIUS: usize = 7;
/// Largest window radius in a region.
pub const MAX_REGION_RADIUS: usize = 7;
/// Gauss-Newton iterations per level at most (flow).
pub const LK_ITERS: usize = 20;
/// Block search: +-4 positions at the top level, +-2 below.
pub const BLOCK_TOP_RANGE: i32 = 4;
pub const BLOCK_RANGE: i32 = 2;
/// A match counts when its windows correlate at least this much (zero-mean, normalized)...
pub const NCC_MIN: f32 = 0.85;
/// ... and tracking back lands within this many working pixels of the start.
pub const FB_MAX: f32 = 0.75;
/// A window is textured when the smaller eigenvalue of its gradient structure tensor, per
/// pixel, is at least this (luma 0-255 squared per pixel squared): edges alone and flat areas
/// cannot fix a 2-D displacement.
pub const TEX_MIN: f32 = 4.0;
/// A point follows a model when it lands within this many working pixels of the prediction.
pub const TAU: f64 = 0.75;
pub const RANSAC_ITERS: usize = 200;
/// Fewest textured points for a global estimate, and for a region.
pub const MIN_POINTS: usize = 16;
pub const MIN_REGION_POINTS: usize = 4;
/// The dominant model must hold at least this share of the matched points...
pub const SUPPORT_MIN: f64 = 0.5;
/// ... and at least this many times the points of any competing model of this share or more.
pub const COMPETE_MIN: f64 = 0.15;
pub const DOMINANCE: f64 = 2.0;
/// An affine fit that holds this share of the matched points more than the translation-and-scale
/// fit means the motion has rotation, shear or perspective.
pub const AFFINE_GAIN: f64 = 0.15;
/// Region appearance: a reference window is visible when it correlates this much with the
/// region's content now.
pub const VIS_NCC: f32 = 0.7;
/// A region is not visible under this share of its reference windows; after it was lost, it is
/// taken up again only from this share.
pub const VIS_MIN: f64 = 0.25;
pub const REACQUIRE: f64 = 0.6;
/// Points sampled in a region at most, and on the global grid at most.
pub const MAX_REGION_POINTS: usize = 256;
pub const GLOBAL_COLUMNS: usize = 32;
/// Scale is fitted only when the points spread at least this far (RMS distance from their mean,
/// working pixels) and it explains the matches significantly better (F statistic of the nested
/// fits at least SCALE_F); otherwise translation only.
pub const MIN_SCALE_SPREAD: f64 = 3.0;
pub const SCALE_F: f64 = 10.0;
/// Hypotheses are scored, and fitted, on the points they explain within TAU_CORE (working
/// pixels): a looser tolerance lets a slightly wrong scale take in a slow second layer. The fit
/// then keeps points within 3 robust standard deviations of its residuals, never narrower than
/// TIGHT_MIN. Support is still counted within TAU of the final model.
pub const TAU_CORE: f64 = 0.4;
pub const TIGHT_MIN: f64 = 0.3;

/// A luma plane, values in full-range 0-255.
#[derive(Clone, Debug)]
pub struct Plane {
    pub w: usize,
    pub h: usize,
    pub px: Vec<f32>,
}

impl Plane {
    pub fn new(w: usize, h: usize, px: Vec<f32>) -> Plane {
        assert_eq!(px.len(), w * h);
        Plane { w, h, px }
    }

    #[inline]
    fn get(&self, x: isize, y: isize) -> f32 {
        let x = x.clamp(0, self.w as isize - 1) as usize;
        let y = y.clamp(0, self.h as isize - 1) as usize;
        self.px[y * self.w + x]
    }

    /// Bilinear sample at index coordinates (clamped at the edges).
    #[inline]
    pub fn sample(&self, x: f32, y: f32) -> f32 {
        let (xf, yf) = (x.floor(), y.floor());
        let (x0, y0) = (xf as isize, yf as isize);
        let (ax, ay) = (x - xf, y - yf);
        if x0 >= 0 && y0 >= 0 && x0 + 1 < self.w as isize && y0 + 1 < self.h as isize {
            let i = y0 as usize * self.w + x0 as usize;
            let (a, b, c, d) = (self.px[i], self.px[i + 1], self.px[i + self.w], self.px[i + self.w + 1]);
            let top = a + (b - a) * ax;
            let bot = c + (d - c) * ax;
            top + (bot - top) * ay
        } else {
            let a = self.get(x0, y0);
            let b = self.get(x0 + 1, y0);
            let c = self.get(x0, y0 + 1);
            let d = self.get(x0 + 1, y0 + 1);
            let top = a + (b - a) * ax;
            let bot = c + (d - c) * ax;
            top + (bot - top) * ay
        }
    }

    /// Whether a window of radius `r` around `(x, y)` lies inside the plane (bilinear support).
    #[inline]
    fn holds(&self, x: f32, y: f32, r: usize) -> bool {
        let r = r as f32;
        x - r >= 0.0 && y - r >= 0.0 && x + r <= (self.w - 1) as f32 && y + r <= (self.h - 1) as f32
    }

    /// Blurred with [1 4 6 4 1]/16 and every second pixel kept: index i of the result is index 2i
    /// of this plane.
    fn down(&self) -> Plane {
        let (w, h) = (self.w, self.h);
        let k = [1.0f32, 4.0, 6.0, 4.0, 1.0];
        let nw = w.div_ceil(2);
        let mut tmp = vec![0f32; nw * h];
        for y in 0..h {
            let row = &self.px[y * w..(y + 1) * w];
            for (ox, x) in (0..w).step_by(2).enumerate() {
                let mut s = 0.0;
                for (t, kv) in k.iter().enumerate() {
                    let xx = (x as isize + t as isize - 2).clamp(0, w as isize - 1) as usize;
                    s += kv * row[xx];
                }
                tmp[y * nw + ox] = s / 16.0;
            }
        }
        let nh = h.div_ceil(2);
        let mut out = vec![0f32; nw * nh];
        for (oy, y) in (0..h).step_by(2).enumerate() {
            for x in 0..nw {
                let mut s = 0.0;
                for (t, kv) in k.iter().enumerate() {
                    let yy = (y as isize + t as isize - 2).clamp(0, h as isize - 1) as usize;
                    s += kv * tmp[yy * nw + x];
                }
                out[oy * nw + x] = s / 16.0;
            }
        }
        Plane { w: nw, h: nh, px: out }
    }

    /// Central-difference gradients.
    fn gradients(&self) -> (Plane, Plane) {
        let (w, h) = (self.w, self.h);
        let mut gx = vec![0f32; w * h];
        let mut gy = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let (xi, yi) = (x as isize, y as isize);
                gx[y * w + x] = (self.get(xi + 1, yi) - self.get(xi - 1, yi)) * 0.5;
                gy[y * w + x] = (self.get(xi, yi + 1) - self.get(xi, yi - 1)) * 0.5;
            }
        }
        (Plane { w, h, px: gx }, Plane { w, h, px: gy })
    }
}

/// Pyramid levels for a picture of this size.
pub fn levels_for(w: usize, h: usize) -> usize {
    let (mut a, mut b, mut n) = (w, h, 1);
    while n < MAX_LEVELS && a.div_ceil(2).min(b.div_ceil(2)) >= MIN_TOP_SIDE {
        a = a.div_ceil(2);
        b = b.div_ceil(2);
        n += 1;
    }
    n
}

/// A picture ready for tracking: its pyramid and the gradients of every level.
pub struct Frame {
    pub levels: Vec<Plane>,
    gx: Vec<Plane>,
    gy: Vec<Plane>,
}

impl Frame {
    pub fn new(base: Plane) -> Frame {
        let n = levels_for(base.w, base.h);
        let mut levels = vec![base];
        while levels.len() < n {
            let d = levels.last().unwrap().down();
            levels.push(d);
        }
        let (gx, gy): (Vec<Plane>, Vec<Plane>) = levels.iter().map(Plane::gradients).unzip();
        Frame { levels, gx, gy }
    }

    pub fn w(&self) -> usize {
        self.levels[0].w
    }
    pub fn h(&self) -> usize {
        self.levels[0].h
    }

    /// Bytes held, about.
    pub fn bytes(&self) -> usize {
        self.levels.iter().map(|p| p.px.len() * 4 * 3).sum()
    }

    /// Structure-tensor texture of the window at `p` (level 0): the smaller eigenvalue per pixel.
    pub fn texture(&self, p: [f32; 2], r: usize) -> f32 {
        let (gx, gy) = (&self.gx[0], &self.gy[0]);
        let (mut a, mut b, mut c) = (0f32, 0f32, 0f32);
        let ri = r as i32;
        for dy in -ri..=ri {
            for dx in -ri..=ri {
                let (x, y) = (p[0] + dx as f32, p[1] + dy as f32);
                let (u, v) = (gx.sample(x, y), gy.sample(x, y));
                a += u * u;
                b += u * v;
                c += v * v;
            }
        }
        let n = ((2 * r + 1) * (2 * r + 1)) as f32;
        let (a, b, c) = (a / n, b / n, c / n);
        let tr = a + c;
        let det = a * c - b * b;
        let disc = (tr * tr / 4.0 - det).max(0.0).sqrt();
        tr / 2.0 - disc
    }
}

/// Largest window, (2 * 7 + 1)^2.
const WIN: usize = 225;

/// A window's samples: values, mean and contrast (standard deviation).
struct Win {
    v: [f32; WIN],
    n: usize,
    mean: f32,
    sd: f32,
}

fn window(p: &Plane, x: f32, y: f32, r: usize) -> Win {
    let mut v = [0f32; WIN];
    let ri = r as i32;
    let mut n = 0;
    let mut sum = 0f32;
    for dy in -ri..=ri {
        for dx in -ri..=ri {
            let s = p.sample(x + dx as f32, y + dy as f32);
            v[n] = s;
            sum += s;
            n += 1;
        }
    }
    let mean = sum / n as f32;
    let var = v[..n].iter().map(|s| (s - mean) * (s - mean)).sum::<f32>() / n as f32;
    Win { v, n, mean, sd: var.sqrt() }
}

/// Zero-mean normalized cross-correlation of two windows (-1..1; 0 when either is flat).
fn ncc(a: &Win, b: &Win) -> f32 {
    if a.sd < 1e-3 || b.sd < 1e-3 {
        return 0.0;
    }
    let mut s = 0f32;
    for i in 0..a.n {
        s += (a.v[i] - a.mean) * (b.v[i] - b.mean);
    }
    s / (a.n as f32 * a.sd * b.sd)
}

/// One Lucas-Kanade level: refines `d` so that the window of `j` at `(x, y) + d` matches the
/// window of `i` at `(x, y)` after normalizing both to the template's mean and contrast.
#[allow(clippy::too_many_arguments)]
fn lk_level(i: &Plane, gx: &Plane, gy: &Plane, j: &Plane, x: f32, y: f32, r: usize, mut d: [f32; 2], strict: bool) -> Option<[f32; 2]> {
    let t = window(i, x, y, r);
    if t.sd < 1e-3 {
        return None;
    }
    let ri = r as i32;
    let mut g = [[0f32; 2]; WIN];
    let (mut a, mut b, mut c) = (0f32, 0f32, 0f32);
    let mut n = 0;
    for dy in -ri..=ri {
        for dx in -ri..=ri {
            let (u, v) = (gx.sample(x + dx as f32, y + dy as f32), gy.sample(x + dx as f32, y + dy as f32));
            g[n] = [u, v];
            a += u * u;
            b += u * v;
            c += v * v;
            n += 1;
        }
    }
    let det = a * c - b * b;
    if det <= 1e-6 * (a + c) * (a + c) || det <= 0.0 {
        return None;
    }
    for _ in 0..LK_ITERS {
        let (cx, cy) = (x + d[0], y + d[1]);
        if strict && !j.holds(cx, cy, r) {
            return None;
        }
        let w = window(j, cx, cy, r);
        if w.sd < 1e-3 {
            return None;
        }
        let k = t.sd / w.sd;
        let (mut bx, mut by) = (0f32, 0f32);
        for q in 0..n {
            let e = (w.v[q] - w.mean) * k - (t.v[q] - t.mean);
            bx += g[q][0] * e;
            by += g[q][1] * e;
        }
        // H * delta = -b.
        let ddx = -(c * bx - b * by) / det;
        let ddy = -(a * by - b * bx) / det;
        d[0] += ddx;
        d[1] += ddy;
        if !(d[0].is_finite() && d[1].is_finite()) || d[0].abs() > 1e4 || d[1].abs() > 1e4 {
            return None;
        }
        if ddx * ddx + ddy * ddy < 1e-4 {
            break;
        }
    }
    Some(d)
}

/// Pyramidal Lucas-Kanade: where the window of `a` at `p` (level 0) is in `b`.
fn flow(a: &Frame, b: &Frame, p: [f32; 2], r: usize, guess: [f32; 2], max_level: usize) -> Option<[f32; 2]> {
    let top = (a.levels.len().min(b.levels.len()) - 1).min(max_level);
    let k = 1.0 / (1u32 << top) as f32;
    let mut d = [guess[0] * k, guess[1] * k];
    for l in (0..=top).rev() {
        let sc = 1.0 / (1u32 << l) as f32;
        let (x, y) = (p[0] * sc, p[1] * sc);
        match lk_level(&a.levels[l], &a.gx[l], &a.gy[l], &b.levels[l], x, y, r, d, l == 0) {
            Some(nd) => d = nd,
            // A coarse level can be too blurred for the window: keep the estimate so far.
            None if l > 0 => {}
            None => return None,
        }
        if l > 0 {
            d = [d[0] * 2.0, d[1] * 2.0];
        }
    }
    Some([p[0] + d[0], p[1] + d[1]])
}

/// One block-matching level: the best normalized correlation of the window of `i` at `(x, y)`
/// over the positions `centre + (ox, oy)`, |ox|, |oy| <= range, with a parabolic sub-pixel step.
fn block_level(i: &Plane, j: &Plane, x: f32, y: f32, r: usize, centre: [f32; 2], range: i32, strict: bool) -> Option<[f32; 2]> {
    let t = window(i, x, y, r);
    if t.sd < 1e-3 {
        return None;
    }
    let side = (2 * range + 1) as usize;
    let mut sc = vec![f32::NEG_INFINITY; side * side];
    let mut best: Option<(usize, usize, f32)> = None;
    for oy in -range..=range {
        for ox in -range..=range {
            let (cx, cy) = (x + centre[0] + ox as f32, y + centre[1] + oy as f32);
            if strict && !j.holds(cx, cy, r) {
                continue;
            }
            let w = window(j, cx, cy, r);
            let s = ncc(&t, &w);
            let (ix, iy) = ((ox + range) as usize, (oy + range) as usize);
            sc[iy * side + ix] = s;
            if best.is_none_or(|b| s > b.2) {
                best = Some((ix, iy, s));
            }
        }
    }
    let (bx, by, _) = best?;
    let par = |m: f32, c: f32, p: f32| -> f32 {
        if !(m.is_finite() && p.is_finite()) {
            return 0.0;
        }
        let den = m - 2.0 * c + p;
        if den >= -1e-6 {
            return 0.0;
        }
        (0.5 * (m - p) / den).clamp(-0.5, 0.5)
    };
    let c = sc[by * side + bx];
    let sx = if bx > 0 && bx + 1 < side { par(sc[by * side + bx - 1], c, sc[by * side + bx + 1]) } else { 0.0 };
    let sy = if by > 0 && by + 1 < side { par(sc[(by - 1) * side + bx], c, sc[(by + 1) * side + bx]) } else { 0.0 };
    Some([centre[0] + (bx as i32 - range) as f32 + sx, centre[1] + (by as i32 - range) as f32 + sy])
}

/// Coarse-to-fine block matching: where the window of `a` at `p` (level 0) is in `b`.
fn block(a: &Frame, b: &Frame, p: [f32; 2], r: usize, guess: [f32; 2], max_level: usize) -> Option<[f32; 2]> {
    let top = (a.levels.len().min(b.levels.len()) - 1).min(max_level);
    let k = 1.0 / (1u32 << top) as f32;
    let mut d = [guess[0] * k, guess[1] * k];
    for l in (0..=top).rev() {
        let sc = 1.0 / (1u32 << l) as f32;
        let (x, y) = (p[0] * sc, p[1] * sc);
        let range = if l == top { BLOCK_TOP_RANGE } else { BLOCK_RANGE };
        match block_level(&a.levels[l], &b.levels[l], x, y, r, d, range, l == 0) {
            Some(nd) => d = nd,
            None if l > 0 => {}
            None => return None,
        }
        if l > 0 {
            d = [d[0] * 2.0, d[1] * 2.0];
        }
    }
    Some([p[0] + d[0], p[1] + d[1]])
}

/// Largest displacement each tracker can find, working pixels (the reach of its coarsest level).
pub fn reach(method: Method, levels: usize, r: usize) -> f64 {
    let top = (1u32 << (levels - 1)) as f64;
    let mut sum = 0.0;
    for l in 0..levels {
        let k = (1u32 << l) as f64;
        sum += k * match method {
            Method::Block => {
                if l == levels - 1 {
                    BLOCK_TOP_RANGE as f64
                } else {
                    BLOCK_RANGE as f64
                }
            }
            Method::Flow => r as f64,
        };
    }
    sum.max(top)
}

/// A tracked point.
#[derive(Clone, Copy, Debug)]
pub struct Track {
    pub p: [f32; 2],
    pub q: [f32; 2],
    /// The match passed the correlation and forward-backward checks.
    pub ok: bool,
    pub ncc: f32,
    pub fb: f32,
    /// Matched windows' means and contrasts (frame a, frame b).
    pub mean: [f32; 2],
    pub sd: [f32; 2],
}

/// Tracks `p` from `a` to `b` and back with one tracker, starting from the displacement `guess`
/// and from pyramid level `max_level` at most; the way back starts from the way out.
pub fn track(method: Method, a: &Frame, b: &Frame, p: [f32; 2], r: usize, guess: [f32; 2], max_level: usize) -> Track {
    let fail = Track { p, q: p, ok: false, ncc: 0.0, fb: f32::INFINITY, mean: [0.0; 2], sd: [0.0; 2] };
    let go = |x: &Frame, y: &Frame, from: [f32; 2], g: [f32; 2]| match method {
        Method::Block => block(x, y, from, r, g, max_level),
        Method::Flow => flow(x, y, from, r, g, max_level),
    };
    let Some(q) = go(a, b, p, guess) else { return fail };
    if !b.levels[0].holds(q[0], q[1], r) {
        return fail;
    }
    let wa = window(&a.levels[0], p[0], p[1], r);
    let wb = window(&b.levels[0], q[0], q[1], r);
    let c = ncc(&wa, &wb);
    let back = go(b, a, q, [p[0] - q[0], p[1] - q[1]]);
    let fb = back.map_or(f32::INFINITY, |pb| ((pb[0] - p[0]).powi(2) + (pb[1] - p[1]).powi(2)).sqrt());
    Track { p, q, ok: c >= NCC_MIN && fb <= FB_MAX, ncc: c, fb, mean: [wa.mean, wb.mean], sd: [wa.sd, wb.sd] }
}

/// The better of two tracks of one point: a passing one, then the higher correlation.
fn better(x: Track, y: Track) -> Track {
    match (x.ok, y.ok) {
        (true, false) => x,
        (false, true) => y,
        _ if y.ncc > x.ncc => y,
        _ => x,
    }
}

/// `q = s * p + t`, working pixels: translation and uniform scale (no rotation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sim {
    pub s: f64,
    pub t: [f64; 2],
}

impl Sim {
    pub fn apply(&self, p: [f64; 2]) -> [f64; 2] {
        [self.s * p[0] + self.t[0], self.s * p[1] + self.t[1]]
    }
    pub fn identity() -> Sim {
        Sim { s: 1.0, t: [0.0, 0.0] }
    }
}

type Pt = ([f64; 2], [f64; 2]);

fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)
}

/// RMS distance of the points from their mean.
fn spread(pts: &[Pt], idx: &[usize]) -> f64 {
    if idx.is_empty() {
        return 0.0;
    }
    let n = idx.len() as f64;
    let m = idx.iter().fold([0.0, 0.0], |a, &i| [a[0] + pts[i].0[0] / n, a[1] + pts[i].0[1] / n]);
    (idx.iter().map(|&i| dist2(pts[i].0, m)).sum::<f64>() / n).sqrt()
}

/// Least squares over `idx`; translation only when `scale` is false.
fn fit_sim(pts: &[Pt], idx: &[usize], scale: bool) -> Option<Sim> {
    if idx.is_empty() {
        return None;
    }
    let n = idx.len() as f64;
    let (mut pm, mut qm) = ([0.0; 2], [0.0; 2]);
    for &i in idx {
        pm[0] += pts[i].0[0] / n;
        pm[1] += pts[i].0[1] / n;
        qm[0] += pts[i].1[0] / n;
        qm[1] += pts[i].1[1] / n;
    }
    let s = if scale {
        let (mut num, mut den) = (0.0, 0.0);
        for &i in idx {
            let (dp, dq) = ([pts[i].0[0] - pm[0], pts[i].0[1] - pm[1]], [pts[i].1[0] - qm[0], pts[i].1[1] - qm[1]]);
            num += dp[0] * dq[0] + dp[1] * dq[1];
            den += dp[0] * dp[0] + dp[1] * dp[1];
        }
        if den <= 1e-9 {
            return None;
        }
        num / den
    } else {
        1.0
    };
    if !(s.is_finite() && s > 0.0) {
        return None;
    }
    Some(Sim { s, t: [qm[0] - s * pm[0], qm[1] - s * pm[1]] })
}

fn inliers_of(pts: &[Pt], among: &[usize], m: &Sim, tau: f64) -> Vec<usize> {
    among.iter().copied().filter(|&i| dist2(m.apply(pts[i].0), pts[i].1) <= tau * tau).collect()
}

/// A robust translation-and-scale fit over `among`: the model, its inliers, whether scale was
/// fitted.
pub struct Fit {
    pub model: Sim,
    pub inliers: Vec<usize>,
    pub scaled: bool,
    /// Standard errors of the scale and of the translation (working pixels), from the inliers'
    /// residuals.
    pub scale_se: Option<f64>,
    pub translation_se: f64,
}

/// RANSAC over one-point translations and two-point translation-and-scale hypotheses, scored by
/// MSAC within TAU_CORE, then least squares on a narrowing core. Deterministic for a given seed.
pub fn robust_sim(pts: &[Pt], among: &[usize], tau: f64, seed: u64) -> Option<Fit> {
    if among.is_empty() {
        return None;
    }
    let scale_ok = spread(pts, among) >= MIN_SCALE_SPREAD;
    let tc = TAU_CORE.min(tau);
    let mut rng = Pcg64::new(seed, 0x524d_3033);
    // MSAC: each point costs its squared residual, at most tc^2. Counting inliers alone would
    // prefer a slightly wrong scale that reaches two layers within tc over the exact motion of
    // one of them.
    let mut best: Option<(f64, Sim)> = None;
    let consider = |m: Sim, best: &mut Option<(f64, Sim)>| {
        let cost: f64 = among.iter().map(|&i| dist2(m.apply(pts[i].0), pts[i].1).min(tc * tc)).sum();
        if best.as_ref().is_none_or(|b| cost < b.0) {
            *best = Some((cost, m));
        }
    };
    let k = among.len();
    for it in 0..RANSAC_ITERS {
        let a = among[rng.below(k)];
        if it % 2 == 0 || !scale_ok || k < 2 {
            consider(Sim { s: 1.0, t: [pts[a].1[0] - pts[a].0[0], pts[a].1[1] - pts[a].0[1]] }, &mut best);
            continue;
        }
        let b = among[rng.below(k)];
        let dp = dist2(pts[a].0, pts[b].0);
        if dp < 4.0 {
            continue;
        }
        if let Some(m) = fit_sim(pts, &[a, b], true) {
            if (0.5..2.0).contains(&m.s) {
                consider(m, &mut best);
            }
        }
    }
    let (_, hyp) = best?;
    // The model is always a least-squares fit, never a sampled hypothesis: on the consensus set
    // first, then on the points within a tolerance narrowed to the residuals (3 robust standard
    // deviations, at least TIGHT_MIN), so that nearby outliers cannot bend it.
    let mut inl = inliers_of(pts, among, &hyp, tc);
    let mut fit: Option<(Sim, bool)> = None;
    let mut t = tc;
    for round in 0..4 {
        if inl.is_empty() {
            break;
        }
        let Some((m, sc)) = select_sim(pts, &inl, scale_ok) else { break };
        fit = Some((m, sc));
        if round >= 1 {
            let mut r: Vec<f64> = inl.iter().map(|&i| dist2(m.apply(pts[i].0), pts[i].1).sqrt()).collect();
            let mad = median(&mut r).unwrap_or(0.0);
            t = (3.0 * 1.4826 * mad).clamp(TIGHT_MIN, tc);
        }
        let ni = inliers_of(pts, among, &m, t);
        if ni == inl {
            break;
        }
        inl = ni;
    }
    let (m, scaled) = fit?;
    let core = inliers_of(pts, among, &m, t);
    if core.is_empty() {
        return None;
    }
    // Standard errors from the residuals (isotropic): var(s) = sigma^2 / sum |p - mean|^2.
    let n = core.len() as f64;
    let rss: f64 = core.iter().map(|&i| dist2(m.apply(pts[i].0), pts[i].1)).sum();
    let dof = (2.0 * n - if scaled { 3.0 } else { 2.0 }).max(1.0);
    let sigma2 = rss / dof;
    let sp = spread(pts, &core);
    let scale_se = scaled.then(|| (sigma2 / (n * sp * sp).max(1e-9)).sqrt());
    // Support is judged at the usual tolerance around the final model.
    Some(Fit { model: m, inliers: inliers_of(pts, among, &m, tau), scaled, scale_se, translation_se: (sigma2 / n).sqrt() })
}

/// Translation only, or translation and scale when the points spread enough and the scale
/// explains significantly more (a nested-model F test, F >= SCALE_F).
fn select_sim(pts: &[Pt], idx: &[usize], scale_ok: bool) -> Option<(Sim, bool)> {
    let tr = fit_sim(pts, idx, false)?;
    if !(scale_ok && spread(pts, idx) >= MIN_SCALE_SPREAD) || idx.len() < 3 {
        return Some((tr, false));
    }
    let Some(sm) = fit_sim(pts, idx, true) else { return Some((tr, false)) };
    let rss = |m: &Sim| idx.iter().map(|&i| dist2(m.apply(pts[i].0), pts[i].1)).sum::<f64>();
    let (rt, rs) = (rss(&tr), rss(&sm));
    let dof = (2 * idx.len()) as f64 - 3.0;
    let f = (rt - rs) / (rs / dof).max(1e-12);
    Some(if f >= SCALE_F { (sm, true) } else { (tr, false) })
}

/// Inliers of the best affine model (3-point hypotheses), for the rotation/shear/perspective
/// check.
fn affine_inliers(pts: &[Pt], among: &[usize], tau: f64, seed: u64) -> usize {
    let k = among.len();
    if k < 3 {
        return 0;
    }
    let mut rng = Pcg64::new(seed, 0x4146_4631);
    let mut best = 0;
    for _ in 0..RANSAC_ITERS {
        let s = [among[rng.below(k)], among[rng.below(k)], among[rng.below(k)]];
        let Some(m) = affine_from(pts, &s) else { continue };
        let n = among.iter().filter(|&&i| dist2(affine_apply(&m, pts[i].0), pts[i].1) <= tau * tau).count();
        if n > best {
            // Refine once on its inliers.
            let inl: Vec<usize> = among.iter().copied().filter(|&i| dist2(affine_apply(&m, pts[i].0), pts[i].1) <= tau * tau).collect();
            let m2 = affine_from(pts, &inl).unwrap_or(m);
            let n2 = among.iter().filter(|&&i| dist2(affine_apply(&m2, pts[i].0), pts[i].1) <= tau * tau).count();
            best = n.max(n2);
        }
    }
    best
}

fn affine_apply(m: &[f64; 6], p: [f64; 2]) -> [f64; 2] {
    [m[0] * p[0] + m[1] * p[1] + m[2], m[3] * p[0] + m[4] * p[1] + m[5]]
}

/// Least-squares affine model over `idx` (None when degenerate).
fn affine_from(pts: &[Pt], idx: &[usize]) -> Option<[f64; 6]> {
    if idx.len() < 3 {
        return None;
    }
    // Normal equations for [x y 1] * [a b c]^T = x', and the same for y'.
    let mut ata = [[0f64; 3]; 3];
    let (mut bx, mut by) = ([0f64; 3], [0f64; 3]);
    for &i in idx {
        let r = [pts[i].0[0], pts[i].0[1], 1.0];
        for u in 0..3 {
            for v in 0..3 {
                ata[u][v] += r[u] * r[v];
            }
            bx[u] += r[u] * pts[i].1[0];
            by[u] += r[u] * pts[i].1[1];
        }
    }
    let sx = solve3(ata, bx)?;
    let sy = solve3(ata, by)?;
    Some([sx[0], sx[1], sx[2], sy[0], sy[1], sy[2]])
}

fn solve3(a: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: &[[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(&a);
    let scale = a.iter().flatten().map(|v| v.abs()).fold(0.0, f64::max).powi(3);
    if d.abs() <= 1e-12 * scale.max(1e-300) {
        return None;
    }
    let mut out = [0f64; 3];
    for (c, o) in out.iter_mut().enumerate() {
        let mut m = a;
        for r in 0..3 {
            m[r][c] = b[r];
        }
        *o = det(&m) / d;
    }
    Some(out)
}

/// Why an estimate is not used.
pub mod reason {
    /// Too few textured windows (flat colour, edges only).
    pub const LOW_TEXTURE: &str = "low_texture";
    /// Textured windows found no consistent match in the next picture: a cut, a full-frame
    /// change, motion beyond the search reach, or (in a region) content that left.
    pub const NO_CORRESPONDENCE: &str = "no_correspondence";
    /// No single motion holds half of the matched windows.
    pub const LOW_SUPPORT: &str = "low_support";
    /// A second motion holds a large share: layers, parallax or a foreground transition.
    pub const COMPETING_MOTION: &str = "competing_motion";
    /// An affine model explains clearly more: rotation, shear or perspective.
    pub const MODEL_MISMATCH: &str = "model_mismatch";
    /// Too little of the region's reference appearance is in its box.
    pub const NOT_VISIBLE: &str = "not_visible";
    /// The region was lost earlier and its appearance has not returned at its last position.
    pub const REGION_LOST: &str = "region_lost";
    /// The region's box is outside the picture.
    pub const OUTSIDE_FRAME: &str = "outside_frame";
}

/// Point counts of one estimate.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub sampled: usize,
    pub textured: usize,
    pub matched: usize,
    pub inliers: usize,
}

/// Brightness change over matched windows: mean luma change (0-255) and contrast ratio
/// (medians).
#[derive(Clone, Copy, Debug)]
pub struct Brightness {
    pub luma_change: f64,
    pub contrast_ratio: f64,
}

fn brightness(tr: &[Track], idx: &[usize]) -> Option<Brightness> {
    if idx.is_empty() {
        return None;
    }
    let mut dm: Vec<f64> = idx.iter().map(|&i| (tr[i].mean[1] - tr[i].mean[0]) as f64).collect();
    let mut cr: Vec<f64> = idx.iter().filter(|&&i| tr[i].sd[0] > 1.0).map(|&i| (tr[i].sd[1] / tr[i].sd[0]) as f64).collect();
    Some(Brightness { luma_change: median(&mut dm)?, contrast_ratio: median(&mut cr).unwrap_or(1.0) })
}

fn median(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Some(if n % 2 == 1 { v[n / 2] } else { 0.5 * (v[n / 2 - 1] + v[n / 2]) })
}

/// One motion estimate (global or a region), working pixels.
#[derive(Clone, Debug)]
pub struct Estimate {
    /// `measured`, `ambiguous` (an estimate, not used for attribution) or `unknown`.
    pub status: &'static str,
    pub reasons: Vec<&'static str>,
    pub model: Option<Sim>,
    pub scaled: bool,
    pub scale_se: Option<f64>,
    pub translation_se: Option<f64>,
    pub counts: Counts,
    /// Inliers over matched points.
    pub support: f64,
    pub confidence: f64,
    /// The largest competing model and its share of the matched points.
    pub competing: Option<(Sim, f64)>,
    pub brightness: Option<Brightness>,
}

impl Estimate {
    fn unknown(reason: &'static str, counts: Counts) -> Estimate {
        Estimate {
            status: "unknown",
            reasons: vec![reason],
            model: None,
            scaled: false,
            scale_se: None,
            translation_se: None,
            counts,
            support: 0.0,
            confidence: 0.0,
            competing: None,
            brightness: None,
        }
    }
}

/// Fits the matched tracks `among` and judges the result. `min_points` is the fewest textured
/// points; `affine` runs the rotation/shear/perspective check.
fn judge(tr: &[Track], textured: usize, sampled: usize, min_points: usize, affine: bool, seed: u64) -> Estimate {
    let matched: Vec<usize> = (0..tr.len()).filter(|&i| tr[i].ok).collect();
    let mut counts = Counts { sampled, textured, matched: matched.len(), inliers: 0 };
    if textured < min_points {
        return Estimate::unknown(reason::LOW_TEXTURE, counts);
    }
    let need = min_points.max((textured as f64 * 0.2).ceil() as usize);
    if matched.len() < need {
        return Estimate::unknown(reason::NO_CORRESPONDENCE, counts);
    }
    let pts: Vec<Pt> = tr.iter().map(|t| ([t.p[0] as f64, t.p[1] as f64], [t.q[0] as f64, t.q[1] as f64])).collect();
    let Some(fit) = robust_sim(&pts, &matched, TAU, seed) else {
        return Estimate::unknown(reason::LOW_SUPPORT, counts);
    };
    counts.inliers = fit.inliers.len();
    let support = fit.inliers.len() as f64 / matched.len() as f64;
    let rest: Vec<usize> = {
        let set: std::collections::HashSet<usize> = fit.inliers.iter().copied().collect();
        matched.iter().copied().filter(|i| !set.contains(i)).collect()
    };
    let competing = if rest.len() >= min_points.div_ceil(2).max(2) {
        robust_sim(&pts, &rest, TAU, seed ^ 0x5eed).map(|c| (c.model, c.inliers.len() as f64 / matched.len() as f64)).filter(|c| c.1 >= COMPETE_MIN)
    } else {
        None
    };
    let mut e = Estimate {
        status: "measured",
        reasons: vec![],
        model: Some(fit.model),
        scaled: fit.scaled,
        scale_se: fit.scale_se,
        translation_se: Some(fit.translation_se),
        counts,
        support,
        confidence: support * (fit.inliers.len() as f64 / (2 * min_points) as f64).min(1.0),
        competing,
        brightness: brightness(tr, &fit.inliers),
    };
    if support < SUPPORT_MIN {
        e.status = "unknown";
        e.reasons.push(reason::LOW_SUPPORT);
        if competing.is_some() {
            e.reasons.push(reason::COMPETING_MOTION);
        }
        e.model = None;
        e.confidence = 0.0;
        return e;
    }
    if let Some((_, share)) = competing {
        if support < DOMINANCE * share {
            e.status = "ambiguous";
            e.reasons.push(reason::COMPETING_MOTION);
        }
    }
    if affine {
        let a = affine_inliers(&pts, &matched, TAU, seed ^ 0xaff1);
        if a as f64 >= fit.inliers.len() as f64 + AFFINE_GAIN * matched.len() as f64 {
            e.status = "ambiguous";
            e.reasons.push(reason::MODEL_MISMATCH);
        }
    }
    if e.status == "ambiguous" {
        e.confidence *= 0.5;
    }
    e
}

/// A box in working index coordinates: edges `[x0, x1) x [y0, y1)`, where pixel `i` covers
/// `[i - 0.5, i + 0.5)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WBox {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl WBox {
    fn overlaps_window(&self, p: [f32; 2], r: usize) -> bool {
        let r = r as f64 + 0.5;
        p[0] as f64 + r > self.x0 && (p[0] as f64 - r) < self.x1 && p[1] as f64 + r > self.y0 && (p[1] as f64 - r) < self.y1
    }
    pub fn w(&self) -> f64 {
        self.x1 - self.x0
    }
    pub fn h(&self) -> f64 {
        self.y1 - self.y0
    }
    pub fn centre(&self) -> [f64; 2] {
        [(self.x0 + self.x1) / 2.0, (self.y0 + self.y1) / 2.0]
    }
}

/// The window radius used in a region of this size.
pub fn region_radius(b: &WBox) -> usize {
    ((b.w().min(b.h()) / 5.0).floor() as usize).clamp(2, MAX_REGION_RADIUS)
}

/// Global motion between `a` and `b`, outside the `exclude` boxes.
pub fn global(method: Method, a: &Frame, b: &Frame, exclude: &[WBox], seed: u64) -> Estimate {
    let (w, h) = (a.w(), a.h());
    let r = GLOBAL_RADIUS.min((w.min(h).saturating_sub(3)) / 2).max(2);
    let step = (w.max(h) / GLOBAL_COLUMNS).max(r + 1).max(4);
    let mut pts = vec![];
    let m = r + 1;
    let mut y = m;
    while y + m < h {
        let mut x = m;
        while x + m < w {
            let p = [x as f32, y as f32];
            if !exclude.iter().any(|e| e.overlaps_window(p, r)) {
                pts.push(p);
            }
            x += step;
        }
        y += step;
    }
    let sampled = pts.len();
    let textured: Vec<[f32; 2]> = pts.into_par_iter().filter(|p| a.texture(*p, r) >= TEX_MIN).collect();
    let tr: Vec<Track> = textured.par_iter().map(|&p| track(method, a, b, p, r, [0.0, 0.0], MAX_LEVELS)).collect();
    judge(&tr, textured.len(), sampled, MIN_POINTS, true, seed)
}

/// A region's reference appearance: windows sampled in its box on the picture where it was
/// given, at positions relative to the box (fractions of its width and height).
pub struct Reference {
    pub r: usize,
    /// (relative position, window values, mean, contrast)
    windows: Vec<([f64; 2], Vec<f32>)>,
    /// Box size (working pixels) when sampled.
    pub size: [f64; 2],
}

fn grid_in(b: &WBox, r: usize, max: usize) -> Vec<[f32; 2]> {
    let lo = |e: f64| (e + r as f64 + 0.5).ceil() as i64;
    let hi = |e: f64| (e - r as f64 - 0.5).floor() as i64;
    let (x0, x1, y0, y1) = (lo(b.x0), hi(b.x1), lo(b.y0), hi(b.y1));
    if x1 < x0 || y1 < y0 {
        return vec![];
    }
    let (nx, ny) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize);
    let mut step = (r.max(2) as f64 / 1.5).floor().max(2.0) as usize;
    while nx.div_ceil(step) * ny.div_ceil(step) > max {
        step += 1;
    }
    // Centre the grid in the available span.
    let ox = x0 + ((nx - 1) % step / 2) as i64;
    let oy = y0 + ((ny - 1) % step / 2) as i64;
    let mut out = vec![];
    let mut y = oy;
    while y <= y1 {
        let mut x = ox;
        while x <= x1 {
            out.push([x as f32, y as f32]);
            x += step as i64;
        }
        y += step as i64;
    }
    out
}

impl Reference {
    /// Samples the textured windows of `b` in `f`.
    pub fn new(f: &Frame, b: &WBox) -> Reference {
        let r = region_radius(b);
        let pts = grid_in(b, r, MAX_REGION_POINTS);
        let windows = pts
            .into_iter()
            .filter(|p| f.texture(*p, r) >= TEX_MIN)
            .map(|p| {
                let w = window(&f.levels[0], p[0], p[1], r);
                let rel = [(p[0] as f64 - b.x0) / b.w(), (p[1] as f64 - b.y0) / b.h()];
                (rel, w.v[..w.n].to_vec())
            })
            .collect();
        Reference { r, windows, size: [b.w(), b.h()] }
    }

    pub fn textured(&self) -> usize {
        self.windows.len()
    }

    /// Where each reference window is now (box `b`), whether it is in the picture, and whether
    /// its appearance is there (correlation with the window scaled to the box's size).
    fn locate(&self, f: &Frame, b: &WBox) -> Vec<([f32; 2], bool, bool)> {
        let k = b.w() / self.size[0];
        let ri = self.r as i32;
        self.windows
            .iter()
            .map(|(rel, vals)| {
                let p = [(b.x0 + rel[0] * b.w()) as f32, (b.y0 + rel[1] * b.h()) as f32];
                let rr = (self.r as f64 * k).ceil() as usize;
                let inside = f.levels[0].holds(p[0], p[1], rr.max(1));
                if !inside {
                    return (p, false, false);
                }
                let mut v = [0f32; WIN];
                let mut n = 0;
                let mut sum = 0.0;
                for dy in -ri..=ri {
                    for dx in -ri..=ri {
                        let s = f.levels[0].sample(p[0] + (dx as f64 * k) as f32, p[1] + (dy as f64 * k) as f32);
                        v[n] = s;
                        sum += s;
                        n += 1;
                    }
                }
                let mean = sum / n as f32;
                let sd = (v[..n].iter().map(|s| (s - mean) * (s - mean)).sum::<f32>() / n as f32).sqrt();
                let now = Win { v, n, mean, sd };
                let mut rv = [0f32; WIN];
                rv[..n].copy_from_slice(vals);
                let rm = vals.iter().sum::<f32>() / n as f32;
                let rsd = (vals.iter().map(|s| (s - rm) * (s - rm)).sum::<f32>() / n as f32).sqrt();
                let refw = Win { v: rv, n, mean: rm, sd: rsd };
                (p, true, ncc(&refw, &now) >= VIS_NCC)
            })
            .collect()
    }
}

/// A region's motion between `a` and `b`: its reference windows found in its box on `a`,
/// tracked to `b`.
pub struct RegionEstimate {
    pub est: Estimate,
    /// Share of the reference windows whose appearance is in the box on `a`.
    pub visible: f64,
    /// Share of the reference windows inside the picture.
    pub in_frame: f64,
    /// Share of the visible windows that followed the region's motion to `b`.
    pub followed: f64,
}

/// The coarsest pyramid level at which a region's window still fits inside its box, so that the
/// coarse estimate is the region's own motion and not its surroundings'.
pub fn region_levels(bx: &WBox, r: usize) -> usize {
    let side = bx.w().min(bx.h());
    let mut l = 0;
    while l + 1 < MAX_LEVELS && ((2 * r + 1) << (l + 1)) as f64 <= side {
        l += 1;
    }
    l
}

/// A region's motion between `a` and `b` (see [`RegionEstimate`]). Each point is tracked from
/// no displacement and, when `global` is given, from the global motion there too; the better
/// track is kept.
#[allow(clippy::too_many_arguments)]
pub fn region(method: Method, a: &Frame, b: &Frame, rf: &Reference, bx: &WBox, need_visible: f64, global: Option<Sim>, seed: u64) -> RegionEstimate {
    let n = rf.textured();
    let counts0 = Counts { sampled: n, textured: n, matched: 0, inliers: 0 };
    if n < MIN_REGION_POINTS {
        return RegionEstimate { est: Estimate::unknown(reason::LOW_TEXTURE, counts0), visible: 0.0, in_frame: 0.0, followed: 0.0 };
    }
    let loc = rf.locate(a, bx);
    let in_frame = loc.iter().filter(|l| l.1).count() as f64 / n as f64;
    let vis: Vec<[f32; 2]> = loc.iter().filter(|l| l.2).map(|l| l.0).collect();
    let visible = vis.len() as f64 / n as f64;
    if in_frame == 0.0 {
        return RegionEstimate { est: Estimate::unknown(reason::OUTSIDE_FRAME, counts0), visible, in_frame, followed: 0.0 };
    }
    if visible < need_visible {
        return RegionEstimate { est: Estimate::unknown(reason::NOT_VISIBLE, counts0), visible, in_frame, followed: 0.0 };
    }
    // The tracking window follows the box's size, as the reference does.
    let r = region_radius(bx).max(2);
    let top = region_levels(bx, r);
    let tr: Vec<Track> = vis
        .par_iter()
        .map(|&p| {
            let t0 = track(method, a, b, p, r, [0.0, 0.0], top);
            match global {
                Some(g) => {
                    let q = g.apply([p[0] as f64, p[1] as f64]);
                    let guess = [(q[0] - p[0] as f64) as f32, (q[1] - p[1] as f64) as f32];
                    if guess[0].abs() + guess[1].abs() < 0.5 {
                        t0
                    } else {
                        better(t0, track(method, a, b, p, r, guess, top))
                    }
                }
                None => t0,
            }
        })
        .collect();
    let mut est = judge(&tr, vis.len(), n, MIN_REGION_POINTS, false, seed);
    est.counts.sampled = n;
    let followed = if vis.is_empty() { 0.0 } else { est.counts.inliers as f64 / vis.len() as f64 };
    RegionEstimate { est, visible, in_frame, followed }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A smooth pseudo-random pattern, continuous in x and y (independent of the RM-03 renderer).
    fn pattern(x: f64, y: f64) -> f32 {
        let v = (x * 0.31).sin() * (y * 0.23).cos() * 50.0 + (x * 0.071 + y * 0.113).sin() * 40.0 + ((x - y) * 0.19).cos() * 25.0;
        (128.0 + v) as f32
    }

    fn picture(w: usize, h: usize, f: impl Fn(f64, f64) -> f32) -> Plane {
        let mut px = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                px[y * w + x] = f(x as f64, y as f64);
            }
        }
        Plane::new(w, h, px)
    }

    #[test]
    fn both_trackers_find_a_shift_and_a_zoom() {
        let (w, h) = (160, 120);
        let a = Frame::new(picture(w, h, pattern));
        // Content moves by (+3.4, -1.7): the new picture at x shows the old one at x - d.
        let b = Frame::new(picture(w, h, |x, y| pattern(x - 3.4, y + 1.7)));
        // Zoom 1.03 about (70, 50): old p maps to 1.03 (p - c) + c.
        let c = (70.0, 50.0);
        let z = Frame::new(picture(w, h, |x, y| pattern((x - c.0) / 1.03 + c.0, (y - c.1) / 1.03 + c.1)));
        for m in [Method::Block, Method::Flow] {
            let e = global(m, &a, &b, &[], 1);
            assert_eq!(e.status, "measured", "{m:?} {e:?}");
            let s = e.model.unwrap();
            assert!((s.s - 1.0).abs() < 0.002, "{m:?} {s:?}");
            let d = s.apply([80.0, 60.0]);
            assert!((d[0] - 83.4).abs() < 0.15 && (d[1] - 58.3).abs() < 0.15, "{m:?} {d:?}");
            let e = global(m, &a, &z, &[], 1);
            assert_eq!(e.status, "measured", "{m:?} {e:?}");
            let s = e.model.unwrap();
            assert!((s.s - 1.03).abs() < 0.003, "{m:?} {s:?}");
            let fixed = [s.t[0] / (1.0 - s.s), s.t[1] / (1.0 - s.s)];
            assert!((fixed[0] - 70.0).abs() < 2.0 && (fixed[1] - 50.0).abs() < 2.0, "{m:?} {fixed:?}");
        }
    }

    #[test]
    fn brightness_does_not_move_a_match_and_flat_is_unknown() {
        let (w, h) = (128, 96);
        let a = Frame::new(picture(w, h, pattern));
        let b = Frame::new(picture(w, h, |x, y| pattern(x, y) * 0.8 + 20.0));
        for m in [Method::Block, Method::Flow] {
            let e = global(m, &a, &b, &[], 1);
            assert_eq!(e.status, "measured");
            let d = e.model.unwrap().apply([64.0, 48.0]);
            assert!((d[0] - 64.0).abs() < 0.05 && (d[1] - 48.0).abs() < 0.05, "{m:?} {d:?}");
            assert!(e.brightness.unwrap().luma_change < -5.0);
            let flat = Frame::new(picture(w, h, |_, _| 90.0));
            assert_eq!(global(m, &flat, &flat, &[], 1).reasons, [reason::LOW_TEXTURE]);
        }
    }

    #[test]
    fn robust_fit_is_deterministic_and_finds_competition() {
        let mut pts = vec![];
        for i in 0..60 {
            let p = [(i % 10) as f64 * 9.0, (i / 10) as f64 * 9.0];
            let d = if i < 36 { [2.0, 0.0] } else { [-3.0, 1.0] };
            pts.push((p, [p[0] + d[0], p[1] + d[1]]));
        }
        let all: Vec<usize> = (0..pts.len()).collect();
        let f1 = robust_sim(&pts, &all, TAU, 7).unwrap();
        let f2 = robust_sim(&pts, &all, TAU, 7).unwrap();
        assert_eq!(f1.model, f2.model);
        assert_eq!(f1.inliers.len(), 36);
        assert!((f1.model.t[0] - 2.0).abs() < 1e-9);
    }
}
