//! CPU reference backend.
//!
//! Decode: ffmpeg, luma area-downscaled to the analysis resolution, piped in.
//! Signals: frame-to-frame difference, background-model difference when the camera is static,
//! global motion by hierarchical block matching and camera-compensated difference when it
//! moves, gradient and Laplacian statistics per grid cell.

use crate::backend::*;
use crate::util::{median, Rgb};
use crate::video;
use anyhow::Result;
use rayon::prelude::*;
use std::time::Instant;

#[derive(Default)]
pub struct CpuBackend;

impl ComputeBackend for CpuBackend {
    fn name(&self) -> &'static str {
        "cpu"
    }
    fn flow_backend(&self) -> FlowBackend {
        FlowBackend::CpuBlockMatch
    }

    fn analyze(&mut self, src: &VideoSource, cfg: &AnalysisConfig, sink: &mut dyn FeatureSink) -> Result<AnalysisTimings> {
        let grid = Grid::for_source(src, cfg);
        let mut st = State::new(grid, src.fps, cfg);
        let t0 = Instant::now();
        let n = video::decode_gray(&src.path, grid.aw, grid.ah, |i, y| {
            let idx = i.min(src.frames().saturating_sub(1));
            let feat = st.step(i as u32, src.pts.get(idx).copied().unwrap_or(i as f64 / src.fps), src.key.get(idx).copied().unwrap_or(false), y);
            let mode = feat.mode;
            let fb = sink.push(feat);
            st.after(y, mode, &fb);
        })?;
        Ok(AnalysisTimings { frames: n, wall_s: t0.elapsed().as_secs_f64(), frames_moving: st.frames_moving })
    }

    fn export(&mut self, src: &VideoSource, reqs: &[ExportRequest]) -> Result<Vec<Rgb>> {
        let mut frames: Vec<u32> = reqs.iter().map(|r| r.frame).collect();
        frames.sort_unstable();
        frames.dedup();
        let imgs = video::fetch_frames(src, &frames)?;
        Ok(reqs
            .par_iter()
            .map(|r| {
                let full = &imgs[frames.binary_search(&r.frame).unwrap()];
                match &r.roi {
                    Some(roi) => full.crop(roi).resize(r.out_w as usize, r.out_h as usize),
                    None => full.resize(r.out_w as usize, r.out_h as usize),
                }
            })
            .collect())
    }
}

struct State {
    g: Grid,
    cfg: AnalysisConfig,
    prev: Vec<u8>,
    bg: Vec<u16>,
    bg_valid: bool,
    warped: Vec<u8>,
    k: u32,
    k_fast: u32,
    noise_med: f32,
    pairs_seen: u32,
    was_moving: bool,
    last_motion: Similarity,
    last_delta: f32,
    /// Frames in a row in which the motion estimate was unreliable and the last one was reused.
    coast: u32,
    /// Translations of the secondary motion layers used in the previous moving frame.
    layer_mem: Vec<(f32, f32)>,
    frames_moving: usize,
}

impl State {
    fn new(g: Grid, fps: f64, cfg: &AnalysisConfig) -> Self {
        let k = (fps * cfg.bg_tau_s).max(2.0).log2().round() as u32;
        State {
            g,
            cfg: cfg.clone(),
            prev: vec![],
            bg: vec![0; g.aw * g.ah],
            bg_valid: false,
            warped: vec![0; g.aw * g.ah],
            k,
            k_fast: k.saturating_sub(2).max(1),
            noise_med: 0.3,
            pairs_seen: 0,
            was_moving: false,
            last_motion: Similarity::IDENTITY,
            last_delta: 0.0,
            coast: 0,
            layer_mem: vec![],
            frames_moving: 0,
        }
    }

    fn reset_bg(&mut self, y: &[u8]) {
        for (b, &v) in self.bg.iter_mut().zip(y) {
            *b = (v as u16) << 8;
        }
        self.bg_valid = true;
    }

