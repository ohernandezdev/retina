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
/// ... and, for a region, at least DOMINANCE times the points of any competing model holding
/// COMPETE_MIN of them or more. For the global motion any such competing layer withholds the
/// attribution: a support ratio does not tell which layer is the background (a panel covering
/// most of the picture over a still background, or a page scrolling under a header).
pub const COMPETE_MIN: f64 = 0.15;
pub const DOMINANCE: f64 = 2.0;
/// A second layer seen in consecutive pairs is the same layer when its displacement changed by
/// at most this many working pixels plus LAYER_FOLLOW_REL of the larger displacement.
pub const LAYER_FOLLOW_PX: f64 = 2.0;
pub const LAYER_FOLLOW_REL: f64 = 0.25;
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
/// A scale is measured only when the points spread at least this far (RMS distance from their
/// mean, working pixels: a box of about 24 px or more). Below, the scale is unconstrained and
/// reported as unknown; a 1 % per-pair scale error is half a pixel only 50 px from the centre.
/// With the spread, the scale is fitted when it explains the matches significantly better (F
/// statistic of the nested fits at least SCALE_F), else the evidence supports a unit scale.
pub const MIN_SCALE_SPREAD: f64 = 6.0;
pub const SCALE_F: f64 = 10.0;
/// Hypotheses are scored, and fitted, on the points they explain within TAU_CORE (working
/// pixels): a looser tolerance lets a slightly wrong scale take in a slow second layer. The fit
/// then keeps points within 3 robust standard deviations of its residuals, never narrower than
/// TIGHT_MIN. Support is still counted within TAU of the final model.
pub const TAU_CORE: f64 = 0.4;
pub const TIGHT_MIN: f64 = 0.3;
/// The coarse search looks for a translation of at most this many working pixels (the
/// theoretical bound of the trackers' starting point; the trackers refine from there).
pub const SEARCH_PX: f64 = 48.0;
/// Trackers refine a start from the coarse search, or from the global motion, from this pyramid
/// level down.
pub const PRIOR_LEVEL: usize = 1;
/// The coarse search samples at most this many pixels of an area, and needs this correlation.
const SEARCH_SAMPLES: usize = 4096;
const SEARCH_NCC: f32 = 0.5;
/// Two translations explain the matches as layers, not a zoom, when their residuals are under
/// LAYERS_RATIO of the zoom's and the smaller layer holds at least COMPETE_MIN of the points.
pub const LAYERS_RATIO: f64 = 0.5;
/// For a translation, two layers must also be this far apart (working pixels).
pub const LAYERS_MIN_GAP: f64 = 0.2;
/// A region turns (`model_mismatch`) when a similarity with rotation fitted to its inliers turns
/// at least ROTATION_MIN_DEG per pair, by at least ROTATION_SIGMAS of its standard error. The
/// RM-03 label policy makes a turn of 0.5 to 3 degrees per pair `either`, and 3 or more `abstain`.
pub const ROTATION_MIN_DEG: f64 = 1.0;
pub const ROTATION_SIGMAS: f64 = 4.0;
/// A region is measured only when at least this share of its appearance is found in its box;
/// from VIS_MIN up to this, its estimate is ambiguous (`partly_visible`).
pub const MEASURE_VISIBLE: f64 = 0.75;
/// A region's estimate needs at least this share of its visible windows to follow it.
pub const FOLLOW_MIN: f64 = 0.3;
/// When a region's scale cannot be measured, its box's size follows its appearance
/// ([`Reference::appearance_size`]): probed APPEARANCE_STEP either side, changed by at least
/// APPEARANCE_MIN_CHANGE. A tracking estimate, never reported as a scale.
pub const APPEARANCE_STEP: f64 = 0.03;
pub const APPEARANCE_MIN_CHANGE: f64 = 0.01;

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
    // The parabolic step is biased by the sub-pixel phase (up to about a tenth of a pixel, which
    // the spread of a small region turns into a scale error): a gradient refinement at full
    // resolution from the matched position, kept when it stays within half a pixel of it.
    if let Some(nd) = lk_level(&a.levels[0], &a.gx[0], &a.gy[0], &b.levels[0], p[0], p[1], r, d, true) {
        if (nd[0] - d[0]).abs() <= 0.5 && (nd[1] - d[1]).abs() <= 0.5 {
            d = nd;
        }
    }
    Some([p[0] + d[0], p[1] + d[1]])
}

/// How the scale of an estimate is supported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScaleState {
    /// Fitted: the points spread enough and a scale explains them significantly better.
    Fitted,
    /// The points spread enough and no scale explains them better: a unit scale is measured.
    Unit,
    /// The points do not spread enough (or two layers explain them): the scale is unknown.
    Unconstrained,
}

impl ScaleState {
    pub fn name(self) -> &'static str {
        match self {
            ScaleState::Fitted => "fitted",
            ScaleState::Unit => "unit_supported",
            ScaleState::Unconstrained => "unconstrained",
        }
    }
    pub fn known(self) -> bool {
        self != ScaleState::Unconstrained
    }
}

