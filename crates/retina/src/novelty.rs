//! Appearance detection for real footage (Retina 0.6).
//!
//! The background differencer of [`crate::fast`] asks "does this cell differ from what was
//! there before?". On real footage almost everything does: the camera moves, people walk,
//! the exposure drifts, and a crop budget of a dozen images is spent on that activity. A
//! defect (an error toast, a missing texture, a pop-in) is different in kind, not in size:
//! its content was **nowhere nearby in the previous frame**. Motion only moves content.
//!
//! [`novelty_map`] measures that per 8×8 cell: the smallest zero-mean SAD between the cell and
//! a block of the previous frame, searched around the frame's dominant displacement and then
//! locally. Zero-mean makes it blind to brightness offsets (auto-exposure, flicker,
//! re-coded key frames); the search makes it blind to camera motion and to most object
//! motion. What is left is content that appeared.
//!
//! [`OnsetTracker`] turns the map into events: connected cells that appeared, linked over the
//! two or three frames an appearance takes, and closed by the matching disappearance at the
//! same place (which is also "new" content: the background coming back).

use crate::util::{median, Rect};
use rayon::prelude::*;

/// Cell edge in analysis pixels; the same grid as the background differencer.
pub const CELL: usize = 8;

/// Summed-area table of a luma frame, `(w + 1) × (h + 1)`.
pub fn sat(y: &[u8], w: usize, h: usize) -> Vec<u32> {
    let mut s = vec![0u32; (w + 1) * (h + 1)];
    for py in 0..h {
        let mut row = 0u32;
        for px in 0..w {
            row += y[py * w + px] as u32;
            s[(py + 1) * (w + 1) + px + 1] = s[py * (w + 1) + px + 1] + row;
        }
    }
    s
}

