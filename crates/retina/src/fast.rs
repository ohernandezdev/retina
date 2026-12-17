//! The default selector: rolling-background differencing with one native-resolution crop per
//! changed region. No optical flow, no camera model, no optimiser.
//!
//! - **Key-frame immunity.** An encoder re-codes the whole picture at every key frame, so
//!   textured areas shift by a few grey levels at once. On a key frame the threshold rises above
//!   that picture-wide level and the quiet cells are re-anchored, so the shift is not reported
//!   as a change and does not linger in the background model.
//! - **Cuts.** A median-difference threshold alone can miss changes after a cut or a page
//!   change until the running mean has caught up. Here the background
//!   restarts from the new picture as soon as it has settled, and the cut is an event.
//! - **No after-images.** The background is held still under an active region for up to a
//!   second, so a short change leaves no copy of itself in the background model: it ends on
//!   the frame it disappears and is not followed by a false region.
//! - **Sharp evidence frames.** The frame sent for a region is the sharpest one near its
//!   strongest change, not blindly the strongest one, and context frames avoid blurred or
//!   transitional frames.
//!
//! [`Scanner`] takes luma frames one at a time, so it can be tested without a video file.

use crate::backend::VideoSource;
use crate::profile::{ImageKind, Payload, PayloadImage, Profile};
use crate::util::{median, Rect};
use crate::video;
use anyhow::{bail, Result};

/// Scanner settings that differ between releases. `Default` is the shipped selector;
/// [`Tuning::v05`] reproduces Retina 0.5 for comparison in tests.
#[derive(Clone, Debug, PartialEq)]
pub struct Tuning {
    /// Run the appearance detector ([`crate::novelty`]) next to the background differencer.
    pub onsets: bool,
    pub onset: crate::novelty::OnsetParams,
    /// Do not run the motion estimator on its own (only with `--motion`). On the 0.6
    /// development clips it added no target and doubled the time on camera footage.
    pub skip_motion: bool,
    /// Appearances rank before background changes instead of alternating with them (not on
    /// screen recordings, where the background differencer is reliable).
    pub onsets_first: bool,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning { onsets: true, onset: Default::default(), skip_motion: true, onsets_first: true }
    }
}

impl Tuning {
    /// Retina 0.5 exactly.
    pub fn v05() -> Self {
        Tuning { onsets: false, onset: Default::default(), skip_motion: false, onsets_first: false }
    }
}

/// `n` mid-interval frame indices.
pub fn uniform(n: usize, total: usize) -> Vec<u32> {
    (0..n).map(|k| (((k as f64 + 0.5) * total as f64 / n as f64) as usize).min(total - 1) as u32).collect()
}

/// Grid cell edge in analysis pixels.
const CELL: usize = 8;
/// Analysis height: frames are area-downscaled to at most this.
pub const SCAN_HEIGHT: usize = 480;

/// One changed region, in native pixels and source frame indices.
#[derive(Clone, Debug)]
pub struct Region {
    /// First and last frame in which the region was active.
    pub f_start: u32,
    pub f_end: u32,
    /// Last frame in which the change was at least half as strong as its peak. After a short
    /// change ends, the background model keeps a faint trace of it for a while; this is the
    /// frame on which the change itself ended.
    pub f_strong_end: u32,
    /// Number of frames in which it was active.
    pub frames: u32,
    /// The frame to show: sharpest frame near the strongest change.
    pub frame: u32,
    /// Where the region was on that frame.
    pub bbox: Rect,
    /// Everything the region covered while it lasted.
    pub union: Rect,
    /// Peak mean difference (grey levels) times rarity².
    pub score: f32,
    pub peak: f32,
    /// Share of the video in which this location is otherwise quiet, 0 to 1.
    pub rarity: f32,
}

/// A run of frames in which more than half of the picture differed from the background: a cut,
/// a transition or continuous camera motion.
#[derive(Clone, Debug)]
pub struct GlobalRun {
    pub f_start: u32,
    pub f_end: u32,
    /// First frame after the run, where the new picture has settled (clamped to the video).
    pub settled: u32,
    /// Shorter than half a second: a cut or a transition. Longer runs are sustained motion.
    pub cut: bool,
}

/// A run of repeated frames while the surrounding frames were changing.
#[derive(Clone, Debug)]
pub struct Repeat {
    pub f_start: u32,
    pub frames: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub frames: u32,
    /// Frames per second the scanner was told (0 when not known).
    pub fps: f64,
    pub regions: Vec<Region>,
    pub globals: Vec<GlobalRun>,
    pub repeats: Vec<Repeat>,
    /// Mean absolute Laplacian of each frame (higher is sharper).
    pub sharp: Vec<f32>,
    /// Mean absolute difference to the previous frame, grey levels.
    pub delta: Vec<f32>,
    /// Share of grid cells that were active.
    pub active_frac: Vec<f32>,
    pub global: Vec<bool>,
    /// Cuts, colour appearances and steady states ([`crate::watch`]); empty when the frames
    /// were pushed without it.
    pub watch: crate::watch::WatchOut,
    /// Appearances ([`crate::novelty`]): content that was nowhere nearby in the previous
    /// frame. `score` is peak novelty times rarity²; `peak` the novelty in grey levels.
    /// Empty unless [`Tuning::onsets`].
    pub onsets: Vec<Region>,
}