/// A translation of the content of `area` (working pixels, on `a`) found by an exhaustive
/// normalized correlation over at most SEARCH_PX, at the finest pyramid level where that is at
/// most 24 positions and the area is at least 16 px and textured (else at a finer level, down to
/// full resolution for an area of 8 px), then refined by +-2 positions at each finer level.
/// Returns the displacement and its correlation, or None (no texture, no level, or a weak peak).
pub fn coarse_shift(a: &Frame, b: &Frame, area: &WBox) -> Option<([f32; 2], f32)> {
    let nl = a.levels.len().min(b.levels.len());
    let textured = |l: usize| {
        let k = (1u32 << l) as f64;
        let (x0, y0, x1, y1) = (area.x0 / k, area.y0 / k, area.x1 / k, area.y1 / k);
        // At least 16 px at this level, or 8 px at full resolution.
        let min = if l == 0 { 8.0 } else { 16.0 };
        if x1 - x0 < min || y1 - y0 < min {
            return false;
        }
        let (gx, gy) = (&a.gx[l], &a.gy[l]);
        let (mut e, mut n) = (0f64, 0usize);
        let step = (((x1 - x0) * (y1 - y0) / 1024.0).sqrt().floor() as usize).max(1);
        let mut y = y0.ceil().max(0.0) as usize;
        while (y as f64) < y1.min(gx.h as f64) {
            let mut x = x0.ceil().max(0.0) as usize;
            while (x as f64) < x1.min(gx.w as f64) {
                let (u, v) = (gx.px[y * gx.w + x], gy.px[y * gx.w + x]);
                e += (u * u + v * v) as f64;
                n += 1;
                x += step;
            }
            y += step;
        }
        n > 0 && e / n as f64 >= 2.0 * TEX_MIN as f64
    };
    // The finest level whose search range is at most 24 positions (coarser levels keep only the
    // lowest frequencies, whose broad peaks mislead), else full resolution for a small area.
    let fine = (0..nl).find(|&l| SEARCH_PX / ((1u32 << l) as f64) <= 24.0).unwrap_or(nl - 1);
    let top = (fine..nl).find(|&l| textured(l)).or_else(|| (0..fine).rev().find(|&l| textured(l)))?;
    // Template samples at level `l`: integer positions inside the area (and inside the picture).
    let samples = |l: usize| -> Vec<(usize, usize)> {
        let k = (1u32 << l) as f64;
        let pl = &a.levels[l];
        let (x0, y0) = ((area.x0 / k).ceil().max(0.0) as usize, (area.y0 / k).ceil().max(0.0) as usize);
        let (x1, y1) = (((area.x1 / k).floor() as usize).min(pl.w), ((area.y1 / k).floor() as usize).min(pl.h));
        if x1 <= x0 || y1 <= y0 {
            return vec![];
        }
        let step = ((((x1 - x0) * (y1 - y0)) as f64 / SEARCH_SAMPLES as f64).sqrt().ceil() as usize).max(1);
        let mut v = vec![];
        for y in (y0..y1).step_by(step) {
            for x in (x0..x1).step_by(step) {
                v.push((x, y));
            }
        }
        v
    };
    // Zero-mean normalized correlation of the template with b displaced by (dx, dy) at level l.
    let score = |l: usize, sm: &[(usize, usize)], t: &[f32], dx: i32, dy: i32| -> f32 {
        let pb = &b.levels[l];
        let (mut s1, mut s2, mut sx) = (0f64, 0f64, 0f64);
        for (i, &(x, y)) in sm.iter().enumerate() {
            let (u, v) = (x as i32 + dx, y as i32 + dy);
            if u < 0 || v < 0 || u >= pb.w as i32 || v >= pb.h as i32 {
                return f32::NEG_INFINITY;
            }
            let j = pb.px[v as usize * pb.w + u as usize] as f64;
            s1 += j;
            s2 += j * j;
            sx += t[i] as f64 * j;
        }
        let n = sm.len() as f64;
        let var = s2 / n - (s1 / n) * (s1 / n);
        if var < 1e-6 {
            return 0.0;
        }
        (sx / n / var.sqrt()) as f32
    };
    let template = |l: usize, sm: &[(usize, usize)]| -> Option<Vec<f32>> {
        let pa = &a.levels[l];
        let v: Vec<f32> = sm.iter().map(|&(x, y)| pa.px[y * pa.w + x]).collect();
        let n = v.len() as f32;
        let m = v.iter().sum::<f32>() / n;
        let sd = (v.iter().map(|x| (x - m) * (x - m)).sum::<f32>() / n).sqrt();
        (sd > 1e-3 && v.len() >= 16).then(|| v.iter().map(|x| (x - m) / sd).collect())
    };
    let sm = samples(top);
    let t = template(top, &sm)?;
    let range = (SEARCH_PX / (1u32 << top) as f64).ceil() as i32;
    let cands: Vec<(i32, i32)> = (-range..=range).flat_map(|dy| (-range..=range).map(move |dx| (dx, dy))).collect();
    let scores: Vec<f32> = cands.par_iter().map(|&(dx, dy)| score(top, &sm, &t, dx, dy)).collect();
    let (bi, best) = scores.iter().enumerate().fold((0, f32::NEG_INFINITY), |acc, (i, &s)| if s > acc.1 { (i, s) } else { acc });
    if best < SEARCH_NCC {
        return None;
    }
    let mut d = [cands[bi].0, cands[bi].1];
    let mut peak = best;
    for l in (0..top).rev() {
        d = [d[0] * 2, d[1] * 2];
        let sm = samples(l);
        let Some(t) = template(l, &sm) else { break };
        let mut b2 = (d, f32::NEG_INFINITY);
        for dy in -2..=2 {
            for dx in -2..=2 {
                let c = score(l, &sm, &t, d[0] + dx, d[1] + dy);
                if c > b2.1 {
                    b2 = ([d[0] + dx, d[1] + dy], c);
                }
            }
        }
        if b2.1.is_finite() {
            (d, peak) = b2;
        }
    }
    Some(([d[0] as f32, d[1] as f32], peak))
}