#[inline]
fn block_sum(s: &[u32], w: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> u32 {
    let st = w + 1;
    s[y1 * st + x1] + s[y0 * st + x0] - s[y0 * st + x1] - s[y1 * st + x0]
}

/// Brightness offset allowed between a block and its match beyond the frame's own offset:
/// vignetting and uneven exposure, not a plate or a sprite that appeared.
const LOCAL_TOL: f32 = 6.0;

/// SAD per pixel between `cur[x0..x1, y0..y1]` and `prev` displaced by `(dx, dy)`, after
/// removing the brightness offset between the two blocks within `kg ± LOCAL_TOL` (`kg`: the
/// frame's offset; `None` for a fully zero-mean comparison), or `None` when the displaced block
/// leaves the frame. `stride` samples every n-th pixel.
#[inline]
fn zsad(
    cur: &[u8],
    prev: &[u8],
    sp: &[u32],
    w: usize,
    h: usize,
    (x0, y0, x1, y1): (usize, usize, usize, usize),
    mc: f32,
    (dx, dy): (i32, i32),
    stride: usize,
    kg: Option<f32>,
) -> Option<f32> {
    let (px0, py0) = (x0 as i32 + dx, y0 as i32 + dy);
    let (px1, py1) = (x1 as i32 + dx, y1 as i32 + dy);
    if px0 < 0 || py0 < 0 || px1 > w as i32 || py1 > h as i32 {
        return None;
    }
    let n = ((x1 - x0) * (y1 - y0)) as f32;
    let mp = block_sum(sp, w, px0 as usize, py0 as usize, px1 as usize, py1 as usize) as f32 / n;
    let k = match kg {
        Some(g) => (mc - mp).clamp(g - LOCAL_TOL, g + LOCAL_TOL),
        None => mc - mp,
    }
    .round() as i32;
    let (mut sum, mut cnt) = (0u32, 0u32);
    let mut yy = y0;
    while yy < y1 {
        let rc = &cur[yy * w + x0..yy * w + x1];
        let pr = (yy as i32 + dy) as usize * w;
        let rp = &prev[(pr as i32 + x0 as i32 + dx) as usize..(pr as i32 + x1 as i32 + dx) as usize];
        let mut xx = 0;
        while xx < rc.len() {
            sum += (rc[xx] as i32 - rp[xx] as i32 - k).unsigned_abs();
            cnt += 1;
            xx += stride;
        }
        yy += stride;
    }
    Some(sum as f32 / cnt.max(1) as f32)
}

fn cell_bounds(c: usize, gw: usize, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let (cx, cy) = (c % gw, c / gw);
    let (x0, y0) = (cx * CELL, cy * CELL);
    (x0, y0, (x0 + CELL).min(w), (y0 + CELL).min(h))
}

/// The frame's dominant displacement from `prev` to `cur`, in analysis pixels: median of the
/// best matches of a sparse set of textured cells, searched coarsely over ±24 px.
pub fn global_shift(cur: &[u8], prev: &[u8], sp: &[u32], sc: &[u32], w: usize, h: usize) -> (i32, i32) {
    let (gw, gh) = (w.div_ceil(CELL), h.div_ceil(CELL));
    const R: i32 = 24;
    let cells: Vec<usize> = (2..gh.saturating_sub(2)).step_by(4).flat_map(|cy| (2..gw.saturating_sub(2)).step_by(4).map(move |cx| cy * gw + cx)).collect();
    let found: Vec<(i32, i32)> = cells
        .par_iter()
        .filter_map(|&c| {
            let b = cell_bounds(c, gw, w, h);
            let n = ((b.2 - b.0) * (b.3 - b.1)) as f32;
            let mc = block_sum(sc, w, b.0, b.1, b.2, b.3) as f32 / n;
            // Flat cells match anywhere and say nothing about the motion.
            let tex = (b.1..b.3).map(|yy| (b.0 + 1..b.2).map(|xx| cur[yy * w + xx].abs_diff(cur[yy * w + xx - 1]) as u32).sum::<u32>()).sum::<u32>() as f32 / n;
            if tex < 3.0 {
                return None;
            }
            let mut best = (f32::MAX, (0, 0));
            for dy in (-R..=R).step_by(2) {
                for dx in (-R..=R).step_by(2) {
                    if let Some(v) = zsad(cur, prev, sp, w, h, b, mc, (dx, dy), 2, None) {
                        if v < best.0 {
                            best = (v, (dx, dy));
                        }
                    }
                }
            }
            let (bx, by) = best.1;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if let Some(v) = zsad(cur, prev, sp, w, h, b, mc, (bx + dx, by + dy), 1, None) {
                        if v < best.0 {
                            best = (v, (bx + dx, by + dy));
                        }
                    }
                }
            }
            Some(best.1)
        })
        .collect();
    if found.len() < 4 {
        return (0, 0);
    }
    let mut xs: Vec<f32> = found.iter().map(|d| d.0 as f32).collect();
    let mut ys: Vec<f32> = found.iter().map(|d| d.1 as f32).collect();
    (median(&mut xs).round() as i32, median(&mut ys).round() as i32)
}