#[derive(Clone, Copy)]
struct Obs {
    frame: u32,
    strength: f32,
    sharp: f32,
    bb: Rect,
}

struct Open {
    first: u32,
    last: u32,
    strong_last: u32,
    frames: u32,
    last_box: Rect,
    union: Rect,
    peak: Obs,
    /// Observations within the evidence window of the current peak.
    near: Vec<Obs>,
}

pub struct Scanner {
    w: usize,
    h: usize,
    gw: usize,
    gh: usize,
    /// Native pixels per analysis pixel.
    sx: f64,
    sy: f64,
    alpha: f32,
    /// Half-width, in frames, of the window in which a sharper evidence frame is looked for.
    window: u32,
    /// Raise the threshold and re-anchor the background on key frames.
    pub key_immunity: bool,
    pub tuning: Tuning,
    bg: Vec<f32>,
    prev: Vec<u8>,
    busy: Vec<u32>,
    /// Frames for which each cell has been active without a break.
    hold: Vec<u32>,
    /// A cell that stays active this long is taken into the background (one second).
    hold_max: u32,
    /// Consecutive frames, up to this one, in which the picture differed from the background.
    wide_run: u32,
    open: Vec<Open>,
    done: Vec<Open>,
    out: Scan,
    onset: Option<crate::novelty::OnsetTracker>,
    prev_sat: Vec<u32>,
}

/// Mean absolute 4-neighbour Laplacian over `[x0, x1) × [y0, y1)` (interior pixels only).
fn laplacian(y: &[u8], w: usize, h: usize, x0: usize, y0: usize, x1: usize, y1: usize, step: usize) -> f32 {
    let (x0, y0, x1, y1) = (x0.max(1), y0.max(1), x1.min(w.saturating_sub(1)), y1.min(h.saturating_sub(1)));
    let (mut sum, mut n) = (0u64, 0u64);
    let mut py = y0;
    while py < y1 {
        let row = py * w;
        let mut px = x0;
        while px < x1 {
            let i = row + px;
            let c = 4 * y[i] as i32 - y[i - 1] as i32 - y[i + 1] as i32 - y[i - w] as i32 - y[i + w] as i32;
            sum += c.unsigned_abs() as u64;
            n += 1;
            px += step;
        }
        py += step;
    }
    if n == 0 {
        0.0
    } else {
        sum as f32 / n as f32
    }
}

impl Scanner {
    /// `w × h` is the size of the luma frames that will be pushed; `native_w × native_h` the
    /// size of the video they were scaled from.
    pub fn new(w: usize, h: usize, fps: f64, native_w: u32, native_h: u32) -> Self {
        let (gw, gh) = (w.div_ceil(CELL), h.div_ceil(CELL));
        Scanner {
            w,
            h,
            gw,
            gh,
            sx: native_w as f64 / w as f64,
            sy: native_h as f64 / h as f64,
            alpha: (1.0 / fps.max(1.0)) as f32,
            window: ((0.15 * fps).round() as u32).max(2),
            key_immunity: true,
            tuning: Tuning::default(),
            bg: vec![],
            prev: vec![],
            busy: vec![0; gw * gh],
            hold: vec![0; gw * gh],
            hold_max: (fps.round() as u32).max(2),
            wide_run: 0,
            open: vec![],
            done: vec![],
            out: Scan::default(),
            onset: None,
            prev_sat: vec![],
        }
    }