/// Largest displacement each tracker can find from a start, working pixels (the reach of its
/// coarsest level); the coarse search adds SEARCH_PX to it.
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
    pub scale: ScaleState,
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
    let mut fit: Option<(Sim, ScaleState)> = None;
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
    let (m, scale) = fit?;
    let core = inliers_of(pts, among, &m, t);
    if core.is_empty() {
        return None;
    }
    // Standard errors from the residuals (isotropic): var(s) = sigma^2 / sum |p - mean|^2. A
    // unit scale gets the uncertainty a fitted one would have had.
    let n = core.len() as f64;
    let rss: f64 = core.iter().map(|&i| dist2(m.apply(pts[i].0), pts[i].1)).sum();
    let dof = (2.0 * n - if scale == ScaleState::Fitted { 3.0 } else { 2.0 }).max(1.0);
    let sigma2 = rss / dof;
    let sp = spread(pts, &core);
    let scale_se = scale.known().then(|| (sigma2 / (n * sp * sp).max(1e-9)).sqrt());
    // Support is judged at the usual tolerance around the final model.
    Some(Fit { model: m, inliers: inliers_of(pts, among, &m, tau), scale, scale_se, translation_se: (sigma2 / n).sqrt() })
}

/// Translation only, or translation and scale when the points spread enough and the scale
/// explains significantly more (a nested-model F test, F >= SCALE_F).
fn select_sim(pts: &[Pt], idx: &[usize], scale_ok: bool) -> Option<(Sim, ScaleState)> {
    let tr = fit_sim(pts, idx, false)?;
    if !(scale_ok && spread(pts, idx) >= MIN_SCALE_SPREAD) || idx.len() < 3 {
        return Some((tr, ScaleState::Unconstrained));
    }
    let Some(sm) = fit_sim(pts, idx, true) else { return Some((tr, ScaleState::Unit)) };
    let rss = |m: &Sim| idx.iter().map(|&i| dist2(m.apply(pts[i].0), pts[i].1)).sum::<f64>();
    let (rt, rs) = (rss(&tr), rss(&sm));
    let dof = (2 * idx.len()) as f64 - 3.0;
    let f = (rt - rs) / (rs / dof).max(1e-12);
    Some(if f >= SCALE_F { (sm, ScaleState::Fitted) } else { (tr, ScaleState::Unit) })
}

/// Two translations for the displacements of `idx` (2-means, deterministic start): the RMS
/// residual, both translations and their shares.
fn two_translations(pts: &[Pt], idx: &[usize]) -> Option<(f64, [[f64; 2]; 2], [f64; 2])> {
    if idx.len() < 4 {
        return None;
    }
    let d: Vec<[f64; 2]> = idx.iter().map(|&i| [pts[i].1[0] - pts[i].0[0], pts[i].1[1] - pts[i].0[1]]).collect();
    let mut xs: Vec<f64> = d.iter().map(|v| v[0]).collect();
    let mut ys: Vec<f64> = d.iter().map(|v| v[1]).collect();
    let c0 = [median(&mut xs)?, median(&mut ys)?];
    let far = d.iter().copied().max_by(|a, b| dist2(*a, c0).total_cmp(&dist2(*b, c0)))?;
    let mut c = [c0, far];
    let mut assign = vec![0usize; d.len()];
    for _ in 0..20 {
        for (k, v) in d.iter().enumerate() {
            assign[k] = (dist2(*v, c[1]) < dist2(*v, c[0])) as usize;
        }
        let mut sum = [[0.0; 2]; 2];
        let mut n = [0usize; 2];
        for (k, v) in d.iter().enumerate() {
            sum[assign[k]][0] += v[0];
            sum[assign[k]][1] += v[1];
            n[assign[k]] += 1;
        }
        if n[0] == 0 || n[1] == 0 {
            return None;
        }
        c = [[sum[0][0] / n[0] as f64, sum[0][1] / n[0] as f64], [sum[1][0] / n[1] as f64, sum[1][1] / n[1] as f64]];
    }
    let rms = (d.iter().zip(&assign).map(|(v, &a)| dist2(*v, c[a])).sum::<f64>() / d.len() as f64).sqrt();
    let n1 = assign.iter().sum::<usize>() as f64;
    let n = d.len() as f64;
    Some((rms, c, [(n - n1) / n, n1 / n]))
}