    fn step(&mut self, index: u32, pts: f64, key_frame: bool, y: &[u8]) -> FrameFeatures {
        let g = self.g;
        let n = g.cells();
        let mut f = FrameFeatures {
            index,
            pts,
            key_frame,
            mode: Mode::Static,
            cell_energy: vec![0.0; n],
            cell_gradient: vec![0.0; n],
            cell_invalid: vec![false; n],
            diff_hist: [0; 32],
            global_motion: Similarity::IDENTITY,
            motion_confidence: 0.0,
            frame_delta: 0.0,
            sharpness: 0.0,
            sharpness_cells: vec![0.0; n],
        };
        texture_stats(&g, y, &mut f.cell_gradient, &mut f.sharpness_cells);
        f.sharpness = f.sharpness_cells.iter().sum::<f32>() / n as f32;
        if self.prev.is_empty() {
            self.prev = y.to_vec();
            self.reset_bg(y);
            return f;
        }

        let mut e_ff = vec![0f32; n];
        cell_absdiff_u8(&g, y, &self.prev, &mut e_ff);
        f.frame_delta = e_ff.iter().sum::<f32>() / n as f32;
        for (row, prow) in y.chunks_exact(g.aw).zip(self.prev.chunks_exact(g.aw)).step_by(4) {
            for (a, b) in row.iter().zip(prow) {
                f.diff_hist[(a.abs_diff(*b) >> 3) as usize] += 1;
            }
        }

        // A repeated frame while the camera was moving: keep the motion state, report nothing.
        let repeat = self.was_moving && f.frame_delta < 0.05 * self.last_delta.max(0.2);
        let mut moving = false;
        let mut layers: Vec<(f32, f32)> = vec![];
        if repeat {
            moving = true;
        } else if !self.cfg.no_motion_comp {
            let mut tmp = e_ff.clone();
            let med = median(&mut tmp);
            let high = e_ff.iter().filter(|&&e| e > (6.0 * self.noise_med).max(2.0)).count() as f32 / n as f32;
            // Cheap trigger: a few percent of cells changing is enough to ask whether the camera
            // moved (a scene with a flat sky scrolls with a low median difference).
            let suspect = self.was_moving || self.pairs_seen < 3 || med > (4.0 * self.noise_med).max(1.0) || high > 0.04;
            if suspect {
                let hint = if self.was_moving { Some(self.last_motion) } else { None };
                let (sim, conf, more) = estimate_motion(&g, &self.prev, y, hint, !self.was_moving, &self.layer_mem);
                f.global_motion = sim;
                f.motion_confidence = conf;
                layers = more;
                moving = conf >= 0.4 && (sim.translation() >= 0.3 || (sim.a - 1.0).abs() > 1e-3 || sim.b.abs() > 1e-3);
                // One unreliable estimate in the middle of a camera move is not a stop. Leaving
                // Moving mode would restart the background and close every open track, so the
                // last good model is reused for a few frames while the picture keeps changing.
                if !moving && self.was_moving && conf < 0.4 && self.coast < 6 && f.frame_delta > 0.5 * self.last_delta {
                    moving = true;
                    f.global_motion = self.last_motion;
                    self.coast += 1;
                } else {
                    self.coast = 0;
                }
            }
            if !moving {
                self.noise_med = 0.9 * self.noise_med + 0.1 * med.min(4.0);
            }
            self.pairs_seen += 1;
        }

        if moving {
            f.mode = Mode::Moving;
            self.frames_moving += 1;
            self.bg_valid = false;
            if repeat {
                f.global_motion = Similarity::IDENTITY;
                f.motion_confidence = 1.0;
                // cell_energy stays zero: nothing changed on screen.
            } else {
                // Per-pixel residual under the best hypothesis: screen-space (static) content,
                // or content that moved with the camera model.
                let mut best: Vec<u8> = y.iter().zip(&self.prev).map(|(a, b)| a.abs_diff(*b)).collect();
                let zero = vec![0u8; best.len()];
                warp(&g, &self.prev, &f.global_motion, &mut self.warped, &mut f.cell_invalid);
                min_absdiff(&mut best, y, &self.warped);
                // Gradient of the compensated reference: something that appears has none there,
                // so min(current, reference) keeps the expected misregistration honest.
                let (mut g_ref, mut scratch) = (vec![0f32; n], vec![0f32; n]);
                texture_stats(&g, &self.warped, &mut g_ref, &mut scratch);
                for i in 0..n {
                    f.cell_gradient[i] = f.cell_gradient[i].min(g_ref[i]);
                }
                cell_absdiff_u8(&g, &best, &zero, &mut f.cell_energy);
                // Layered scenes (parallax): if much of the frame is unexplained, estimate the
                // motion of the top and bottom halves and let each pixel take its best hypothesis.
                let unexplained = (0..n).filter(|&i| !f.cell_invalid[i] && f.cell_energy[i] > 2.0 && f.cell_energy[i] > 0.5 * e_ff[i]).count();
                if !layers.is_empty() || unexplained as f32 > 0.02 * n as f32 {
                    let half = (g.ah / 2 / g.cell) * g.cell;
                    let band = |rows: std::ops::Range<usize>| {
                        let sub = Grid { ah: rows.len(), gh: rows.len().div_ceil(g.cell), ..g };
                        let (s, conf, _) = estimate_motion(
                            &sub,
                            &self.prev[rows.start * g.aw..rows.end * g.aw],
                            &y[rows.start * g.aw..rows.end * g.aw],
                            Some(f.global_motion),
                            false,
                            &[],
                        );
                        (s.tx, s.ty, conf)
                    };
                    // Candidate layers: the clusters of block vectors, then the two half-frame bands.
                    let mut cands: Vec<(f32, f32, f32)> = layers.iter().map(|l| (l.0, l.1, 1.0)).collect();
                    if unexplained as f32 > 0.02 * n as f32 {
                        cands.push(band(0..half));
                        cands.push(band(half..g.ah));
                    }
                    let mut tried: Vec<Similarity> = vec![f.global_motion];
                    self.layer_mem.clear();
                    let (mut wx, mut wy) = (0f32, 0f32);
                    for (ltx, lty, conf) in cands {
                        let t = Similarity { a: 1.0, b: 0.0, tx: ltx, ty: lty };
                        if conf < 0.4 || tried.iter().any(|o| (o.tx - t.tx).abs() < 0.4 && (o.ty - t.ty).abs() < 0.4) {
                            continue;
                        }
                        wx = wx.max((t.tx - f.global_motion.tx).abs());
                        wy = wy.max((t.ty - f.global_motion.ty).abs());
                        tried.push(t);
                        self.layer_mem.push((t.tx, t.ty));
                        let mut inv = vec![false; n];
                        warp(&g, &self.prev, &t, &mut self.warped, &mut inv);
                        min_absdiff(&mut best, y, &self.warped);
                    }
                    if tried.len() > 1 {
                        // Where one layer slides over another, a strip of newly revealed pixels
                        // fits no hypothesis. It is as wide as the layers' relative motion, so
                        // an erosion of that width removes it and keeps anything larger.
                        erode(&mut best, g.aw, g.ah, if wx > 0.5 { wx.ceil() as usize + 2 } else { 0 }, if wy > 0.5 { wy.ceil() as usize + 2 } else { 0 });
                        cell_absdiff_u8(&g, &best, &zero, &mut f.cell_energy);
                    }
                }
                for i in 0..n {
                    if f.cell_invalid[i] {
                        f.cell_energy[i] = 0.0;
                    }
                }
                self.last_motion = f.global_motion;
                self.last_delta = f.frame_delta;
            }
        } else {
            if !self.bg_valid {
                self.reset_bg(y);
            }
            cell_absdiff_bg(&g, y, &self.bg, &mut f.cell_energy);
            self.last_delta = f.frame_delta;
        }
        self.was_moving = moving;
        f
    }