    /// Push the next frame. `key` says whether the container marks it as a key frame.
    pub fn push(&mut self, y: &[u8], key: bool) {
        let (w, h, gw, gh) = (self.w, self.h, self.gw, self.gh);
        debug_assert_eq!(y.len(), w * h);
        let f = self.out.frames;
        self.out.frames += 1;
        self.out.sharp.push(laplacian(y, w, h, 0, 0, w, h, 2));
        if self.bg.is_empty() {
            self.bg = y.iter().map(|&v| v as f32).collect();
            self.prev = y.to_vec();
            self.out.delta.push(0.0);
            self.out.active_frac.push(0.0);
            self.out.global.push(false);
            return;
        }
        let delta: u64 = y.iter().zip(&self.prev).map(|(a, b)| a.abs_diff(*b) as u64).sum();
        let frame_delta = delta as f32 / (w * h) as f32;
        self.out.delta.push(frame_delta);

        // Mean absolute difference to the background per cell.
        let mut e = vec![0f32; gw * gh];
        for py in 0..h {
            let (row, cells) = (py * w, (py / CELL) * gw);
            for px in 0..w {
                e[cells + px / CELL] += (y[row + px] as f32 - self.bg[row + px]).abs();
            }
        }
        for (i, v) in e.iter_mut().enumerate() {
            *v /= (CELL.min(w - (i % gw) * CELL) * CELL.min(h - (i / gw) * CELL)) as f32;
        }
        let mut sorted = e.clone();
        let med = median(&mut sorted);
        let mut th = (4.0 * med).max(6.0);
        let immune = key && self.key_immunity;
        if immune {
            // A key frame shifts every textured cell a little. The upper quartile of the cell
            // differences is that picture-wide level; a real change stands well above it.
            let q = sorted.len() * 3 / 4;
            let (_, p75, _) = sorted.select_nth_unstable_by(q, |a, b| a.total_cmp(b));
            th = th.max(2.5 * *p75);
        }
        let active: Vec<bool> = e.iter().map(|&v| v > th).collect();
        // The background follows the frame as a running mean, except under a change: an active
        // cell keeps its background for up to `hold_max` frames, so a short change leaves no
        // copy of itself behind and ends on the frame it disappears. A change that stays longer
        // is taken into the background at once. On a key frame the quiet cells are re-anchored,
        // or the shift would keep them near the threshold for the next second.
        for (c, a) in active.iter().enumerate() {
            self.hold[c] = if *a { self.hold[c] + 1 } else { 0 };
        }
        for py in 0..h {
            let (row, cells) = (py * w, (py / CELL) * gw);
            for px in 0..w {
                let c = cells + px / CELL;
                let (v, b) = (y[row + px] as f32, &mut self.bg[row + px]);
                if active[c] {
                    if self.hold[c] > self.hold_max {
                        *b = v;
                    }
                } else if immune {
                    *b = v;
                } else {
                    *b += self.alpha * (v - *b);
                }
            }
        }
        for hold in self.hold.iter_mut().filter(|x| **x > self.hold_max) {
            *hold = 0;
        }
        let n_active = active.iter().filter(|a| **a).count();
        for (b, a) in self.busy.iter_mut().zip(&active) {
            *b += *a as u32;
        }
        self.out.active_frac.push(n_active as f32 / active.len() as f32);
        // More than half of the cells differ from the background by more than the noise floor:
        // a cut, a transition or camera motion.
        let wide = med > 6.0;
        // More than half the frame is active: no regions are formed.
        let global = 2 * n_active > active.len();
        self.out.global.push(wide || global);
        if self.tuning.onsets {
            // Appearances, measured against the previous frame after motion. On a still
            // picture a cell must also differ from the background, so that the background
            // coming back after a change is not taken for something new.
            let cur_sat = crate::novelty::sat(y, w, h);
            if self.prev_sat.is_empty() {
                self.prev_sat = crate::novelty::sat(&self.prev, w, h);
            }
            let g = if frame_delta > 1.0 { crate::novelty::global_shift(y, &self.prev, &self.prev_sat, &cur_sat, w, h) } else { (0, 0) };
            let nov = crate::novelty::novelty_map(y, &self.prev, &self.prev_sat, &cur_sat, w, h, g);
            let tr = self.onset.get_or_insert_with(|| {
                let mut t = crate::novelty::OnsetTracker::new(gw, gh, 1.0 / self.alpha as f64);
                t.params = self.tuning.onset.clone();
                t
            });
            tr.push(f, &nov, if wide || global { None } else { Some(&active) });
            self.prev_sat = cur_sat;
        }
        self.wide_run = if wide { self.wide_run + 1 } else { 0 };
        if wide && self.wide_run as f32 * self.alpha <= 0.5 && (frame_delta < 0.5 || frame_delta < 0.1 * med) {
            // The picture differs from the background everywhere but hardly from the previous
            // frame, and that began less than half a second ago: a cut or a short transition
            // has settled on a new picture. The background restarts from it; otherwise the
            // threshold, which follows the median difference, would hide every change for the
            // second or two the running mean needs to catch up. Sustained camera motion is
            // left alone: there the running mean is the better reference.
            for (b, &v) in self.bg.iter_mut().zip(y) {
                *b = v as f32;
            }
            self.hold.iter_mut().for_each(|x| *x = 0);
            self.wide_run = 0;
        }
        if !global {
            let mut seen = vec![false; active.len()];
            for start in 0..active.len() {
                if !active[start] || seen[start] {
                    continue;
                }
                let (mut stack, mut bb, mut sum, mut cnt) = (vec![start], Rect::new(i32::MAX, i32::MAX, 0, 0), 0f32, 0f32);
                seen[start] = true;
                while let Some(i) = stack.pop() {
                    let (cx, cy) = ((i % gw) as i32, (i / gw) as i32);
                    bb = Rect::new(bb.x0.min(cx), bb.y0.min(cy), bb.x1.max(cx + 1), bb.y1.max(cy + 1));
                    sum += e[i];
                    cnt += 1.0;
                    for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                        let (nx, ny) = (cx + dx, cy + dy);
                        if nx >= 0 && ny >= 0 && (nx as usize) < gw && (ny as usize) < gh {
                            let j = ny as usize * gw + nx as usize;
                            if active[j] && !seen[j] {
                                seen[j] = true;
                                stack.push(j);
                            }
                        }
                    }
                }
                let sharp = laplacian(y, w, h, bb.x0 as usize * CELL, bb.y0 as usize * CELL, bb.x1 as usize * CELL, bb.y1 as usize * CELL, 1);
                let obs = Obs { frame: f, strength: sum / cnt, sharp, bb };
                let window = self.window;
                match self.open.iter_mut().find(|r| r.last_box.pad(1).intersect(&bb).area() > 0) {
                    Some(r) => {
                        r.frames += (r.last != f) as u32;
                        (r.last, r.last_box, r.union) = (f, bb, r.union.union(&bb));
                        if obs.strength > r.peak.strength {
                            r.peak = obs;
                            r.near.retain(|o| o.frame + window >= f);
                        }
                        if obs.strength >= 0.5 * r.peak.strength {
                            r.strong_last = f;
                        }
                        if f <= r.peak.frame + window {
                            r.near.push(obs);
                        }
                    }
                    None => self.open.push(Open { first: f, last: f, strong_last: f, frames: 1, last_box: bb, union: bb, peak: obs, near: vec![obs] }),
                }
            }
        }
        let (keep, closed): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open).into_iter().partition(|r| f - r.last <= 2);
        self.open = keep;
        self.done.extend(closed);
        self.prev.copy_from_slice(y);
    }

    /// The frame just pushed starts a new shot: the background restarts from it, so that
    /// changes inside the new shot are measured against the new picture at once.
    pub fn restart(&mut self) {
        for (b, &v) in self.bg.iter_mut().zip(&self.prev) {
            *b = v as f32;
        }
        self.hold.iter_mut().for_each(|x| *x = 0);
        self.wide_run = 0;
    }

    pub fn finish(mut self) -> Scan {
        self.done.append(&mut self.open);
        let n = self.out.frames.max(1);
        let fps = 1.0 / self.alpha;
        self.out.fps = fps as f64;
        let (gw, k) = (self.gw, CELL as f64);
        let (sx, sy) = (self.sx, self.sy);
        // The last column and row of cells can reach past the frame; native boxes do not.
        let (nw, nh) = ((self.w as f64 * sx).round() as i32, (self.h as f64 * sy).round() as i32);
        let native = |b: &Rect| {
            Rect::new((b.x0 as f64 * k * sx) as i32, (b.y0 as f64 * k * sy) as i32, (b.x1 as f64 * k * sx).ceil() as i32, (b.y1 as f64 * k * sy).ceil() as i32)
                .clamp(nw, nh)
        };
        let mut regions: Vec<Region> = self
            .done
            .iter()
            .map(|r| {
                // Evidence frame: among frames close to the peak that show about the same
                // region about as strongly, the sharpest, if it is clearly sharper.
                let p = r.peak;
                let best = r
                    .near
                    .iter()
                    .filter(|o| o.frame.abs_diff(p.frame) <= self.window && o.strength >= 0.7 * p.strength && o.bb.iou(&p.bb) >= 0.5)
                    .max_by(|a, b| a.sharp.total_cmp(&b.sharp))
                    .copied()
                    .unwrap_or(p);
                let ev = if best.sharp >= 1.15 * p.sharp { best } else { p };
                // A region that travelled is cropped where it was shown, not over its whole path.
                let b = if r.union.area() > 4 * ev.bb.area() { ev.bb } else { r.union };
                let cells = (b.y0..b.y1).flat_map(|cy| (b.x0..b.x1).map(move |cx| (cx, cy)));
                let mean_busy = cells.map(|(cx, cy)| self.busy[cy as usize * gw + cx as usize] as f32).sum::<f32>() / b.area().max(1) as f32;
                let rarity = 1.0 - ((mean_busy - r.frames as f32).max(0.0) / n as f32).min(1.0);
                Region {
                    f_start: r.first,
                    f_end: r.last,
                    f_strong_end: r.strong_last,
                    frames: r.frames,
                    frame: ev.frame,
                    bbox: native(&b),
                    union: native(&r.union),
                    score: p.strength * rarity * rarity,
                    peak: p.strength,
                    rarity,
                }
            })
            .collect();
        regions.sort_by_key(|r| (r.f_start, r.bbox.y0, r.bbox.x0));

        let mut out = self.out;
        out.regions = regions;
        if let Some(tr) = self.onset.take() {
            let (onsets, busy) = tr.finish();
            let last = n.saturating_sub(1);
            out.onsets = onsets
                .iter()
                .map(|o| {
                    let b = o.cells;
                    let cells = (b.y0..b.y1).flat_map(|cy| (b.x0..b.x1).map(move |cx| (cx, cy)));
                    let mean_busy = cells.map(|(cx, cy)| busy[cy as usize * gw + cx as usize] as f32).sum::<f32>() / b.area().max(1) as f32;
                    let rarity = 1.0 - ((mean_busy - o.frames as f32).max(0.0) / n as f32).min(1.0);
                    let bb = native(&b);
                    Region {
                        f_start: o.f_start,
                        f_end: o.f_end.min(last),
                        f_strong_end: o.f_end.min(last),
                        frames: o.frames,
                        frame: o.frame.min(last),
                        bbox: bb,
                        union: bb,
                        score: if self.tuning.onset.relative { o.peak / o.th.max(1.0) } else { o.peak }
                            * (o.hold as f32 / self.tuning.onset.hold_frames.max(1) as f32).min(1.0)
                            * o.calm
                            * o.calm
                            / if self.tuning.onset.crowd { o.crowd.sqrt() } else { 1.0 }
                            * rarity
                            * rarity,
                        peak: o.peak,
                        rarity,
                    }
                })
                .collect();
            out.onsets.sort_by_key(|r| (r.f_start, r.bbox.y0, r.bbox.x0));
        }
        // Runs of picture-wide change.
        let mut i = 0usize;
        while i < out.global.len() {
            if out.global[i] {
                let s = i;
                while i < out.global.len() && out.global[i] {
                    i += 1;
                }
                out.globals.push(GlobalRun { f_start: s as u32, f_end: i as u32 - 1, settled: (i as u32).min(n - 1), cut: ((i - s) as f32) < 0.5 * fps });
            } else {
                i += 1;
            }
        }
        out.repeats = repeat_runs(&out.delta);
        out
    }
}

