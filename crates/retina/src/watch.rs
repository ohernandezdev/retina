//! What the scanner's region tracker does not see, measured in the same decode pass:
//!
//! - **Cuts**: a frame that differs from the previous one far more than its neighbours did.
//!   They split the video into shots.
//! - **Colour appearances**: a blob of saturated colour where no such colour was a frame
//!   earlier, anywhere nearby. One that is gone again within 0.3 s is a colour flash (a
//!   missing-texture frame, a wrong-palette sprite); one that stays, away from the picture's
//!   edge, is an object that appeared instead of entering.
//! - **Steady states**: the frames on which the picture has settled after a burst of changes.
//!   A terminal or a chat that streams text is read from these, not from per-character crops
//!   ([`crate::sheet`] works out which rows are new in each).

use crate::util::{median, Rect};

/// Grid cell edge in analysis pixels (the scanner's).
const CELL: usize = 8;
const SECTORS: usize = 12;

#[derive(Clone, Debug)]
pub struct ColorEvent {
    pub f_start: u32,
    /// Last frame that shows it; `None` when it stayed.
    pub f_end: Option<u32>,
    /// Native pixels.
    pub bbox: Rect,
    pub color: &'static str,
    /// Size in grid cells at its onset.
    pub cells: u32,
    /// For one that stayed past a flash: the last frame that shows it, if it went away later
    /// (`None`: still there when the video ends).
    pub until: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct WatchOut {
    /// First frame of every shot after the first.
    pub cuts: Vec<u32>,
    pub colors: Vec<ColorEvent>,
    /// Frames that show a settled picture after a burst of changes; the first frame is one.
    pub states: Vec<u32>,
    /// Frames on which a part of the picture that had been still changed at once and then
    /// stayed as it was: a slide that changed next to a speaker, a page that was replaced.
    /// Not cuts (those are in `cuts`), and not motion, which goes on.
    pub steps: Vec<u32>,
    /// Per frame: share of cells with a colour that was not there a frame earlier, in percent.
    pub color_new: Vec<f32>,
    /// Per frame: where those cells are (native pixels), if any.
    pub color_bbox: Vec<Option<Rect>>,
    /// Per frame: box of the cells that changed most since the previous frame.
    pub peak_bbox: Vec<Option<Rect>>,
    pub delta: Vec<f32>,
}

struct Blob {
    frame: u32,
    sector: u8,
    bb: Rect,
    cells: u32,
    edge: bool,
}

pub struct Watch {
    w: usize,
    h: usize,
    gw: usize,
    gh: usize,
    sx: f64,
    sy: f64,
    fps: f64,
    prev: Vec<u8>,
    prev_hist: [u32; 32],
    /// Histograms of the last half second, oldest first.
    hists: std::collections::VecDeque<[u32; 32]>,
    recent: Vec<f32>,
    last_cut: u32,
    /// Hue sector of each cell in the previous frame; `SECTORS` means not saturated.
    prev_sector: Vec<u8>,
    appear: Vec<Blob>,
    vanish: Vec<Blob>,
    // Steady states.
    reference: Vec<u8>,
    last_active_t: f64,
    emitted: bool,
    t_prev: f64,
    /// Per cell: when it last moved.
    moved_t: Vec<f64>,
    /// Per cell: luma sum of the previous frame.
    prev_sum: Vec<u32>,
    pending: Vec<Step>,
    n: u32,
    out: WatchOut,
}

/// A step change being confirmed: cells that changed at once after being still.
struct Step {
    frame: u32,
    /// When it began, and the time of the last frame on which it was still going on.
    t0: f64,
    t: f64,
    /// Cells of long-still ground it has spread to since `t`.
    spread: usize,
    /// Its cells' bounding box, in cells.
    bbox: Rect,
    /// `(cell, luma sum before, moved again while it should rest)`.
    cells: Vec<(u32, u32, bool)>,
}

impl Step {
    /// Within two cells of its box.
    fn near(&self, cx: i32, cy: i32) -> bool {
        cx >= self.bbox.x0 - 2 && cx < self.bbox.x1 + 2 && cy >= self.bbox.y0 - 2 && cy < self.bbox.y1 + 2
    }
}

/// A step is confirmed once its cells have rested from `STEP_REST.0` to `STEP_REST.1` seconds
/// after it.
const STEP_REST: (f64, f64) = (0.4, 0.9);
/// A cell is still when it has not moved for this long.
const STEP_CALM: f64 = 0.5;
/// Ground that has not moved for this long is new to whatever moves over it.
const STEP_GROUND: f64 = 3.0;

fn cell_sums(y: &[u8], w: usize, h: usize, gw: usize, gh: usize) -> Vec<u32> {
    let mut sum = vec![0u32; gw * gh];
    for py in 0..h {
        let (row, cells) = (py * w, (py / CELL) * gw);
        for px in 0..w {
            sum[cells + px / CELL] += y[row + px] as u32;
        }
    }
    sum
}

fn color_name(sector: u8) -> &'static str {
    // Sectors of 30 degrees around the (Cb, Cr) plane, from atan2(Cr - 128, Cb - 128): pure
    // magenta is at 52 degrees, red at 109, yellow at 171, green at 232, cyan at 289, blue at 351.
    ["violet", "magenta", "pink", "red", "orange", "yellow", "lime", "green", "teal", "cyan", "azure", "blue"][sector as usize % SECTORS]
}