    /// Update the background model with the activity decided by the shared stages.
    fn after(&mut self, y: &[u8], mode: Mode, fb: &Feedback) {
        let g = self.g;
        if mode == Mode::Static && self.bg_valid {
            if fb.reset {
                self.reset_bg(y);
            } else {
                let (k, kf, c, aw) = (self.k, self.k_fast, g.cell, g.aw);
                self.bg.par_chunks_mut(aw * c).zip(y.par_chunks(aw * c)).enumerate().for_each(|(cy, (bb, yy))| {
                    for (brow, yrow) in bb.chunks_exact_mut(aw).zip(yy.chunks_exact(aw)) {
                        for (cx, (bc, yc)) in brow.chunks_mut(c).zip(yrow.chunks(c)).enumerate() {
                            let i = cy * g.gw + cx;
                            let sh = if fb.absorb[i] {
                                kf
                            } else if fb.active[i] {
                                continue;
                            } else {
                                k
                            };
                            for (b, &v) in bc.iter_mut().zip(yc) {
                                let cur = *b as i32;
                                *b = (cur + ((((v as i32) << 8) - cur) >> sh)) as u16;
                            }
                        }
                    }
                });
            }
        }
        self.prev.copy_from_slice(y);
    }
}

/// `best[i] = min(best[i], |a[i] − b[i]|)`.
fn min_absdiff(best: &mut [u8], a: &[u8], b: &[u8]) {
    best.par_chunks_mut(4096).zip(a.par_chunks(4096).zip(b.par_chunks(4096))).for_each(|(o, (x, y))| {
        for ((o, x), y) in o.iter_mut().zip(x).zip(y) {
            *o = (*o).min(x.abs_diff(*y));
        }
    });
}

/// Grey-level erosion (running minimum) of width `wx` along rows and `wy` along columns.
fn erode(img: &mut [u8], w: usize, h: usize, wx: usize, wy: usize) {
    if wx > 1 {
        img.par_chunks_mut(w).for_each(|row| {
            let src = row.to_vec();
            for x in 0..w {
                let (lo, hi) = (x.saturating_sub(wx / 2), (x + wx - wx / 2).min(w));
                row[x] = *src[lo..hi].iter().min().unwrap();
            }
        });
    }
    if wy > 1 {
        let src = img.to_vec();
        img.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let (lo, hi) = (y.saturating_sub(wy / 2), (y + wy - wy / 2).min(h));
            for (x, v) in row.iter_mut().enumerate() {
                *v = (lo..hi).map(|r| src[r * w + x]).min().unwrap();
            }
        });
    }
}

/// Mean |a − b| per grid cell.
fn cell_absdiff_u8(g: &Grid, a: &[u8], b: &[u8], out: &mut [f32]) {
    let (aw, c) = (g.aw, g.cell);
    out.par_chunks_mut(g.gw).zip(a.par_chunks(aw * c).zip(b.par_chunks(aw * c))).for_each(|(o, (aa, bb))| {
        let mut sums = vec![0u32; o.len()];
        let rows = aa.len() / aw;
        for (ar, br) in aa.chunks_exact(aw).zip(bb.chunks_exact(aw)) {
            for (cx, (ac, bc)) in ar.chunks(c).zip(br.chunks(c)).enumerate() {
                sums[cx] += ac.iter().zip(bc).map(|(x, y)| x.abs_diff(*y) as u32).sum::<u32>();
            }
        }
        for (cx, v) in o.iter_mut().enumerate() {
            let wpx = c.min(aw - cx * c);
            *v = sums[cx] as f32 / (wpx * rows) as f32;
        }
    });
}