/// Repeated frames: no difference at all while the neighbourhood is changing. `delta` is the
/// mean absolute difference of each frame to the previous one (index 0 is ignored).
pub fn repeat_runs(delta: &[f32]) -> Vec<Repeat> {
    let mut out = vec![];
    let mut i = 1usize;
    while i < delta.len() {
        // Slide the window back at the end instead of discarding most
        // of the context as motion slows down.
        let hi = (i + 13).min(delta.len());
        let lo = hi.saturating_sub(25);
        let mut nb = delta[lo..hi].to_vec();
        let local = median(&mut nb);
        if local > 0.5 && delta[i] < 0.1 * local {
            let s = i;
            while i < delta.len() && delta[i] < 0.1 * local {
                i += 1;
            }
            out.push(Repeat { f_start: s as u32, frames: (i - s) as u32 });
        } else {
            i += 1;
        }
    }
    out
}

/// Luma changes retain their full weight, and a colour-only change can also rule out a repeat.
pub(crate) fn frame_differences(a: [&[u8]; 3], b: [&[u8]; 3]) -> (f32, f32) {
    use crate::ff::filters::sad::sad;
    let dy = sad(a[0], b[0]);
    let n: usize = a.iter().map(|p| p.len()).sum();
    let combined = (dy + 2 * sad(a[1], b[1]) + 2 * sad(a[2], b[2])) as f32 / n.max(1) as f32;
    (combined, combined.max(dy as f32 / a[0].len().max(1) as f32))
}