/// Unexplained change of every cell of `cur` against `prev` (SAD per pixel, grey levels, after
/// the frame's brightness offset), after the best displacement around `(0, 0)` and around `g`
/// (±1 px), and, for cells those leave unexplained, after a local search of ±6 px around both.
pub fn novelty_map(cur: &[u8], prev: &[u8], sp: &[u32], sc: &[u32], w: usize, h: usize, g: (i32, i32)) -> Vec<f32> {
    let (gw, gh) = (w.div_ceil(CELL), h.div_ceil(CELL));
    /// Below this the cell did not change at all (compression noise).
    const STILL: f32 = 2.0;
    /// Below this the cell is explained by the global or a ±1 px motion.
    const EXPLAINED: f32 = 4.0;
    let centres: Vec<(i32, i32)> = if g == (0, 0) { vec![(0, 0)] } else { vec![(0, 0), g] };
    // The frame's brightness offset (auto-exposure, a fade, flicker): median over the cells of
    // the mean difference to their block at the dominant displacement.
    let mut offs: Vec<f32> = (0..gw * gh)
        .filter_map(|c| {
            let b = cell_bounds(c, gw, w, h);
            let (px0, py0, px1, py1) = (b.0 as i32 + g.0, b.1 as i32 + g.1, b.2 as i32 + g.0, b.3 as i32 + g.1);
            if px0 < 0 || py0 < 0 || px1 > w as i32 || py1 > h as i32 {
                return None;
            }
            let n = ((b.2 - b.0) * (b.3 - b.1)) as f32;
            Some((block_sum(sc, w, b.0, b.1, b.2, b.3) as f32 - block_sum(sp, w, px0 as usize, py0 as usize, px1 as usize, py1 as usize) as f32) / n)
        })
        .collect();
    let kg = if offs.is_empty() { 0.0 } else { median(&mut offs) };
    let kg = Some(kg);
    (0..gw * gh)
        .into_par_iter()
        .map(|c| {
            let b = cell_bounds(c, gw, w, h);
            let n = ((b.2 - b.0) * (b.3 - b.1)) as f32;
            let mc = block_sum(sc, w, b.0, b.1, b.2, b.3) as f32 / n;
            let mut best = zsad(cur, prev, sp, w, h, b, mc, (0, 0), 1, kg).unwrap_or(f32::MAX);
            if best < STILL {
                return best;
            }
            // Under a pan, content entering at the edge was outside the previous frame: it is
            // new to the picture, not new to the scene.
            if g != (0, 0) && zsad(cur, prev, sp, w, h, b, mc, g, 4, kg).is_none() {
                return 0.0;
            }
            for &(gx, gy) in &centres {
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        if let Some(v) = zsad(cur, prev, sp, w, h, b, mc, (gx + dx, gy + dy), 1, kg) {
                            best = best.min(v);
                        }
                    }
                }
            }
            if best < EXPLAINED {
                return best;
            }
            for &(gx, gy) in &centres {
                let mut local = (f32::MAX, (gx, gy));
                for dy in (-6..=6).step_by(2) {
                    for dx in (-6..=6).step_by(2) {
                        if let Some(v) = zsad(cur, prev, sp, w, h, b, mc, (gx + dx, gy + dy), 1, kg) {
                            if v < local.0 {
                                local = (v, (gx + dx, gy + dy));
                            }
                        }
                    }
                }
                let (bx, by) = local.1;
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        if let Some(v) = zsad(cur, prev, sp, w, h, b, mc, (bx + dx, by + dy), 1, kg) {
                            local.0 = local.0.min(v);
                        }
                    }
                }
                best = best.min(local.0);
            }
            if best == f32::MAX {
                0.0
            } else {
                best
            }
        })
        .collect()
}

/// Settings of the appearance detector.
#[derive(Clone, Debug, PartialEq)]
pub struct OnsetParams {
    /// Lowest novelty that counts, grey levels.
    pub min: f32,
    /// A cell is new when its novelty exceeds this multiple of the frame's 75th percentile:
    /// a frame full of unexplained activity needs more.
    pub k_p75: f32,
    /// After appearing, the content must hold: on the next frame the cell's novelty is below
    /// this share of what it was (and below `min`).
    pub hold: f32,
    /// Fewest cells of one appearance.
    pub min_cells: usize,
    /// Cells closer than this (in cells) belong to the same appearance: the glyphs of one
    /// line of text, the parts of one sprite.
    pub link: i32,
    /// Frames after the appearance over which holding is counted. An appearance that holds
    /// for all of them (or that disappears again at the same place: a pulse) ranks fully;
    /// one that holds for one frame only, a third.
    pub hold_frames: u32,
    /// Rank by novelty relative to the frame's threshold (how far it stands out from the
    /// unexplained activity of its own frame) instead of absolute novelty.
    pub relative: bool,
    /// Seconds before an appearance over which its place must have been calm: the share of
    /// those frames in which its cells (and their neighbours) were new is held against it.
    /// Real activity was already busy there; a toast or a broken texture comes out of calm.
    pub calm_s: f32,
    /// Divide by the square root of the number of appearances on the same frame.
    pub crowd: bool,
}

impl Default for OnsetParams {
    fn default() -> Self {
        OnsetParams { min: 10.0, k_p75: 3.0, hold: 0.5, min_cells: 2, link: 2, hold_frames: 3, relative: true, calm_s: 0.5, crowd: true }
    }
}