/// The rotation (radians) of the least-squares similarity with rotation, `q = a p + t` with
/// `a = s (cos, -sin; sin, cos)`, on `idx`, and its standard error; None with fewer than 4 points.
fn rotation_of(pts: &[Pt], idx: &[usize]) -> Option<(f64, f64)> {
    if idx.len() < 4 {
        return None;
    }
    let n = idx.len() as f64;
    let (mut mp, mut mq) = ([0.0; 2], [0.0; 2]);
    for &i in idx {
        for k in 0..2 {
            mp[k] += pts[i].0[k] / n;
            mq[k] += pts[i].1[k] / n;
        }
    }
    let (mut den, mut sa, mut sb) = (0.0, 0.0, 0.0);
    for &i in idx {
        let (x, y) = (pts[i].0[0] - mp[0], pts[i].0[1] - mp[1]);
        let (u, v) = (pts[i].1[0] - mq[0], pts[i].1[1] - mq[1]);
        den += x * x + y * y;
        sa += x * u + y * v;
        sb += x * v - y * u;
    }
    if den <= 1e-9 {
        return None;
    }
    let (a, b) = (sa / den, sb / den);
    let rss: f64 = idx
        .iter()
        .map(|&i| {
            let (x, y) = (pts[i].0[0] - mp[0], pts[i].0[1] - mp[1]);
            let (u, v) = (pts[i].1[0] - mq[0], pts[i].1[1] - mq[1]);
            (u - (a * x - b * y)).powi(2) + (v - (b * x + a * y)).powi(2)
        })
        .sum();
    let sigma2 = rss / (2.0 * n - 4.0).max(1.0);
    let s = a.hypot(b).max(1e-9);
    Some((b.atan2(a), (sigma2 / den).sqrt() / s))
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
    /// Some, but not enough, of the region's reference appearance is in its box.
    pub const PARTLY_VISIBLE: &str = "partly_visible";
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
    pub scale: ScaleState,
    pub scale_se: Option<f64>,
    pub translation_se: Option<f64>,
    pub counts: Counts,
    /// Inliers over matched points.
    pub support: f64,
    pub confidence: f64,
    /// The largest competing model and its share of the matched points, when it holds at least
    /// COMPETE_MIN of them.
    pub competing: Option<(Sim, f64)>,
    /// The largest coherent motion among the points the model does not explain, whatever its
    /// share, when it holds at least `min_points` of them: a second layer to follow from pair to
    /// pair (with its share).
    pub minor: Option<(Sim, f64)>,
    pub brightness: Option<Brightness>,
}

impl Estimate {
    fn unknown(reason: &'static str, counts: Counts) -> Estimate {
        Estimate {
            status: "unknown",
            reasons: vec![reason],
            model: None,
            scale: ScaleState::Unconstrained,
            scale_se: None,
            translation_se: None,
            counts,
            support: 0.0,
            confidence: 0.0,
            competing: None,
            minor: None,
            brightness: None,
        }
    }

    /// Withholds the attribution: the motion is estimated, but competing layers (`minor`, the
    /// other one) mean that it cannot be called the background's.
    pub fn withhold_for_layers(&mut self, other: (Sim, f64)) {
        if self.status == "measured" {
            self.status = "ambiguous";
            self.confidence *= 0.5;
        }
        if !self.reasons.contains(&reason::COMPETING_MOTION) {
            self.reasons.push(reason::COMPETING_MOTION);
        }
        self.competing = Some(other);
    }
}