/// Size of the analysis frames for a source.
pub fn scan_size(src: &VideoSource) -> (usize, usize) {
    // Both even: the frames are decoded with 4:2:0 chroma.
    let h = (SCAN_HEIGHT.min(src.height as usize) & !1).max(2);
    let w = ((src.width as usize * h / src.height.max(1) as usize) & !1).max(2);
    (w, h)
}

/// Seconds from the first frame to frame `f` (past the end: extrapolated at the frame rate).
pub fn time_of(src: &VideoSource, f: usize) -> f64 {
    match src.pts.get(f) {
        Some(t) => t - src.pts[0],
        None if f == src.frames() && src.end_s.is_some() => src.end_s.unwrap(),
        None => src.pts.last().map(|l| l - src.pts[0]).unwrap_or(0.0) + (f + 1 - src.pts.len()) as f64 / src.fps,
    }
}

/// One decode pass over the video. The scanner and the watcher measure each frame at the same
/// time, the watcher on its own thread; a cut it finds restarts the scanner before the next
/// frame, as when they ran one after the other.
pub fn scan(src: &VideoSource) -> Result<Scan> {
    scan_with(src, &Tuning::default())
}

/// [`scan`] with explicit scanner settings.
pub fn scan_with(src: &VideoSource, tuning: &Tuning) -> Result<Scan> {
    scan_frames(src, tuning, None)
}

pub(crate) fn scan_frames(src: &VideoSource, tuning: &Tuning, continuity: Option<&mut crate::continuity::Detector>) -> Result<Scan> {
    scan_frames_tapped(src, tuning, continuity, None)
}