/// Mean |y − background| per grid cell (background stored as 8.8 fixed point).
fn cell_absdiff_bg(g: &Grid, y: &[u8], bg: &[u16], out: &mut [f32]) {
    let (aw, c) = (g.aw, g.cell);
    out.par_chunks_mut(g.gw).zip(y.par_chunks(aw * c).zip(bg.par_chunks(aw * c))).for_each(|(o, (yy, bb))| {
        let mut sums = vec![0u32; o.len()];
        let rows = yy.len() / aw;
        for (yr, br) in yy.chunks_exact(aw).zip(bb.chunks_exact(aw)) {
            for (cx, (yc, bc)) in yr.chunks(c).zip(br.chunks(c)).enumerate() {
                sums[cx] += yc.iter().zip(bc).map(|(x, b)| x.abs_diff(((*b + 128) >> 8).min(255) as u8) as u32).sum::<u32>();
            }
        }
        for (cx, v) in o.iter_mut().enumerate() {
            let wpx = c.min(aw - cx * c);
            *v = sums[cx] as f32 / (wpx * rows) as f32;
        }
    });
}

/// Per cell: mean gradient magnitude (|dx| + |dy|) and variance of the 4-neighbour Laplacian.
fn texture_stats(g: &Grid, y: &[u8], grad: &mut [f32], sharp: &mut [f32]) {
    let (aw, ah, c) = (g.aw, g.ah, g.cell);
    grad.par_chunks_mut(g.gw).zip(sharp.par_chunks_mut(g.gw)).enumerate().for_each(|(cy, (go, so))| {
        let mut gs = vec![0u32; go.len()];
        let mut ls = vec![0i64; go.len()];
        let mut l2 = vec![0i64; go.len()];
        let mut cnt = vec![0u32; go.len()];
        for r in cy * c..((cy + 1) * c).min(ah) {
            if r == 0 || r + 1 >= ah {
                continue;
            }
            let (up, mid, dn) = (&y[(r - 1) * aw..r * aw], &y[r * aw..(r + 1) * aw], &y[(r + 1) * aw..(r + 2) * aw]);
            for x in 1..aw - 1 {
                let cx = x / c;
                let (l, rr, u, d, m) = (mid[x - 1] as i32, mid[x + 1] as i32, up[x] as i32, dn[x] as i32, mid[x] as i32);
                gs[cx] += ((rr - l).abs() + (d - u).abs()) as u32;
                let lap = (l + rr + u + d - 4 * m) as i64;
                ls[cx] += lap;
                l2[cx] += lap * lap;
                cnt[cx] += 1;
            }
        }
        for cx in 0..go.len() {
            let n = cnt[cx].max(1) as f32;
            go[cx] = gs[cx] as f32 / (2.0 * n);
            let mean = ls[cx] as f32 / n;
            so[cx] = (l2[cx] as f32 / n - mean * mean).max(0.0);
        }
    });
}

fn downscale2(src: &[u8], w: usize, h: usize) -> (Vec<u8>, usize, usize) {
    let (nw, nh) = (w / 2, h / 2);
    let mut out = vec![0u8; nw * nh];
    out.par_chunks_mut(nw).enumerate().for_each(|(y, row)| {
        let (a, b) = (&src[2 * y * w..], &src[(2 * y + 1) * w..]);
        for x in 0..nw {
            row[x] = ((a[2 * x] as u16 + a[2 * x + 1] as u16 + b[2 * x] as u16 + b[2 * x + 1] as u16 + 2) >> 2) as u8;
        }
    });
    (out, nw, nh)
}

/// Sum of |cur(x, y) − prev(x + dx, y + dy)| over a window, subsampled by `step`.
fn sad(prev: &[u8], cur: &[u8], w: usize, x0: usize, y0: usize, x1: usize, y1: usize, dx: i32, dy: i32, step: usize) -> u64 {
    let mut s = 0u64;
    let mut y = y0;
    while y < y1 {
        let c = &cur[y * w + x0..y * w + x1];
        let py = (y as i32 + dy) as usize;
        let p = &prev[py * w + (x0 as i32 + dx) as usize..py * w + (x1 as i32 + dx) as usize];
        s += if step == 1 {
            c.iter().zip(p).map(|(a, b)| a.abs_diff(*b) as u32).sum::<u32>() as u64
        } else {
            c.iter().zip(p).step_by(step).map(|(a, b)| a.abs_diff(*b) as u32).sum::<u32>() as u64
        };
        y += step;
    }
    s
}

/// Best integer displacement within `±r` of `(cx, cy)`, with the 3×3 SAD neighbourhood for sub-pixel fitting.
fn search(prev: &[u8], cur: &[u8], w: usize, win: (usize, usize, usize, usize), cx: i32, cy: i32, r: i32, step: usize) -> (i32, i32, [[f64; 3]; 3], f64) {
    let cands: Vec<(i32, i32)> = (-r..=r).flat_map(|dy| (-r..=r).map(move |dx| (cx + dx, cy + dy))).collect();
    let sads: Vec<u64> = cands.par_iter().map(|&(dx, dy)| sad(prev, cur, w, win.0, win.1, win.2, win.3, dx, dy, step)).collect();
    let (bi, &best) = sads.iter().enumerate().min_by_key(|(_, s)| **s).unwrap();
    let (bx, by) = cands[bi];
    let side = (2 * r + 1) as usize;
    let mut nb = [[best as f64; 3]; 3];
    for j in 0..3i32 {
        for i in 0..3i32 {
            let (qx, qy) = (bx + i - 1 - (cx - r), by + j - 1 - (cy - r));
            nb[j as usize][i as usize] = if qx >= 0 && qy >= 0 && (qx as usize) < side && (qy as usize) < side {
                sads[qy as usize * side + qx as usize] as f64
            } else {
                sad(prev, cur, w, win.0, win.1, win.2, win.3, bx + i - 1, by + j - 1, step) as f64
            };
        }
    }
    let worst = *sads.iter().max().unwrap() as f64;
    (bx, by, nb, worst - best as f64)
}