/// Fits the matched tracks `among` and judges the result. `min_points` is the fewest textured
/// points. `global` judges the picture's motion: it runs the rotation/shear/perspective check, a
/// competing layer withholds the attribution whatever its support, and layers closer than the
/// inlier tolerance are told apart for a translation too.
fn judge(tr: &[Track], textured: usize, sampled: usize, min_points: usize, global: bool, seed: u64) -> Estimate {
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
    if fit.inliers.len() < min_points {
        return Estimate::unknown(reason::LOW_SUPPORT, counts);
    }
    let support = fit.inliers.len() as f64 / matched.len() as f64;
    let rest: Vec<usize> = {
        let set: std::collections::HashSet<usize> = fit.inliers.iter().copied().collect();
        matched.iter().copied().filter(|i| !set.contains(i)).collect()
    };
    let rest_fit = if rest.len() >= min_points.div_ceil(2).max(2) {
        robust_sim(&pts, &rest, TAU, seed ^ 0x5eed).map(|c| (c.model, c.inliers.len() as f64 / matched.len() as f64, c.inliers.len()))
    } else {
        None
    };
    let competing = rest_fit.filter(|c| c.1 >= COMPETE_MIN).map(|c| (c.0, c.1));
    let minor = rest_fit.filter(|c| c.2 >= min_points).map(|c| (c.0, c.1));
    let mut e = Estimate {
        status: "measured",
        reasons: vec![],
        model: Some(fit.model),
        scale: fit.scale,
        scale_se: fit.scale_se,
        translation_se: Some(fit.translation_se),
        counts,
        support,
        confidence: support * (fit.inliers.len() as f64 / (2 * min_points) as f64).min(1.0),
        competing,
        minor,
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
        if global || support < DOMINANCE * share {
            e.status = "ambiguous";
            e.reasons.push(reason::COMPETING_MOTION);
        }
    }
    // A fitted scale that two translations explain better is two layers, not a zoom (a panel
    // easing to rest over a still background): the scale is not established. For the global
    // motion the same holds for a translation: two layers closer than the inlier tolerance (a
    // panel drifting under half a pixel per pair) are not one motion.
    if e.scale == ScaleState::Fitted || (global && e.scale == ScaleState::Unit) {
        let rms_sim = (fit.inliers.iter().map(|&i| dist2(fit.model.apply(pts[i].0), pts[i].1)).sum::<f64>() / fit.inliers.len() as f64).sqrt();
        if let Some((rms2, c, share)) = two_translations(&pts, &fit.inliers) {
            // Translations closer than LAYERS_MIN_GAP are not told apart (a tracker's sub-pixel
            // bias can cluster the matches of one motion).
            let apart = e.scale == ScaleState::Fitted || dist2(c[0], c[1]).sqrt() >= LAYERS_MIN_GAP;
            if apart && rms2 < LAYERS_RATIO * rms_sim && share[0].min(share[1]) >= COMPETE_MIN {
                let (big, small) = if share[0] >= share[1] { (0, 1) } else { (1, 0) };
                let part = |k: usize| share[k] * fit.inliers.len() as f64 / matched.len() as f64;
                e.status = "ambiguous";
                if !e.reasons.contains(&reason::COMPETING_MOTION) {
                    e.reasons.push(reason::COMPETING_MOTION);
                }
                e.model = Some(Sim { s: 1.0, t: c[big] });
                e.scale = ScaleState::Unconstrained;
                e.scale_se = None;
                e.competing = Some((Sim { s: 1.0, t: c[small] }, part(small)));
                e.minor = e.competing;
                e.support = part(big);
            }
        }
    }
    // A region that turns: a similarity with rotation fitted to the inliers shows a coherent turn
    // (at least ROTATION_MIN_DEG per pair and ROTATION_SIGMAS standard errors). A small box turning
    // a few degrees keeps every point within the inlier tolerance, so counts alone cannot show it.
    if !global {
        if let Some((theta, se)) = rotation_of(&pts, &fit.inliers) {
            if theta.abs() >= ROTATION_MIN_DEG.to_radians() && theta.abs() >= ROTATION_SIGMAS * se {
                e.status = "ambiguous";
                e.reasons.push(reason::MODEL_MISMATCH);
            }
        }
    }
    if global {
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
    // A start from the coarse search of the whole picture (its dominant translation) as well as
    // from no displacement; each point keeps its better track.
    let m = SEARCH_PX.min(w.min(h) as f64 / 4.0);
    let inner = WBox { x0: m - 0.5, y0: m - 0.5, x1: w as f64 - m - 0.5, y1: h as f64 - m - 0.5 };
    let prior = coarse_shift(a, b, &inner).map(|p| p.0).filter(|d| d[0].abs() + d[1].abs() >= 1.0);
    let tr: Vec<Track> = textured
        .par_iter()
        .map(|&p| {
            let t0 = track(method, a, b, p, r, [0.0, 0.0], MAX_LEVELS);
            // The coarse search is accurate to about a pixel: refine from level 1, never from
            // coarse levels whose blur could pull a good start away.
            match prior {
                Some(g) => better(t0, track(method, a, b, p, r, g, PRIOR_LEVEL)),
                None => t0,
            }
        })
        .collect();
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

    /// The shares of the reference windows inside the picture and of those whose appearance is
    /// found (correlation at least [`VIS_NCC`]) in box `b` on `f`: `(in_frame, visible)`.
    pub fn visible_share(&self, f: &Frame, b: &WBox) -> (f64, f64) {
        let n = self.windows.len();
        if n == 0 {
            return (0.0, 0.0);
        }
        let loc = self.locate(f, b);
        (loc.iter().filter(|l| l.1).count() as f64 / n as f64, loc.iter().filter(|l| l.2).count() as f64 / n as f64)
    }

    /// The largest window radius that keeps every reference window inside box `b`: they were
    /// sampled `r + 0.5` px or more from the box's edges, and keep their place relative to it.
    pub fn inside_radius(&self, b: &WBox) -> usize {
        let k = (b.w() / self.size[0]).min(b.h() / self.size[1]);
        ((self.r as f64 + 0.5) * k - 0.5 + 1e-9).floor().max(0.0) as usize
    }

    /// Where each reference window is now (box `b`), whether it is in the picture, and whether
    /// its appearance is there (correlation with the window scaled to the box's size).
    fn locate(&self, f: &Frame, b: &WBox) -> Vec<([f32; 2], bool, bool)> {
        self.correlate(f, b).into_iter().map(|(p, c)| (p, c.is_some(), c.is_some_and(|c| c >= VIS_NCC))).collect()
    }

    /// How well the region's appearance matches box `b` on `f`: the mean correlation of the
    /// reference windows inside the picture, or None when none is.
    pub fn appearance(&self, f: &Frame, b: &WBox) -> Option<f64> {
        let c: Vec<f32> = self.correlate(f, b).into_iter().filter_map(|x| x.1).collect();
        (!c.is_empty()).then(|| c.iter().map(|&x| x as f64).sum::<f64>() / c.len() as f64)
    }

    /// A tracking estimate of the region's size on `f`, never a measured scale: the factor by
    /// which box `b` (about its centre) best matches the region's appearance. The mean correlation
    /// is taken at 1 and 1 +- APPEARANCE_STEP; a parabola through the three gives the peak (at most
    /// two steps away), kept when it is at least APPEARANCE_MIN_CHANGE from 1 and matches at
    /// least as well as 1. None otherwise (no peak, or the size is already right).
    pub fn appearance_size(&self, f: &Frame, b: &WBox) -> Option<f64> {
        let at = |k: f64| {
            let c = b.centre();
            let (w, h) = (b.w() * k / 2.0, b.h() * k / 2.0);
            self.appearance(f, &WBox { x0: c[0] - w, y0: c[1] - h, x1: c[0] + w, y1: c[1] + h })
        };
        let d = APPEARANCE_STEP;
        let (lo, mid, hi) = (at(1.0 - d)?, at(1.0)?, at(1.0 + d)?);
        let curv = lo - 2.0 * mid + hi;
        let k = if curv < 0.0 {
            1.0 + (d * (lo - hi) / (2.0 * curv)).clamp(-2.0 * d, 2.0 * d)
        } else if lo.max(hi) > mid {
            // No peak between the three: the better side, as far as two steps.
            if hi > lo {
                1.0 + 2.0 * d
            } else {
                1.0 - 2.0 * d
            }
        } else {
            return None;
        };
        ((k - 1.0).abs() >= APPEARANCE_MIN_CHANGE && at(k)? >= mid).then_some(k)
    }

    /// Each reference window's position in box `b`, and its correlation with `f` there when the
    /// window is inside the picture.
    fn correlate(&self, f: &Frame, b: &WBox) -> Vec<([f32; 2], Option<f32>)> {
        let k = b.w() / self.size[0];
        let ri = self.r as i32;
        self.windows
            .iter()
            .map(|(rel, vals)| {
                let p = [(b.x0 + rel[0] * b.w()) as f32, (b.y0 + rel[1] * b.h()) as f32];
                let rr = (self.r as f64 * k).ceil() as usize;
                let inside = f.levels[0].holds(p[0], p[1], rr.max(1));
                if !inside {
                    return (p, None);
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
                (p, Some(ncc(&refw, &now)))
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
    // The tracking window follows the box's size, as the reference does, but never reaches past
    // the box: the reference windows were sampled at least their radius inside it, and a window
    // that grows with a growing box would straddle the region's edge and take in what surrounds
    // it (a still background, a panel moving otherwise).
    let r = region_radius(bx).min(rf.inside_radius(bx)).max(2);
    let top = region_levels(bx, r);
    // Starts: no displacement, the coarse search of the box's own content, and the global
    // motion at the point; each point keeps its better track.
    let prior = coarse_shift(a, b, bx).map(|p| p.0).filter(|d| d[0].abs() + d[1].abs() >= 1.0);
    let tr: Vec<Track> = vis
        .par_iter()
        .map(|&p| {
            let mut t = track(method, a, b, p, r, [0.0, 0.0], top);
            let mut starts: Vec<[f32; 2]> = prior.into_iter().collect();
            if let Some(g) = global {
                let q = g.apply([p[0] as f64, p[1] as f64]);
                starts.push([(q[0] - p[0] as f64) as f32, (q[1] - p[1] as f64) as f32]);
            }
            for g in starts {
                if g[0].abs() + g[1].abs() >= 0.5 {
                    t = better(t, track(method, a, b, p, r, g, top.min(PRIOR_LEVEL)));
                }
            }
            t
        })
        .collect();
    let mut est = judge(&tr, vis.len(), n, MIN_REGION_POINTS, false, seed);
    est.counts.sampled = n;
    let followed = if vis.is_empty() { 0.0 } else { est.counts.inliers as f64 / vis.len() as f64 };
    // Most of what is visible must continue into the next picture: a few matching windows are
    // not the region's motion.
    if est.status != "unknown" && followed < FOLLOW_MIN {
        let mut e = Estimate::unknown(reason::NO_CORRESPONDENCE, est.counts);
        e.counts.sampled = n;
        return RegionEstimate { est: e, visible, in_frame, followed };
    }
    // Part of the region's appearance is missing from its box (occlusion, a turn, a change of
    // appearance, or a box that holds other content): an estimate, not a measurement.
    if est.status == "measured" && visible < MEASURE_VISIBLE {
        est.status = "ambiguous";
        est.reasons.push(reason::PARTLY_VISIBLE);
    }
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
    fn tracks(pts: &[([f64; 2], [f64; 2])]) -> Vec<Track> {
        pts.iter()
            .map(|(p, q)| Track { p: [p[0] as f32, p[1] as f32], q: [q[0] as f32, q[1] as f32], ok: true, ncc: 1.0, fb: 0.0, mean: [100.0; 2], sd: [20.0; 2] })
            .collect()
    }

    #[test]
    fn layers_are_not_a_zoom_and_a_small_zoom_is() {
        // A still background on the left 45 %, a panel moving -0.57 px on the right 55 %.
        let mut pts = vec![];
        for j in 0..12 {
            for i in 0..20 {
                let p = [8.0 + i as f64 * 16.0, 8.0 + j as f64 * 15.0];
                let d = if p[0] < 144.0 { 0.0 } else { -0.574 };
                pts.push((p, [p[0] + d, p[1]]));
            }
        }
        let e = judge(&tracks(&pts), pts.len(), pts.len(), MIN_POINTS, true, 3);
        assert_eq!((e.status, e.scale), ("ambiguous", ScaleState::Unconstrained), "{e:?}");
        assert!(e.reasons.contains(&reason::COMPETING_MOTION));
        // A genuine zoom of 0.3 % about the centre over the same points stays a measured zoom.
        let z: Vec<_> = pts.iter().map(|(p, _)| (*p, [1.003 * (p[0] - 160.0) + 160.0, 1.003 * (p[1] - 90.0) + 90.0])).collect();
        let e = judge(&tracks(&z), z.len(), z.len(), MIN_POINTS, true, 3);
        assert_eq!((e.status, e.scale), ("measured", ScaleState::Fitted), "{e:?}");
        assert!((e.model.unwrap().s - 1.003).abs() < 1e-4);
    }

    #[test]
    fn a_dominant_layer_is_not_the_background() {
        let grid = |d: &dyn Fn([f64; 2]) -> [f64; 2]| -> Vec<([f64; 2], [f64; 2])> {
            (0..12).flat_map(|j| (0..20).map(move |i| [8.0 + i as f64 * 16.0, 8.0 + j as f64 * 15.0])).map(|p| (p, d(p))).collect()
        };
        // A panel over the right 75 % moving -8 px, a still background on the left 25 %: the
        // panel dominates (support 0.75 > 2 x 0.25 would have passed), yet nothing says it is the
        // background.
        let pts = grid(&|p| if p[0] < 80.0 { p } else { [p[0] - 8.0, p[1]] });
        let e = judge(&tracks(&pts), pts.len(), pts.len(), MIN_POINTS, true, 3);
        assert_eq!(e.status, "ambiguous", "{e:?}");
        assert!(e.reasons.contains(&reason::COMPETING_MOTION) && e.competing.is_some_and(|c| c.1 >= COMPETE_MIN));
        // Under half a pixel apart (0.4 px), within the inlier tolerance: still two layers.
        let pts = grid(&|p| if p[0] < 96.0 { p } else { [p[0] - 0.4, p[1]] });
        let e = judge(&tracks(&pts), pts.len(), pts.len(), MIN_POINTS, true, 3);
        assert_eq!((e.status, e.scale), ("ambiguous", ScaleState::Unconstrained), "{e:?}");
        // A pan with a small object of its own (7 % of the points): measured, the object a
        // minor layer to follow.
        let pts = grid(&|p| if p[0] > 248.0 && p[1] < 60.0 { [p[0] + 5.0, p[1] - 3.0] } else { [p[0] - 6.0, p[1] + 1.0] });
        let e = judge(&tracks(&pts), pts.len(), pts.len(), MIN_POINTS, true, 3);
        assert_eq!(e.status, "measured", "{e:?}");
        assert!(e.competing.is_none() && e.minor.is_some(), "{e:?}");
        // One translation with tracking noise (no layers): measured.
        let pts = grid(&|p| [p[0] - 3.0 + 0.05 * (noise(p[0], p[1]) as f64 / 255.0 - 0.5), p[1] + 0.05 * (noise(p[1], p[0]) as f64 / 255.0 - 0.5)]);
        let e = judge(&tracks(&pts), pts.len(), pts.len(), MIN_POINTS, true, 3);
        assert_eq!((e.status, e.scale), ("measured", ScaleState::Unit), "{e:?}");
        // A region keeps its dominance rule: a 75 / 25 split is measured.
        let pts = grid(&|p| if p[0] < 80.0 { p } else { [p[0] - 8.0, p[1]] });
        assert_eq!(judge(&tracks(&pts), pts.len(), pts.len(), MIN_REGION_POINTS, false, 3).status, "measured");
    }

    #[test]
    fn a_turning_region_is_not_measured_and_a_growing_one_is() {
        let grid: Vec<[f64; 2]> = (0..6).flat_map(|j| (0..6).map(move |i| [100.0 + i as f64 * 2.0, 50.0 + j as f64 * 2.0])).collect();
        let c = [105.0, 55.0];
        let turn = |deg: f64, s: f64| -> Vec<([f64; 2], [f64; 2])> {
            let th = deg.to_radians();
            grid.iter()
                .map(|p| {
                    (
                        *p,
                        [
                            c[0] + s * (th.cos() * (p[0] - c[0]) - th.sin() * (p[1] - c[1])) + 2.0,
                            c[1] + s * (th.sin() * (p[0] - c[0]) + th.cos() * (p[1] - c[1])),
                        ],
                    )
                })
                .collect()
        };
        // A 20 px box (points 10 px across) turning 4 degrees per pair while growing 1 %: ambiguous.
        let e = judge(&tracks(&turn(4.0, 1.01)), 36, 36, MIN_REGION_POINTS, false, 1);
        assert_eq!(e.status, "ambiguous", "{e:?}");
        assert!(e.reasons.contains(&reason::MODEL_MISMATCH));
        // Growing only, or turning half a degree: measured.
        assert_eq!(judge(&tracks(&turn(0.0, 1.01)), 36, 36, MIN_REGION_POINTS, false, 1).status, "measured");
        assert_eq!(judge(&tracks(&turn(0.5, 1.0)), 36, 36, MIN_REGION_POINTS, false, 1).status, "measured");
        // Tracking noise without a turn: no coherent rotation.
        let noisy: Vec<_> = grid
            .iter()
            .map(|p| (*p, [p[0] + 2.0 + 0.04 * (noise(p[0], p[1]) as f64 / 255.0 - 0.5), p[1] + 0.04 * (noise(p[1], p[0]) as f64 / 255.0 - 0.5)]))
            .collect();
        assert_eq!(judge(&tracks(&noisy), 36, 36, MIN_REGION_POINTS, false, 1).status, "measured");
    }

    #[test]
    fn tracking_windows_stay_inside_the_box() {
        let a = Frame::new(picture(80, 60, noise));
        // A 24 px box: windows of radius 4, sampled at least 4.5 px inside it.
        let b = WBox { x0: 27.5, y0: 17.5, x1: 51.5, y1: 41.5 };
        let rf = Reference::new(&a, &b);
        assert_eq!((rf.r, rf.inside_radius(&b)), (4, 4));
        // Grown to 25 px: its size alone would give windows of radius 5, which would reach past the
        // box (into whatever surrounds the region); they stay at 4.
        let grown = WBox { x0: 27.0, y0: 17.0, x1: 52.0, y1: 42.0 };
        assert_eq!((region_radius(&grown), rf.inside_radius(&grown)), (5, 4));
        // Grown by 25 % (30 px): radius 5 fits.
        let big = WBox { x0: 24.5, y0: 14.5, x1: 54.5, y1: 44.5 };
        assert_eq!((region_radius(&big), rf.inside_radius(&big)), (6, 5));
        // Shrunk to 20 px: radius 3.
        let shrunk = WBox { x0: 29.5, y0: 19.5, x1: 49.5, y1: 39.5 };
        assert_eq!(rf.inside_radius(&shrunk), 3);
    }

    #[test]
    fn appearance_sets_the_size_of_a_box_without_a_scale() {
        // A 20 px patch grown by 8 % about its centre: the reference taken at the first size
        // matches best beyond 1.04 (two steps at most), and no change is found when it did not grow.
        let (w, h) = (80, 60);
        let a = Frame::new(picture(w, h, noise));
        let grown = Frame::new(picture(w, h, |x, y| noise(40.0 + (x - 40.0) / 1.08, 30.0 + (y - 30.0) / 1.08)));
        let b = WBox { x0: 29.5, y0: 19.5, x1: 49.5, y1: 39.5 };
        let rf = Reference::new(&a, &b);
        assert!(rf.textured() >= MIN_REGION_POINTS);
        assert_eq!(rf.appearance_size(&a, &b), None);
        let k = rf.appearance_size(&grown, &b).unwrap();
        assert!((1.04..=1.06).contains(&k), "{k}");
        // Shrunk by 4 %: found too.
        let shrunk = Frame::new(picture(w, h, |x, y| noise(40.0 + (x - 40.0) / 0.96, 30.0 + (y - 30.0) / 0.96)));
        let k = rf.appearance_size(&shrunk, &b).unwrap();
        assert!((0.95..=0.975).contains(&k), "{k}");
    }

    #[test]
    fn scale_needs_spread_and_evidence() {
        // Points 3 px apart over 9 px: not enough spread, whatever the motion.
        let small: Vec<_> = (0..16).map(|k| [(k % 4) as f64 * 3.0, (k / 4) as f64 * 3.0]).map(|p| (p, [1.02 * p[0] + 1.0, 1.02 * p[1]])).collect();
        let e = judge(&tracks(&small), 16, 16, MIN_REGION_POINTS, false, 1);
        assert_eq!((e.status, e.scale, e.scale_se), ("measured", ScaleState::Unconstrained, None), "{e:?}");
        // Points over 40 px that do not move: evidence of a unit scale, with its uncertainty.
        let wide: Vec<_> = (0..25).map(|k| [(k % 5) as f64 * 10.0, (k / 5) as f64 * 10.0]).map(|p| (p, [p[0] + 2.0, p[1]])).collect();
        let e = judge(&tracks(&wide), 25, 25, MIN_REGION_POINTS, false, 1);
        assert_eq!(e.scale, ScaleState::Unit, "{e:?}");
        assert!(e.scale_se.is_some());
        let grow: Vec<_> = wide.iter().map(|(p, _)| (*p, [1.03 * p[0], 1.03 * p[1]])).collect();
        assert_eq!(judge(&tracks(&grow), 25, 25, MIN_REGION_POINTS, false, 1).scale, ScaleState::Fitted);
    }

    /// Smooth value noise (not periodic, unlike `pattern`, so a long search has one answer).
    fn noise(x: f64, y: f64) -> f32 {
        let h = |i: i64, j: i64| {
            let mut v = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (j as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
            v ^= v >> 31;
            v = v.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            v ^= v >> 29;
            (v % 1000) as f64 / 1000.0
        };
        let (cx, cy) = (x / 5.0, y / 5.0);
        let (i, j) = (cx.floor() as i64, cy.floor() as i64);
        let (u, v) = (cx - cx.floor(), cy - cy.floor());
        let (u, v) = (u * u * (3.0 - 2.0 * u), v * v * (3.0 - 2.0 * v));
        let top = h(i, j) + (h(i + 1, j) - h(i, j)) * u;
        let bot = h(i, j + 1) + (h(i + 1, j + 1) - h(i, j + 1)) * u;
        (40.0 + 170.0 * (top + (bot - top) * v)) as f32
    }

    #[test]
    fn coarse_search_finds_a_large_shift() {
        let (w, h) = (200, 120);
        let a = Frame::new(picture(w, h, noise));
        let b = Frame::new(picture(w, h, |x, y| noise(x - 23.0, y + 9.0)));
        let area = WBox { x0: 50.0, y0: 30.0, x1: 150.0, y1: 90.0 };
        let (d, peak) = coarse_shift(&a, &b, &area).unwrap();
        assert!((d[0] - 23.0).abs() <= 1.0 && (d[1] + 9.0).abs() <= 1.0 && peak > 0.9, "{d:?} {peak}");
        for m in [Method::Block, Method::Flow] {
            let e = global(m, &a, &b, &[], 1);
            let t = e.model.unwrap().t;
            assert!((t[0] - 23.0).abs() < 0.1 && (t[1] + 9.0).abs() < 0.1, "{m:?} {e:?}");
        }
    }
}