/// [`scan_frames`] that also feeds a repeat evidence collector (`--repeat-details`) from the
/// same decode pass, with the same motion scores.
pub(crate) fn scan_frames_tapped(
    src: &VideoSource,
    tuning: &Tuning,
    mut continuity: Option<&mut crate::continuity::Detector>,
    col: Option<&mut crate::repeats::Collector>,
) -> Result<Scan> {
    use std::sync::mpsc::sync_channel;
    use std::sync::Arc;
    let (w, h) = scan_size(src);
    let mut sc = Scanner::new(w, h, src.fps, src.width, src.height);
    sc.tuning = tuning.clone();
    let mut watch = crate::watch::Watch::new(w, h, src.fps, src.width, src.height);
    let (tx, rx) = sync_channel::<(Arc<crate::media::frame::Yuv>, f64)>(2);
    let (rtx, rrx) = sync_channel::<bool>(2);
    let mut previous: Option<Arc<crate::media::frame::Yuv>> = None;
    let mut motion = Vec::new();
    let (n, watch) = std::thread::scope(|s| -> Result<(usize, crate::watch::Watch)> {
        let wt = s.spawn(move || {
            for (y, t) in rx {
                if rtx.send(watch.push(&y.y, &y.u, &y.v, t)).is_err() {
                    break;
                }
            }
            watch
        });
        let mut each = |f: usize, y: crate::media::frame::Yuv| -> f32 {
            let t = time_of(src, f);
            if let Some(detector) = continuity.as_deref_mut() {
                detector.push(f, t, &y.y);
            }
            let y = Arc::new(y);
            let m = previous.as_ref().map_or(0.0, |p| frame_differences([&p.y, &p.u, &p.v], [&y.y, &y.u, &y.v]).1);
            motion.push(m);
            previous = Some(y.clone());
            let _ = tx.send((y.clone(), t));
            sc.push(&y.y, src.key.get(f).copied().unwrap_or(false));
            if rrx.recv().unwrap_or(false) {
                sc.restart();
            }
            m
        };
        let n = match col {
            None => video::decode_yuv_owned(&src.path, w, h, |f, y| {
                each(f, y);
            }),
            Some(c) => (|| {
                let mut v = crate::media::decode::Video::open(&src.path)?;
                crate::repeats::prepare(&mut v);
                let hash = c.wants_hash();
                video::decode_yuv_tapped(
                    &v,
                    w,
                    h,
                    (0, v.frames()),
                    video::native_bytes(&v),
                    |n| crate::repeats::native_of(n, hash),
                    |f, y, native| {
                        let m = each(f, y);
                        c.push(f, m, native);
                    },
                )
            })(),
        };
        drop(tx);
        let watch = wt.join().map_err(|_| anyhow::anyhow!("the watcher thread panicked"))?;
        Ok((n?, watch))
    })?;
    if n == 0 {
        bail!("no frame of {} could be decoded", src.path.display());
    }
    let mut out = sc.finish();
    out.repeats = repeat_runs(&motion);
    out.watch = watch.finish(time_of(src, n));
    Ok(out)
}

/// What kind of video the selection is tuned for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    /// Screen recordings and app captures: static picture, small sharp changes.
    Ui,
    /// Game capture: a busy picture, larger and faster changes.
    Gameplay,
    /// A presentation: a talk with slides, a lecture, a narrated deck. Pictures that hold
    /// still between cuts and slide changes; what matters is the text on each.
    Talk,
    /// Anything else.
    General,
}