fn parabola(l: f64, c: f64, r: f64) -> f64 {
    let d = l - 2.0 * c + r;
    if d <= 1e-9 {
        0.0
    } else {
        (0.5 * (l - r) / d).clamp(-0.5, 0.5)
    }
}

/// Global motion between two frames: coarse-to-fine translation, then a similarity fit on a grid of blocks.
///
/// With `quick`, a zero integer displacement returns "static" at once, skipping the block stage.
///
/// The third value lists the translations of further motion layers (parallax) when the block
/// vectors form more than one cluster; it is empty for a single rigid motion.
///
/// `seeds` are translations of layers seen in the previous frame. A block also searches around
/// each of them, so a layer that moves more than the ±2 px block window away from the dominant
/// motion keeps its vectors instead of losing them at the window border.
fn estimate_motion(g: &Grid, prev: &[u8], cur: &[u8], hint: Option<Similarity>, quick: bool, seeds: &[(f32, f32)]) -> (Similarity, f32, Vec<(f32, f32)>) {
    let (w0, h0) = (g.aw, g.ah);
    let (p1, w1, h1) = downscale2(prev, w0, h0);
    let (c1, _, _) = downscale2(cur, w0, h0);
    let (p2, w2, h2) = downscale2(&p1, w1, h1);
    let (c2, _, _) = downscale2(&c1, w1, h1);

    // Level 2: wide search (±8 px = ±32 analysis px), centred on the previous motion when known.
    let (hx, hy, r2) = match hint {
        Some(s) => ((s.tx / 4.0).round() as i32, (s.ty / 4.0).round() as i32, 3),
        None => (0, 0, 8),
    };
    let m2 = (hx.abs().max(hy.abs()) + r2 + 2) as usize;
    if w2 <= 2 * m2 + 8 || h2 <= 2 * m2 + 8 {
        return (Similarity::IDENTITY, 0.0, vec![]);
    }
    let (dx2, dy2, _, _) = search(&p2, &c2, w2, (m2, m2, w2 - m2, h2 - m2), hx, hy, r2, 1);
    let m1 = (2 * dx2.abs().max(dy2.abs()) + 3) as usize;
    let (dx1, dy1, _, _) = search(&p1, &c1, w1, (m1, m1, w1 - m1, h1 - m1), 2 * dx2, 2 * dy2, 1, 1);
    let m0 = (2 * dx1.abs().max(dy1.abs()) + 4) as usize;
    if w0 <= 2 * m0 + 64 || h0 <= 2 * m0 + 64 {
        return (Similarity::IDENTITY, 0.0, vec![]);
    }
    let (dx0, dy0, _, _) = search(prev, cur, w0, (m0, m0, w0 - m0, h0 - m0), 2 * dx1, 2 * dy1, 1, 2);
    if quick && dx0 == 0 && dy0 == 0 {
        return (Similarity::IDENTITY, 0.0, vec![]);
    }

    // Block vectors on an 8×5 grid, ±2 px around the global translation, sub-pixel by parabola.
    let mut centres: Vec<(i32, i32)> = vec![(dx0, dy0)];
    for s in seeds {
        let c = (s.0.round() as i32, s.1.round() as i32);
        if centres.iter().all(|o| (o.0 - c.0).abs() > 1 || (o.1 - c.1).abs() > 1) && centres.len() < 3 {
            centres.push(c);
        }
    }
    // The block grid keeps clear of the borders by the largest displacement searched.
    let m0 = centres.iter().map(|c| (c.0.abs().max(c.1.abs()) + 4) as usize).max().unwrap_or(m0).max(m0);
    if w0 <= 2 * m0 + 64 || h0 <= 2 * m0 + 64 {
        return (Similarity { a: 1.0, b: 0.0, tx: dx0 as f32, ty: dy0 as f32 }, 0.0, vec![]);
    }
    let (bw, bh) = ((w0 - 2 * m0) / 8, (h0 - 2 * m0) / 5);
    let blocks: Vec<(f64, f64, f64, f64)> = (0..40usize)
        .into_par_iter()
        .filter_map(|i| {
            let (x0, y0) = (m0 + (i % 8) * bw, m0 + (i / 8) * bh);
            let ((bx, by, nb, range), (cx0, cy0)) = centres
                .iter()
                .map(|&(cx, cy)| (search(prev, cur, w0, (x0, y0, x0 + bw, y0 + bh), cx, cy, 2, 2), (cx, cy)))
                .min_by(|a, b| a.0 .2[1][1].total_cmp(&b.0 .2[1][1]))
                .unwrap();
            // Texture test: the SAD surface must have a clear minimum.
            let npx = (bw * bh / 4) as f64;
            if range / npx < 1.5 || (bx - cx0).abs() == 2 || (by - cy0).abs() == 2 {
                return None;
            }
            let vx = bx as f64 + parabola(nb[1][0], nb[1][1], nb[1][2]);
            let vy = by as f64 + parabola(nb[0][1], nb[1][1], nb[2][1]);
            Some((x0 as f64 + bw as f64 / 2.0, y0 as f64 + bh as f64 / 2.0, vx, vy))
        })
        .collect();
    if blocks.len() < 6 {
        return (Similarity { a: 1.0, b: 0.0, tx: dx0 as f32, ty: dy0 as f32 }, if blocks.is_empty() { 0.0 } else { 0.5 }, vec![]);
    }

    // Robust translation: median of block vectors.
    let mut vx: Vec<f32> = blocks.iter().map(|b| b.2 as f32).collect();
    let mut vy: Vec<f32> = blocks.iter().map(|b| b.3 as f32).collect();
    let (tx, ty) = (median(&mut vx) as f64, median(&mut vy) as f64);

    // Similarity by iteratively reweighted least squares (Tukey biweight), about the frame centre.
    let (cx, cy) = (w0 as f64 / 2.0, h0 as f64 / 2.0);
    let (mut da, mut db, mut ex, mut ey) = (0.0f64, 0.0f64, tx, ty);
    for _ in 0..4 {
        let res: Vec<f64> = blocks
            .iter()
            .map(|&(x, y, u, v)| {
                let (px, py) = (x - cx, y - cy);
                ((u - (da * px - db * py + ex)).powi(2) + (v - (db * px + da * py + ey)).powi(2)).sqrt()
            })
            .collect();
        let mut tmp: Vec<f32> = res.iter().map(|r| *r as f32).collect();
        let c = (4.685 * 1.4826 * median(&mut tmp) as f64).max(0.3);
        // Normal equations for unknowns (da, db, ex, ey).
        let (mut sw, mut sxx, mut sxu, mut syu, mut su, mut sv, mut sx, mut sy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        for (&(x, y, u, v), &r) in blocks.iter().zip(&res) {
            let wgt = if r < c { (1.0 - (r / c).powi(2)).powi(2) } else { 0.0 };
            let (px, py) = (x - cx, y - cy);
            sw += wgt;
            sx += wgt * px;
            sy += wgt * py;
            su += wgt * u;
            sv += wgt * v;
            sxx += wgt * (px * px + py * py);
            sxu += wgt * (px * u + py * v);
            syu += wgt * (px * v - py * u);
        }
        if sw < 3.0 {
            break;
        }
        let (mx, my, mu, mv) = (sx / sw, sy / sw, su / sw, sv / sw);
        let den = sxx - sw * (mx * mx + my * my);
        if den.abs() < 1e-6 {
            break;
        }
        da = (sxu - sw * (mx * mu + my * mv)) / den;
        db = (syu - sw * (mx * mv - my * mu)) / den;
        ex = mu - (da * mx - db * my);
        ey = mv - (db * mx + da * my);
    }
    let inliers = blocks
        .iter()
        .filter(|&&(x, y, u, v)| {
            let (px, py) = (x - cx, y - cy);
            ((u - (da * px - db * py + ex)).powi(2) + (v - (db * px + da * py + ey)).powi(2)).sqrt() < 0.5
        })
        .count();
    let conf = inliers as f32 / blocks.len() as f32;
    // A scene with two depth layers gives a shear-like vector field. A similarity fitted to it
    // is wrong everywhere (spurious zoom, rotation and vertical drift) and agrees with few
    // blocks. In that case the block vectors are clustered instead: each cluster is one layer.
    if conf < 0.75 {
        let layers = vector_modes(&blocks);
        if let Some(&(lx, ly, n0)) = layers.first() {
            // Temporal continuity: stay on the layer followed so far unless it has become small.
            let lead = hint
                .and_then(|h| layers.iter().find(|l| (l.0 - h.tx).abs() < 0.75 && (l.1 - h.ty).abs() < 0.75 && 2 * l.2 >= n0))
                .copied()
                .unwrap_or((lx, ly, n0));
            let explained: usize = layers.iter().map(|l| l.2).sum();
            let conf_l = explained as f32 / blocks.len() as f32;
            if conf_l > conf {
                let rest = layers.iter().filter(|l| (l.0, l.1) != (lead.0, lead.1)).map(|l| (l.0, l.1)).collect();
                return (Similarity { a: 1.0, b: 0.0, tx: lead.0, ty: lead.1 }, conf_l, rest);
            }
        }
    }
    // Snap near-pure translations: a tiny rotation or zoom estimate is noise.
    if da.abs() < 5e-4 && db.abs() < 5e-4 {
        return (Similarity { a: 1.0, b: 0.0, tx: tx as f32, ty: ty as f32 }, conf, vec![]);
    }
    // Convert from centre-relative to origin-relative: source = (I + D)·x + t.
    let a = 1.0 + da;
    let t_x = ex - (da * cx - db * cy);
    let t_y = ey - (db * cx + da * cy);
    (Similarity { a: a as f32, b: db as f32, tx: t_x as f32, ty: t_y as f32 }, conf, vec![])
}

/// Clusters of block vectors, largest first: (tx, ty, members). A cluster is every vector
/// within 0.45 px of its centre and must hold at least 12 % of the blocks (and 4 of them).
fn vector_modes(blocks: &[(f64, f64, f64, f64)]) -> Vec<(f32, f32, usize)> {
    const R: f64 = 0.45;
    let mut left: Vec<(f64, f64)> = blocks.iter().map(|b| (b.2, b.3)).collect();
    let min = 4.max((blocks.len() * 12).div_ceil(100));
    let near = |c: (f64, f64), v: &(f64, f64)| (v.0 - c.0).abs() <= R && (v.1 - c.1).abs() <= R;
    let mut out = vec![];
    while out.len() < 3 {
        let Some(&seed) = left.iter().max_by_key(|s| left.iter().filter(|v| near(**s, v)).count()) else { break };
        let mut c = seed;
        for _ in 0..2 {
            let m: Vec<&(f64, f64)> = left.iter().filter(|v| near(c, v)).collect();
            c = (m.iter().map(|v| v.0).sum::<f64>() / m.len() as f64, m.iter().map(|v| v.1).sum::<f64>() / m.len() as f64);
        }
        let n = left.iter().filter(|v| near(c, v)).count();
        if n < min {
            break;
        }
        left.retain(|v| !near(c, v));
        out.push((c.0 as f32, c.1 as f32, n));
    }
    out
}

/// Resample `prev` at the positions the global model says the current frame came from.
fn warp(g: &Grid, prev: &[u8], s: &Similarity, out: &mut [u8], invalid: &mut [bool]) {
    let (aw, ah, c) = (g.aw, g.ah, g.cell);
    let pure = s.a == 1.0 && s.b == 0.0;
    let row_bad: Vec<Vec<bool>> = out
        .par_chunks_mut(aw)
        .enumerate()
        .map(|(y, row)| {
            let mut bad = vec![false; g.gw];
            if pure {
                let (fx, fy) = (s.tx.floor(), y as f32 + s.ty);
                let (ix, wx) = (fx as i32, s.tx - fx);
                let (iy, wy) = (fy.floor() as i32, fy - fy.floor());
                if iy < 0 || iy + 1 >= ah as i32 {
                    row.fill(0);
                    bad.fill(true);
                    return bad;
                }
                let (r0, r1) = (&prev[iy as usize * aw..(iy as usize + 1) * aw], &prev[(iy as usize + 1) * aw..(iy as usize + 2) * aw]);
                let (w00, w10, w01, w11) = ((1.0 - wx) * (1.0 - wy), wx * (1.0 - wy), (1.0 - wx) * wy, wx * wy);
                let lo = (-ix).max(0) as usize;
                let hi = ((aw as i32 - 1 - ix).max(0) as usize).min(aw);
                for x in 0..lo.min(aw) {
                    row[x] = 0;
                    bad[x / c] = true;
                }
                for x in hi..aw {
                    row[x] = 0;
                    bad[x / c] = true;
                }
                for x in lo..hi {
                    let sx = (x as i32 + ix) as usize;
                    row[x] = (r0[sx] as f32 * w00 + r0[sx + 1] as f32 * w10 + r1[sx] as f32 * w01 + r1[sx + 1] as f32 * w11 + 0.5) as u8;
                }
            } else {
                for x in 0..aw {
                    let (sx, sy) = (s.a * x as f32 - s.b * y as f32 + s.tx, s.b * x as f32 + s.a * y as f32 + s.ty);
                    let (ix, iy) = (sx.floor() as i32, sy.floor() as i32);
                    if ix < 0 || iy < 0 || ix + 1 >= aw as i32 || iy + 1 >= ah as i32 {
                        row[x] = 0;
                        bad[x / c] = true;
                        continue;
                    }
                    let (wx, wy) = (sx - ix as f32, sy - iy as f32);
                    let i = iy as usize * aw + ix as usize;
                    row[x] = (prev[i] as f32 * (1.0 - wx) * (1.0 - wy)
                        + prev[i + 1] as f32 * wx * (1.0 - wy)
                        + prev[i + aw] as f32 * (1.0 - wx) * wy
                        + prev[i + aw + 1] as f32 * wx * wy
                        + 0.5) as u8;
                }
            }
            bad
        })
        .collect();
    invalid.fill(false);
    for (y, bad) in row_bad.iter().enumerate() {
        let cy = y / c;
        for (cx, &b) in bad.iter().enumerate() {
            if b {
                invalid[cy * g.gw + cx] = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Pcg64;

    fn textured(w: usize, h: usize, seed: u64) -> Vec<u8> {
        // Smooth random texture: a coarse random lattice, bilinearly interpolated.
        let mut r = Pcg64::new(seed, 1);
        let (lw, lh) = (w / 8 + 3, h / 8 + 3);
        let lat: Vec<f32> = (0..lw * lh).map(|_| r.range(20.0, 235.0) as f32).collect();
        let mut out = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 / 8.0, y as f32 / 8.0);
                let (ix, iy) = (fx as usize, fy as usize);
                let (wx, wy) = (fx - ix as f32, fy - iy as f32);
                let v = lat[iy * lw + ix] * (1.0 - wx) * (1.0 - wy)
                    + lat[iy * lw + ix + 1] * wx * (1.0 - wy)
                    + lat[(iy + 1) * lw + ix] * (1.0 - wx) * wy
                    + lat[(iy + 1) * lw + ix + 1] * wx * wy;
                out[y * w + x] = v as u8;
            }
        }
        out
    }

    fn grid(w: usize, h: usize) -> Grid {
        Grid { aw: w, ah: h, cell: 8, gw: w.div_ceil(8), gh: h.div_ceil(8), sx: 1.0, sy: 1.0 }
    }

    #[test]
    fn recovers_known_translation() {
        let (w, h) = (640, 360);
        let big = textured(w + 64, h + 64, 7);
        let cut = |ox: usize, oy: usize| -> Vec<u8> { (0..h).flat_map(|y| big[(y + oy) * (w + 64) + ox..(y + oy) * (w + 64) + ox + w].to_vec()).collect() };
        // cur(x) = prev(x + d) with d = (+7, −3).
        let (prev, cur) = (cut(20, 20), cut(27, 17));
        let (s, conf, _) = estimate_motion(&grid(w, h), &prev, &cur, None, false, &[]);
        assert!((s.tx - 7.0).abs() < 0.15 && (s.ty + 3.0).abs() < 0.15, "got {s:?}");
        assert!(conf > 0.8, "confidence {conf}");
    }

    /// Parallax: the upper half moves by 2 px and the lower half by 6 px. One similarity cannot
    /// fit that; the estimator must return one layer and list the other.
    #[test]
    fn two_depth_layers_give_two_motion_clusters() {
        let (w, h) = (640, 360);
        let big = textured(w + 64, h + 64, 11);
        let row = |y: usize, ox: usize| big[(y + 20) * (w + 64) + ox..(y + 20) * (w + 64) + ox + w].to_vec();
        let cut = |top: usize, bottom: usize| -> Vec<u8> { (0..h).flat_map(|y| row(y, if y < h / 2 { top } else { bottom })).collect() };
        let (prev, cur) = (cut(20, 20), cut(22, 26));
        let (s, conf, more) = estimate_motion(&grid(w, h), &prev, &cur, None, false, &[(2.0, 0.0), (6.0, 0.0)]);
        assert!(s.a == 1.0 && s.b == 0.0, "a layered scene must not be fitted with zoom or rotation: {s:?}");
        let mut found: Vec<f32> = std::iter::once(s.tx).chain(more.iter().map(|l| l.0)).collect();
        found.sort_by(|a, b| a.total_cmp(b));
        assert!(found.len() == 2 && (found[0] - 2.0).abs() < 0.2 && (found[1] - 6.0).abs() < 0.2, "layers found: {found:?}");
        assert!(s.ty.abs() < 0.2 && conf > 0.8, "ty {} conf {conf}", s.ty);
        // Continuity: when both layers are within reach of the block search, the layer followed
        // so far (the hint) stays the reported one, whichever it is.
        for (lead, other) in [(2.0f32, 6.0f32), (6.0, 2.0)] {
            let hint = Similarity { a: 1.0, b: 0.0, tx: lead, ty: 0.0 };
            let (s2, _, more2) = estimate_motion(&grid(w, h), &prev, &cur, Some(hint), false, &[(2.0, 0.0), (6.0, 0.0)]);
            assert!((s2.tx - lead).abs() < 0.2 && more2.iter().any(|l| (l.0 - other).abs() < 0.2), "hint {lead}: got {s2:?} and {more2:?}");
        }
    }

    #[test]
    fn compensated_difference_is_small_under_pan() {
        let (w, h) = (640, 360);
        let big = textured(w + 64, h + 64, 9);
        let cut = |ox: usize| -> Vec<u8> { (0..h).flat_map(|y| big[(y + 20) * (w + 64) + ox..(y + 20) * (w + 64) + ox + w].to_vec()).collect() };
        let (prev, cur) = (cut(10), cut(15));
        let g = grid(w, h);
        let (s, _, _) = estimate_motion(&g, &prev, &cur, None, false, &[]);
        let (mut warped, mut inv) = (vec![0u8; w * h], vec![false; g.cells()]);
        warp(&g, &prev, &s, &mut warped, &mut inv);
        let (mut e_ff, mut e_c) = (vec![0f32; g.cells()], vec![0f32; g.cells()]);
        cell_absdiff_u8(&g, &cur, &prev, &mut e_ff);
        cell_absdiff_u8(&g, &cur, &warped, &mut e_c);
        let valid: Vec<usize> = (0..g.cells()).filter(|&i| !inv[i]).collect();
        let m_ff = valid.iter().map(|&i| e_ff[i]).sum::<f32>() / valid.len() as f32;
        let m_c = valid.iter().map(|&i| e_c[i]).sum::<f32>() / valid.len() as f32;
        assert!(m_c < 0.1 * m_ff, "compensated {m_c} vs raw {m_ff}");
    }
}