impl Watch {
    pub fn new(w: usize, h: usize, fps: f64, native_w: u32, native_h: u32) -> Self {
        let (gw, gh) = (w.div_ceil(CELL), h.div_ceil(CELL));
        Watch {
            w,
            h,
            gw,
            gh,
            sx: native_w as f64 / w as f64,
            sy: native_h as f64 / h as f64,
            fps: fps.max(1.0),
            prev: vec![],
            prev_hist: [0; 32],
            hists: Default::default(),
            recent: vec![],
            last_cut: 0,
            prev_sector: vec![],
            appear: vec![],
            vanish: vec![],
            reference: vec![],
            last_active_t: 0.0,
            emitted: true,
            t_prev: 0.0,
            moved_t: vec![],
            prev_sum: vec![],
            pending: vec![],
            n: 0,
            out: WatchOut::default(),
        }
    }

    fn native(&self, b: &Rect) -> Rect {
        let k = CELL as f64;
        let (nw, nh) = ((self.w as f64 * self.sx).round() as i32, (self.h as f64 * self.sy).round() as i32);
        Rect::new(
            (b.x0 as f64 * k * self.sx) as i32,
            (b.y0 as f64 * k * self.sy) as i32,
            (b.x1 as f64 * k * self.sx).ceil() as i32,
            (b.y1 as f64 * k * self.sy).ceil() as i32,
        )
        .clamp(nw, nh)
    }

    /// Hue sector per cell from the chroma planes (`w/2 × h/2`), `SECTORS` where the cell is
    /// not saturated.
    fn sectors(&self, u: &[u8], v: &[u8]) -> Vec<u8> {
        let (cw, ch, half) = (self.w / 2, self.h / 2, CELL / 2);
        let mut out = vec![SECTORS as u8; self.gw * self.gh];
        for gy in 0..self.gh {
            for gx in 0..self.gw {
                let (mut su, mut sv, mut n) = (0i32, 0i32, 0i32);
                for cy in gy * half..((gy + 1) * half).min(ch) {
                    for cx in gx * half..((gx + 1) * half).min(cw) {
                        su += u[cy * cw + cx] as i32 - 128;
                        sv += v[cy * cw + cx] as i32 - 128;
                        n += 1;
                    }
                }
                if n == 0 {
                    continue;
                }
                let (du, dv) = (su as f32 / n as f32, sv as f32 / n as f32);
                if du * du + dv * dv >= 44.0 * 44.0 {
                    let a = dv.atan2(du).to_degrees().rem_euclid(360.0);
                    out[gy * self.gw + gx] = ((a / 30.0) as usize % SECTORS) as u8;
                }
            }
        }
        out
    }