impl Content {
    pub fn name(&self) -> &'static str {
        match self {
            Content::Ui => "ui",
            Content::Gameplay => "gameplay",
            Content::Talk => "talk",
            Content::General => "general",
        }
    }
    /// A screen or a slide: a still picture whose text matters and in which things appear
    /// without having to travel there.
    pub fn screen(&self) -> bool {
        matches!(self, Content::Ui | Content::Talk)
    }
    pub fn parse(s: &str) -> Option<Option<Content>> {
        match s {
            "auto" => Some(None),
            "ui" => Some(Some(Content::Ui)),
            "gameplay" => Some(Some(Content::Gameplay)),
            "talk" | "presentation" => Some(Some(Content::Talk)),
            "general" => Some(Some(Content::General)),
            _ => None,
        }
    }
    /// The three measurements `detect` decides on: share of frames that changed picture-wide,
    /// median share of active cells, median frame-to-frame difference (grey levels).
    pub fn stats(scan: &Scan) -> (f32, f32, f32) {
        let n = scan.frames.max(1) as f32;
        let global = scan.global.iter().filter(|g| **g).count() as f32 / n;
        let (mut fr, mut d) = (scan.active_frac.clone(), scan.delta.clone());
        (global, median(&mut fr), median(&mut d))
    }
    /// Choose from what the scan measured. The median frame-to-frame difference separates the
    /// cases: under 0.5 grey levels on screen recordings, above 1 when the camera moves.
    pub fn detect(scan: &Scan) -> Content {
        let (global, _, motion) = Content::stats(scan);
        if global >= 0.10 || motion >= 1.0 {
            Content::Gameplay
        } else if Content::presentation(scan) {
            Content::Talk
        } else if global < 0.02 && motion < 0.5 {
            Content::Ui
        } else {
            Content::General
        }
    }
    /// A presentation, from what the scan measured. It was edited or vision-mixed (it has a
    /// cut), its picture changed at least four times (cuts and
    /// slide changes), and between those changes it mostly held still: most frames differ
    /// from the one before by under half a grey level, and at least half of the running time
    /// is in pictures that stayed four seconds or longer. A trailer or a vlog moves all the
    /// time; a game capture was ruled out before.
    pub fn presentation(scan: &Scan) -> bool {
        scan.fps > 0.0 && Self::presentation_at(scan, |f| f as f64 / scan.fps)
    }

    /// Weight quiet frames and holds by presentation time, including the last sample.
    pub(crate) fn presentation_at(scan: &Scan, time: impl Fn(u32) -> f64) -> bool {
        let w = &scan.watch;
        let duration = time(scan.frames);
        if w.cuts.is_empty() || w.cuts.len() + w.steps.len() < 4 || (w.steps.len() > w.cuts.len() && w.steps.len() as f64 * 8.0 > duration) {
            return false;
        }
        let quiet: f64 = scan.delta.iter().enumerate().filter(|(_, d)| **d < 0.5).map(|(k, _)| time(k as u32 + 1) - time(k as u32)).sum();
        quiet >= 0.6 * duration && Self::held(scan, time)
    }

    pub(crate) fn held(scan: &Scan, time: impl Fn(u32) -> f64) -> bool {
        let (w, n) = (&scan.watch, scan.frames);
        let mut bounds: Vec<_> = w.cuts.iter().chain(&w.steps).copied().filter(|&f| f > 0 && f < n).collect();
        bounds.sort_unstable();
        bounds.insert(0, 0);
        bounds.push(n);
        let held: f64 = bounds.windows(2).map(|b| time(b[1]) - time(b[0])).filter(|&d| d >= 4.0).sum();
        n > 0 && 2.0 * held >= time(n)
    }
    pub fn params(&self) -> SelectParams {
        match self {
            Content::Talk => SelectParams { pad: 24, min_context: 2, max_context: 6, max_crops: 32 },
            Content::Ui => SelectParams { pad: 24, min_context: 2, max_context: 6, max_crops: 32 },
            Content::Gameplay => SelectParams { pad: 40, min_context: 3, max_context: 10, max_crops: 32 },
            Content::General => SelectParams { pad: 32, min_context: 3, max_context: 8, max_crops: 32 },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SelectParams {
    /// Margin around a changed region, native pixels.
    pub pad: i32,
    /// Whole-frame context images that are bought before any crop.
    pub min_context: usize,
    /// Upper limit of context images; budget left after that stays unspent.
    pub max_context: usize,
    pub max_crops: usize,
}

/// The region to cut out for a changed box: a margin around it, at least `min` in size,
/// inside the frame.
pub fn crop_rect(bbox: &Rect, pad: i32, min: (i32, i32), w: u32, h: u32) -> Rect {
    let mut roi = bbox.pad(pad);
    let (cx, cy) = roi.center();
    if roi.w() < min.0 {
        roi = Rect::new(cx as i32 - min.0 / 2, roi.y0, cx as i32 + min.0 / 2, roi.y1);
    }
    if roi.h() < min.1 {
        roi = Rect::new(roi.x0, cy as i32 - min.1 / 2, roi.x1, cy as i32 + min.1 / 2);
    }
    // Shift back inside instead of cutting, so that the minimum size holds at the edges.
    let (dx, dy) = ((-roi.x0).max(0) - (roi.x1 - w as i32).max(0), (-roi.y0).max(0) - (roi.y1 - h as i32).max(0));
    Rect::new(roi.x0 + dx, roi.y0 + dy, roi.x1 + dx, roi.y1 + dy).clamp(w as i32, h as i32)
}

/// Long edge of a context frame as sent.
pub const CONTEXT_EDGE: u32 = 768;

/// Pick the images for a token budget. `event` of a picked image is the index of its region in
/// `scan.regions`; context frames that show the picture after a cut carry no event.
///
/// `overhead` is charged on top of every image: the tokens of the text that describes it.
/// The returned payload's `tokens` are image tokens only.
pub fn select(src: &VideoSource, scan: &Scan, cost: Profile, budget: u32, overhead: u32, sp: &SelectParams) -> Payload {
    let (w, h) = (src.width, src.height);
    let n = (scan.frames.max(1) as usize).min(src.frames().max(1));
    let mut out = Payload::default();
    // Context frames shrink when the budget cannot pay for one at the usual size.
    let mut scale = (CONTEXT_EDGE as f64 / w.max(h) as f64).min(1.0);
    let ctx = |f: u32, s: f64| PayloadImage::new(cost, f, None, w, h, s, ImageKind::Context, false);
    if ctx(0, scale).tokens > budget {
        scale = cost.fit_scale(w, h, budget).unwrap_or(scale).min(scale);
    }
    let ctx_cost = ctx(0, scale).tokens.max(1) + overhead;
    let reserve = (sp.min_context as u32 * ctx_cost).min(budget);
    let spent = |out: &Payload| out.tokens + overhead * out.images.len() as u32;

    let mut order: Vec<usize> = (0..scan.regions.len()).collect();
    order.sort_by(|a, b| scan.regions[*b].score.total_cmp(&scan.regions[*a].score));
    let mut crops = 0;
    for i in order {
        if crops >= sp.max_crops {
            break;
        }
        let r = &scan.regions[i];
        let frame = r.frame.min(n as u32 - 1);
        let mut roi = r.bbox.pad(sp.pad);
        let (cx, cy) = roi.center();
        if roi.w() < 96 {
            roi = Rect::new(cx as i32 - 48, roi.y0, cx as i32 + 48, roi.y1);
        }
        if roi.h() < 64 {
            roi = Rect::new(roi.x0, cy as i32 - 32, roi.x1, cy as i32 + 32);
        }
        let roi = roi.clamp(w as i32, h as i32);
        let mut img = if 2 * roi.area() > w as i64 * h as i64 {
            PayloadImage::new(cost, frame, None, w, h, scale, ImageKind::Context, true)
        } else {
            PayloadImage::new(cost, frame, Some(roi), w, h, 1.0, ImageKind::DeltaCrop, true)
        };
        if spent(&out) + img.tokens + overhead + reserve > budget {
            continue;
        }
        img.event = Some(i);
        crops += 1;
        out.push(img);
    }

    // Context: evenly spaced frames, each moved to the settled picture after a nearby cut, or
    // else to the sharpest frame within a quarter second that is not inside a cut or
    // transition. Sustained motion is not a cut and moves nothing.
    let mut in_cut = vec![false; n];
    for g in scan.globals.iter().filter(|g| g.cut) {
        let (a, b) = ((g.f_start as usize).min(n - 1), (g.f_end as usize).min(n - 1));
        in_cut[a..=b].fill(true);
    }
    let sharpest_near = |f: u32| -> u32 {
        let win = ((0.25 * src.fps) as usize).max(1);
        let (lo, hi) = ((f as usize).saturating_sub(win), (f as usize + win + 1).min(n));
        (lo..hi).filter(|&k| !in_cut[k]).max_by(|a, b| scan.sharp[*a].total_cmp(&scan.sharp[*b])).unwrap_or(f as usize) as u32
    };
    let mut context: Vec<u32> = vec![];
    // One context frame is always sent, even when the budget is nearly gone.
    let n_ctx = (((budget.saturating_sub(spent(&out))) / ctx_cost) as usize).clamp(1, sp.max_context.max(1));
    if n_ctx > 0 {
        // Coverage in time comes first: a slot moves to a cut only when the cut is within a
        // quarter of the spacing between slots.
        let reach = (n / n_ctx / 4) as u32;
        let cuts: Vec<u32> =
            scan.globals.iter().filter(|g| g.cut && g.f_start > 0 && (g.settled as usize) < n).map(|g| sharpest_after(scan, g.settled, n, src.fps)).collect();
        let mut picks: Vec<u32> = uniform(n_ctx, n)
            .into_iter()
            .map(|f| match cuts.iter().min_by_key(|c| c.abs_diff(f)) {
                Some(&c) if c.abs_diff(f) <= reach => c,
                _ => sharpest_near(f),
            })
            .collect();
        picks.sort_unstable();
        picks.dedup();
        // A context frame that shows the same picture as the one before it is not sent: on a
        // video in which nothing moved, one frame says everything.
        let mut last: Option<u32> = None;
        picks.retain(|&f| {
            let same = last.is_some_and(|p| scan.delta.get(p as usize + 1..=f as usize).is_some_and(|d| d.iter().sum::<f32>() < 0.25));
            if !same {
                last = Some(f);
            }
            !same
        });
        context = picks;
    }
    for f in context {
        if out.images.iter().any(|i| i.frame == f && i.roi.is_none()) {
            continue;
        }
        out.push(ctx(f, scale));
    }
    out.sort();
    out
}

/// The sharpest frame in the quarter second after a cut has settled.
fn sharpest_after(scan: &Scan, f: u32, n: usize, fps: f64) -> u32 {
    let hi = (f as usize + ((0.25 * fps) as usize).max(1)).min(n);
    (f as usize..hi).filter(|&k| !scan.global.get(k).copied().unwrap_or(false)).max_by(|a, b| scan.sharp[*a].total_cmp(&scan.sharp[*b])).unwrap_or(f as usize)
        as u32
}

#[test]
fn holds_use_elapsed_time_even_when_most_frames_are_in_short_bursts() {
    let mut scan = Scan { frames: 100, fps: 10.0, ..Default::default() };
    scan.watch.cuts = vec![25, 50, 75, 99];
    assert!(!Content::held(&scan, |f| f as f64 / 10.0));
    // First 99 frames in 0.99s followed by one nine-second hold.
    assert!(Content::held(&scan, |f| if f == 100 { 9.99 } else { f as f64 / 100.0 }));
}