/// One appearance, in analysis cells and frame indices.
#[derive(Clone, Debug)]
pub struct Onset {
    /// First frame on which the content was new (a fade-in starts here).
    pub f_start: u32,
    /// The frame on which it had arrived and then held: the one to show.
    pub frame: u32,
    /// Last frame on which it was there: the frame before it disappeared at the same place,
    /// or `frame` when no disappearance was seen.
    pub f_end: u32,
    pub closed: bool,
    pub cells: Rect,
    /// Novelty on `frame`: mean over the upper half of its cells, grey levels.
    pub peak: f32,
    pub frames: u32,
    /// Frames it held after appearing (1 to `hold_frames`); a pulse counts fully.
    pub hold: u32,
    /// The novelty threshold of its frame.
    pub th: f32,
    /// Share of the frames before it in which its place was calm, 0 to 1.
    pub calm: f32,
    /// Appearances on the same frame, itself included.
    pub crowd: f32,
}

/// Turns novelty maps into appearances. A cell **appears** on frame `f` when it is new on `f`
/// (unexplained by motion) and holds on `f + 1` (explained, usually by no motion at all).
/// Churning content (water, foliage, hair, a crowd, particles) is new frame after frame and
/// never holds; a toast, a sprite, a label or a broken texture holds while it is there. A
/// fade-in is new on two frames and holds on the third: it appears on the second, at full
/// strength. The way back (the background returning at the same place, which is also new
/// and then holds) closes the appearance.
pub struct OnsetTracker {
    gw: usize,
    gh: usize,
    fps: f64,
    pub params: OnsetParams,
    /// The last frames: novelty, new cells, frame index.
    queue: std::collections::VecDeque<(Vec<f32>, Vec<bool>, u32, f32)>,
    /// Frames each cell has been new without a break, up to the frame being decided.
    streak: Vec<u32>,
    /// New cells of the decided frames, most recent last (`calm_s` worth).
    hist: std::collections::VecDeque<Vec<bool>>,
    open: Vec<Onset>,
    pub done: Vec<Onset>,
    /// Frames on which each cell appeared.
    pub busy: Vec<u32>,
}

impl OnsetTracker {
    pub fn new(gw: usize, gh: usize, fps: f64) -> Self {
        OnsetTracker {
            gw,
            gh,
            fps,
            params: OnsetParams::default(),
            queue: Default::default(),
            streak: vec![0; gw * gh],
            hist: Default::default(),
            open: vec![],
            done: vec![],
            busy: vec![0; gw * gh],
        }
    }

    /// Feed frame `f`'s novelty map. `allowed[c]` restricts where content may be new (on a
    /// still camera: cells that also differ from the background, so that the background
    /// coming back is not new); `None` allows every cell. Appearances are decided
    /// `hold_frames` frames late, when it is known whether the content held.
    pub fn push(&mut self, f: u32, nov: &[f32], allowed: Option<&[bool]>) {
        let mut sorted = nov.to_vec();
        let q = sorted.len() * 3 / 4;
        let p75 = *sorted.select_nth_unstable_by(q, |a, b| a.total_cmp(b)).1;
        let th = self.params.min.max(self.params.k_p75 * p75);
        let new: Vec<bool> = nov.iter().enumerate().map(|(c, &v)| v > th && allowed.is_none_or(|a| a[c])).collect();
        self.queue.push_back((nov.to_vec(), new, f, th));
        if self.queue.len() > self.params.hold_frames.max(1) as usize {
            self.decide();
        }
    }

    /// Decide the oldest queued frame.
    fn decide(&mut self) {
        let Some((n0, new0, f, th)) = self.queue.pop_front() else { return };
        let lim = |c: usize| self.params.min.min(self.params.hold * n0[c]);
        let hold: Vec<u32> = (0..n0.len())
            .map(|c| {
                if !new0[c] {
                    return 0;
                }
                self.queue.iter().take_while(|(nk, _, _, _)| nk[c] < lim(c)).count() as u32
            })
            .collect();
        self.appear(f, &n0, &hold, th);
        for (s, &x) in self.streak.iter_mut().zip(&new0) {
            *s = if x { *s + 1 } else { 0 };
        }
        self.hist.push_back(new0);
        let keep = ((self.params.calm_s as f64 * self.fps).round() as usize).max(1);
        while self.hist.len() > keep {
            self.hist.pop_front();
        }
    }