    /// Cells of `now` whose colour has no counterpart within two cells in `before`, grouped
    /// into blobs of at least four cells.
    fn novel(&self, now: &[u8], before: &[u8], frame: u32) -> (Vec<Blob>, usize) {
        let (gw, gh) = (self.gw as i32, self.gh as i32);
        let near =
            |s: u8, o: u8| o != SECTORS as u8 && ((s as i32 - o as i32).rem_euclid(SECTORS as i32)).min((o as i32 - s as i32).rem_euclid(SECTORS as i32)) <= 1;
        let mut new = vec![false; now.len()];
        let mut count = 0;
        for y in 0..gh {
            for x in 0..gw {
                let s = now[(y * gw + x) as usize];
                if s == SECTORS as u8 {
                    continue;
                }
                let mut found = false;
                'search: for dy in -2..=2 {
                    for dx in -2..=2 {
                        let (nx, ny) = (x + dx, y + dy);
                        if nx >= 0 && ny >= 0 && nx < gw && ny < gh && near(s, before[(ny * gw + nx) as usize]) {
                            found = true;
                            break 'search;
                        }
                    }
                }
                if !found {
                    new[(y * gw + x) as usize] = true;
                    count += 1;
                }
            }
        }
        let mut blobs = vec![];
        let mut seen = vec![false; now.len()];
        for start in 0..now.len() {
            if !new[start] || seen[start] {
                continue;
            }
            let s = now[start];
            let (mut stack, mut bb, mut cells) = (vec![start], Rect::new(i32::MAX, i32::MAX, 0, 0), 0u32);
            seen[start] = true;
            while let Some(i) = stack.pop() {
                let (cx, cy) = (i as i32 % gw, i as i32 / gw);
                bb = Rect::new(bb.x0.min(cx), bb.y0.min(cy), bb.x1.max(cx + 1), bb.y1.max(cy + 1));
                cells += 1;
                for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                    let (nx, ny) = (cx + dx, cy + dy);
                    if nx >= 0 && ny >= 0 && nx < gw && ny < gh {
                        let j = (ny * gw + nx) as usize;
                        if new[j] && !seen[j] && near(s, now[j]) {
                            seen[j] = true;
                            stack.push(j);
                        }
                    }
                }
            }
            if cells >= 4 {
                let edge = bb.x0 <= 1 || bb.y0 <= 1 || bb.x1 >= gw - 1 || bb.y1 >= gh - 1;
                blobs.push(Blob { frame, sector: s, bb, cells, edge });
            }
        }
        (blobs, count)
    }

    /// Step changes: many cells that were still change on one frame (or over a short
    /// transition) and are then still again, showing something else. A speaker who moves
    /// keeps moving, and a flash goes back to what was there: neither is a step. Several can
    /// be under way at once in different places (a slide changes while the speaker, who had
    /// paused, moves again), each confirmed on its own.
    fn step(&mut self, f: u32, t: f64, e: &[u32], sum: &[u32], cut: bool) {
        let area = (CELL * CELL) as u32;
        let (gw, min) = (self.gw as i32, self.step_min());
        let moving = |c: usize| e[c] > 6 * area;
        let mut pending = std::mem::take(&mut self.pending);
        pending.retain_mut(|p| {
            let since = t - p.t;
            if since >= STEP_REST.0 {
                p.cells.iter_mut().filter(|c| moving(c.0 as usize)).for_each(|c| c.2 = true);
            }
            if !cut && since < STEP_REST.1 {
                return true;
            }
            let n = p.cells.len();
            let rested = p.cells.iter().filter(|c| !c.2).count();
            let changed = p.cells.iter().filter(|c| sum[c.0 as usize].abs_diff(c.1) > 4 * area).count();
            // A cut ends the wait: the picture that the step led to is gone.
            if !cut && rested * 10 >= 7 * n && changed * 2 >= n {
                self.out.steps.push(p.frame);
            }
            false
        });
        if !cut {
            let mut loose: Vec<usize> = vec![];
            for c in (0..e.len()).filter(|&c| moving(c) && t - self.moved_t[c] >= STEP_CALM) {
                if pending.iter().any(|p| p.cells.iter().any(|x| x.0 as usize == c)) {
                    continue;
                }
                // A transition over a few frames is one step. It takes in the cells next to
                // it that change while it is under way, and afterwards those on ground that
                // had long been still: a second line that builds in, or something that
                // travels.
                let (cx, cy) = (c as i32 % gw, c as i32 / gw);
                let new_ground = t - self.moved_t[c] >= STEP_GROUND;
                match pending.iter_mut().find(|p| p.near(cx, cy) && (new_ground || t - p.t < STEP_REST.0)) {
                    Some(p) => {
                        p.cells.push((c as u32, self.prev_sum[c], false));
                        p.bbox = Rect::new(p.bbox.x0.min(cx), p.bbox.y0.min(cy), p.bbox.x1.max(cx + 1), p.bbox.y1.max(cy + 1));
                        p.spread += new_ground as usize;
                    }
                    None => loose.push(c),
                }
            }
            pending.retain_mut(|p| {
                // It goes on while its own cells still change or it keeps spreading. What
                // moves where it always moves (the speaker) does not prolong it.
                let own = p.cells.iter().filter(|x| moving(x.0 as usize)).count();
                if (t - p.t < STEP_REST.0 && 10 * own >= 3 * p.cells.len()) || 2 * p.spread >= min {
                    (p.t, p.spread) = (t, 0);
                }
                // Still going on after a second and a half: that is motion.
                p.t - p.t0 <= 1.5
            });
            if loose.len() >= min {
                let mut bbox = Rect::new(i32::MAX, i32::MAX, 0, 0);
                for &c in &loose {
                    let (cx, cy) = (c as i32 % gw, c as i32 / gw);
                    bbox = Rect::new(bbox.x0.min(cx), bbox.y0.min(cy), bbox.x1.max(cx + 1), bbox.y1.max(cy + 1));
                }
                pending.push(Step { frame: f, t0: t, t, spread: 0, bbox, cells: loose.into_iter().map(|c| (c as u32, self.prev_sum[c], false)).collect() });
            }
        }
        self.pending = pending;
        for c in (0..e.len()).filter(|&c| moving(c) || cut) {
            self.moved_t[c] = t;
        }
    }

    /// Fewest cells that make a step: a line of text, not a pointer or a blinking caret.
    fn step_min(&self) -> usize {
        (self.gw * self.gh / 160).max(16)
    }

    fn settle(&mut self, frame: u32) {
        if self.emitted || self.prev.is_empty() {
            return;
        }
        self.emitted = true;
        // Something must have changed since the last state: more than a cursor.
        let (w, gw) = (self.w, self.gw);
        let mut e = vec![0u32; gw * self.gh];
        for (i, (a, b)) in self.prev.iter().zip(&self.reference).enumerate() {
            e[(i / w / CELL) * gw + (i % w) / CELL] += a.abs_diff(*b) as u32;
        }
        if e.iter().filter(|&&s| s > 6 * (CELL * CELL) as u32).count() >= 6 {
            self.out.states.push(frame);
            self.reference = self.prev.clone();
        }
    }

    /// Push the next frame: luma `w × h`, chroma `w/2 × h/2` each (empty slices when there is
    /// none), and its time in seconds. Returns true when the frame starts a new shot.
    pub fn push(&mut self, y: &[u8], u: &[u8], v: &[u8], t: f64) -> bool {
        let f = self.n;
        self.n += 1;
        let (w, h, gw) = (self.w, self.h, self.gw);
        let mut hist = [0u32; 32];
        for &p in y.iter().step_by(2) {
            hist[(p >> 3) as usize] += 1;
        }
        let chroma = u.len() == (w / 2) * (h / 2) && v.len() == u.len();
        let sectors = if chroma { self.sectors(u, v) } else { vec![SECTORS as u8; gw * self.gh] };
        if self.prev.is_empty() {
            self.prev = y.to_vec();
            self.reference = y.to_vec();
            self.prev_hist = hist;
            self.prev_sector = sectors;
            self.out.delta.push(0.0);
            self.out.color_new.push(0.0);
            self.out.color_bbox.push(None);
            self.out.peak_bbox.push(None);
            // The first picture is the first state.
            self.out.states.push(0);
            self.t_prev = t;
            self.last_active_t = t;
            self.moved_t = vec![f64::NEG_INFINITY; gw * self.gh];
            self.prev_sum = cell_sums(y, w, h, gw, self.gh);
            return false;
        }
        // A pause of 0.6 s after activity: the previous frame shows a settled picture.
        if t - self.last_active_t >= 0.6 {
            self.settle(f - 1);
        }

        // Frame-to-frame difference per cell.
        let mut e = vec![0u32; gw * self.gh];
        let mut sum = vec![0u32; gw * self.gh];
        let mut total = 0u64;
        for py in 0..h {
            let (row, cells) = (py * w, (py / CELL) * gw);
            for px in 0..w {
                let d = y[row + px].abs_diff(self.prev[row + px]) as u32;
                e[cells + px / CELL] += d;
                sum[cells + px / CELL] += y[row + px] as u32;
                total += d as u64;
            }
        }
        let delta = total as f32 / (w * h) as f32;
        let area = (CELL * CELL) as u32;
        let moving = e.iter().filter(|&&s| s > 6 * area).count();
        if moving > 2 {
            self.last_active_t = t;
            self.emitted = false;
        }
        let max = e.iter().copied().max().unwrap_or(0);
        let peak = (max > 6 * area).then(|| {
            let th = (max / 2).max(6 * area);
            let mut bb = Rect::new(i32::MAX, i32::MAX, 0, 0);
            for (i, _) in e.iter().enumerate().filter(|(_, &s)| s >= th) {
                let (cx, cy) = ((i % gw) as i32, (i / gw) as i32);
                bb = Rect::new(bb.x0.min(cx), bb.y0.min(cy), bb.x1.max(cx + 1), bb.y1.max(cy + 1));
            }
            self.native(&bb)
        });
        self.out.peak_bbox.push(peak);

        // A cut: far more difference than the last frames showed, and a different histogram.
        let hd = hist.iter().zip(&self.prev_hist).map(|(a, b)| a.abs_diff(*b) as f32).sum::<f32>() / (2.0 * hist.iter().sum::<u32>().max(1) as f32);
        let mut recent = self.recent.clone();
        let base = median(&mut recent);
        let spaced = |gap: f64| (f - self.last_cut) as f64 >= gap * self.fps;
        // Either the frame stands far out from its neighbours, or it stands out and the
        // histogram moved; in both cases over a good part of the picture, which a banner or a
        // dialog that appears does not cover. A page that scrolls moves every pixel and leaves
        // the histogram as it was: that is not a cut.
        let spread = e.iter().filter(|&&s| s > 3 * area).count() * 5 >= e.len();
        let hard =
            spread && spaced(0.25) && ((delta >= 5.0 && delta >= 3.5 * base + 2.0 && hd >= 0.04) || (delta >= 10.0 && delta >= 2.5 * base + 3.0 && hd >= 0.1));
        // A dissolve or a fade has no single frame that stands out: the picture half a second
        // ago is simply a different picture. It counts once it has stopped changing.
        let half = (0.5 * self.fps).round().max(2.0) as usize;
        let drift = self
            .hists
            .front()
            .filter(|_| self.hists.len() >= half)
            .map(|old| hist.iter().zip(old).map(|(a, b)| a.abs_diff(*b) as f32).sum::<f32>() / (2.0 * hist.iter().sum::<u32>().max(1) as f32))
            .unwrap_or(0.0);
        let soft = drift >= 0.45 && hd < 0.03 && spaced(1.0);
        self.hists.push_back(hist);
        if self.hists.len() > half {
            self.hists.pop_front();
        }
        let cut = hard || soft;
        if cut {
            self.out.cuts.push(f);
            self.last_cut = f;
            self.recent.clear();
            self.hists.clear();
            // A new shot is a new picture for the steady states as well.
            self.last_active_t = t;
            self.emitted = false;
        } else {
            self.recent.push(delta);
            if self.recent.len() > 8 {
                self.recent.remove(0);
            }
        }

        // Colour that was not there, and colour that is gone.
        let (mut share, mut bbox) = (0.0, None);
        if chroma && !cut {
            let (ap, count) = self.novel(&sectors, &self.prev_sector, f);
            // A large share of new colour is a picture-wide change, not an object.
            if count * 100 <= 3 * sectors.len() {
                let (va, _) = self.novel(&self.prev_sector, &sectors, f);
                if !ap.is_empty() {
                    share = ap.iter().map(|b| b.cells).sum::<u32>() as f32 * 100.0 / sectors.len() as f32;
                    bbox = ap.iter().map(|b| b.bb).reduce(|a, b| a.union(&b)).map(|b| self.native(&b));
                }
                self.appear.extend(ap);
                self.vanish.extend(va);
            }
        }
        self.step(f, t, &e, &sum, cut);
        self.prev_sum = sum;
        self.out.color_new.push(share);
        self.out.color_bbox.push(bbox);
        self.out.delta.push(delta);
        self.prev.copy_from_slice(y);
        self.prev_hist = hist;
        self.prev_sector = sectors;
        self.t_prev = t;
        cut
    }

    /// `end_t` is the time at which the last frame stops being shown.
    pub fn finish(mut self, end_t: f64) -> WatchOut {
        if self.n > 0 && end_t - self.last_active_t >= 0.3 {
            self.settle(self.n - 1);
        }
        // Pair each appearance with the disappearance of the same colour at the same place.
        let flash = ((0.3 * self.fps).round() as u32).max(2);
        let mut used = vec![false; self.vanish.len()];
        let mut colors = vec![];
        for a in &self.appear {
            let same = |v: &Blob| {
                v.sector.abs_diff(a.sector).min(SECTORS as u8 - v.sector.abs_diff(a.sector)) <= 1
                    && v.bb.pad(3).intersect(&a.bb).area() * 2 >= a.bb.area().min(v.bb.area())
            };
            let gone = self.vanish.iter().enumerate().find(|(k, v)| !used[*k] && v.frame > a.frame && v.frame <= a.frame + flash && same(v));
            match gone {
                Some((k, v)) => {
                    used[k] = true;
                    colors.push(ColorEvent {
                        f_start: a.frame,
                        f_end: Some(v.frame - 1),
                        bbox: self.native(&a.bb.union(&v.bb)),
                        color: color_name(a.sector),
                        cells: a.cells,
                        until: None,
                    });
                }
                // Something that stays must be of a size to be an object, and must not have
                // come in over the picture's edge.
                None if !a.edge && a.cells >= 8 => {
                    let until = self.vanish.iter().filter(|v| v.frame > a.frame + flash && same(v)).map(|v| v.frame - 1).min();
                    colors.push(ColorEvent { f_start: a.frame, f_end: None, bbox: self.native(&a.bb), color: color_name(a.sector), cells: a.cells, until });
                }
                None => {}
            }
        }
        self.out.colors = colors;
        // Steps in different places are confirmed in the order their waits end.
        self.out.steps.sort_unstable();
        self.out.steps.dedup();
        self.out
    }
}