    fn appear(&mut self, f: u32, nov: &[f32], hold: &[u32], th: f32) {
        let (gw, gh, link) = (self.gw, self.gh, self.params.link);
        let second = self.fps.round().max(2.0) as u32;
        let held: Vec<bool> = hold.iter().map(|h| *h > 0).collect();
        let n_held = held.iter().filter(|x| **x).count();
        // Half the picture at once is a cut or a transition, not an appearance.
        if 2 * n_held <= held.len() {
            for (b, &x) in self.busy.iter_mut().zip(&held) {
                *b += x as u32;
            }
            // (box, novelty of each cell, longest streak, longest hold)
            let mut comps: Vec<(Rect, Vec<f32>, u32, u32)> = vec![];
            let mut seen = vec![false; held.len()];
            for start in 0..held.len() {
                if !held[start] || seen[start] {
                    continue;
                }
                let (mut stack, mut bb, mut vals, mut streak, mut hmax) = (vec![start], Rect::new(i32::MAX, i32::MAX, 0, 0), vec![], 0u32, 0u32);
                seen[start] = true;
                while let Some(i) = stack.pop() {
                    let (cx, cy) = ((i % gw) as i32, (i / gw) as i32);
                    bb = Rect::new(bb.x0.min(cx), bb.y0.min(cy), bb.x1.max(cx + 1), bb.y1.max(cy + 1));
                    vals.push(nov[i]);
                    streak = streak.max(self.streak[i]);
                    hmax = hmax.max(hold[i]);
                    for dy in -link..=link {
                        for dx in -link..=link {
                            let (nx, ny) = (cx + dx, cy + dy);
                            if nx >= 0 && ny >= 0 && (nx as usize) < gw && (ny as usize) < gh {
                                let j = ny as usize * gw + nx as usize;
                                if held[j] && !seen[j] {
                                    seen[j] = true;
                                    stack.push(j);
                                }
                            }
                        }
                    }
                }
                if vals.len() >= self.params.min_cells {
                    comps.push((bb, vals, streak, hmax));
                }
            }
            // Many appearances in one frame, all over the picture, are one thing going wrong
            // with the motion (a whip pan, a shake the search could not follow), not many
            // things appearing: each counts for less.
            let crowd = comps.len().max(1) as f32;
            for (bb, mut vals, streak, hmax) in comps {
                vals.sort_by(|a, b| b.total_cmp(a));
                let top = &vals[..vals.len().div_ceil(2)];
                let peak = top.iter().sum::<f32>() / top.len() as f32;
                // How calm its place was before: the share of earlier frames in which no cell
                // of it, or next to it, was new. The streak of a fade-in is not held against it.
                let around = bb.pad(1).clamp(gw as i32, gh as i32);
                let earlier = self.hist.len().saturating_sub(streak.min(2) as usize);
                let busy_frames = self
                    .hist
                    .iter()
                    .take(earlier)
                    .filter(|m| (around.y0..around.y1).any(|cy| (around.x0..around.x1).any(|cx| m[cy as usize * gw + cx as usize])))
                    .count();
                let calm = if earlier == 0 { 1.0 } else { 1.0 - busy_frames as f32 / earlier as f32 };
                // The way back: where something appeared less than a second ago.
                if let Some(k) = self.open.iter().position(|o| f > o.frame + 1 && f <= o.frame + second && o.cells.iou(&bb) >= 0.25) {
                    let mut o = self.open.remove(k);
                    o.f_end = f - 1;
                    o.closed = true;
                    o.hold = self.params.hold_frames.max(1);
                    self.done.push(o);
                    continue;
                }
                // A fade-in that was new for at most two frames before it held.
                let f_start = f.saturating_sub(streak.min(2));
                self.open.push(Onset { f_start, frame: f, f_end: f, closed: false, cells: bb, peak, frames: 1 + streak.min(2), hold: hmax, th, calm, crowd });
            }
        }
        let (keep, old): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open).into_iter().partition(|o| f <= o.frame + second);
        self.open = keep;
        self.done.extend(old);
    }

    pub fn finish(mut self) -> (Vec<Onset>, Vec<u32>) {
        while !self.queue.is_empty() {
            self.decide();
        }
        self.done.append(&mut self.open);
        (self.done, self.busy)
    }
}
