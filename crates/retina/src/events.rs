//! Backend-independent stages between the per-frame features and the compiler:
//! noise normalisation, active regions, temporal linking, events, repeated-frame anomalies.

use crate::backend::*;
use crate::util::{median, Rect};
use serde::Serialize;

#[derive(Clone, Debug)]
pub struct Params {
    /// Activity threshold on the normalised cell score, static camera.
    pub theta_z: f32,
    /// Same, moving camera (spatial normalisation is noisier).
    pub theta_zm: f32,
    pub eps: f32,
    pub eps_m: f32,
    pub alpha_stats: f32,
    pub warmup_s: f64,
    pub absorb_s: f64,
    pub link_gap_cells: i32,
    pub link_gap_frames: u32,
    /// A track seen in a single frame must reach this score (noise rejection).
    pub single_frame_z: f32,
    pub pair_window_s: f64,
    pub pair_iou: f64,
    pub global_frac: f32,
    /// Moving camera: minimum cell energy (grey levels) for a cell to count as active.
    pub min_energy_m: f32,
    /// Moving camera: a cell must also exceed this multiple of the frame's 90th-percentile energy.
    pub p90_factor: f32,
    /// Moving camera: a single-frame track must cover at least this many cells.
    pub min_blip_cells_m: i64,
    /// Moving camera: 99th percentile of the cell score (in robust sigmas) that a well
    /// registered frame stays under, and the largest factor by which the threshold may rise.
    pub tail_ref: f32,
    pub tail_max: f32,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            theta_z: 4.0,
            theta_zm: 6.0,
            eps: 0.5,
            eps_m: 0.05,
            alpha_stats: 0.02,
            warmup_s: 0.25,
            absorb_s: 3.0,
            link_gap_cells: 3,
            link_gap_frames: 2,
            single_frame_z: 8.0,
            pair_window_s: 2.0,
            pair_iou: 0.4,
            global_frac: 0.5,
            min_energy_m: 6.0,
            p90_factor: 3.0,
            min_blip_cells_m: 4,
            tail_ref: 3.0,
            tail_max: 4.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FrameSummary {
    pub index: u32,
    pub pts: f64,
    pub key_frame: bool,
    pub mode: Mode,
    pub sharpness: f32,
    pub frame_delta: f32,
    pub active_frac: f32,
    pub motion: Similarity,
    pub confidence: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    AppearanceChange,
    ObjectMotion,
    GlobalChange,
}

#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub id: usize,
    pub kind: EventKind,
    pub mode: Mode,
    /// First frame of the event and first frame after it.
    pub f_start: u32,
    pub f_end: u32,
    pub t_start: f64,
    pub t_end: f64,
    /// Union box over the event, native pixels.
    pub bbox: Rect,
    /// The frame and region the compiler should crop.
    pub crop_frame: u32,
    pub crop_bbox: Rect,
    pub peak_z: f32,
    /// Fraction of the video in which the event's region is active outside the event itself:
    /// 0 for a one-off, near 1 for a spinner or a scrolling list.
    pub recurrence: f32,
    /// How many other times the busiest cell of the region switched on during the video:
    /// 0 for a one-off, large for a blinking caret or an animated sprite.
    pub repeats: u32,
    /// The change stayed (absorbed into the background or never reverted).
    pub persistent: bool,
    pub speed_px_s: f64,
    pub direction_deg: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Anomaly {
    pub kind: &'static str,
    pub f_start: u32,
    pub t_start: f64,
    pub frames: u32,
}

#[derive(Clone, Copy)]
struct Entry {
    frame: u32,
    bbox: Rect,
    peak_z: f32,
    sharp: f32,
}

struct Track {
    entries: Vec<Entry>,
    mode: Mode,
}

/// Consumes features in order; produces events when finished.
pub struct Tracker {
    pub grid: Grid,
    fps: f64,
    p: Params,
    mu: Vec<f32>,
    sigma: Vec<f32>,
    act_count: Vec<u32>,
    onsets: Vec<u32>,
    z: Vec<f32>,
    active: Vec<bool>,
    absorb: Vec<bool>,
    age: Vec<u32>,
    warm: u32,
    last_mode: Mode,
    in_global: bool,
    open: Vec<Track>,
    closed: Vec<Track>,
    globals: Vec<u32>,
    pub frames: Vec<FrameSummary>,
    scratch: Vec<f32>,
    labels: Vec<u32>,
}

pub struct TrackerOutput {
    pub frames: Vec<FrameSummary>,
    pub events: Vec<Event>,
    pub anomalies: Vec<Anomaly>,
}

impl Tracker {
    pub fn new(grid: Grid, fps: f64, p: Params) -> Self {
        let n = grid.cells();
        Tracker {
            grid,
            fps,
            p,
            mu: vec![0.0; n],
            sigma: vec![0.0; n],
            act_count: vec![0; n],
            onsets: vec![0; n],
            z: vec![0.0; n],
            active: vec![false; n],
            absorb: vec![false; n],
            age: vec![0; n],
            warm: 0,
            last_mode: Mode::Static,
            in_global: false,
            open: vec![],
            closed: vec![],
            globals: vec![],
            frames: vec![],
            scratch: Vec::with_capacity(n),
            labels: vec![0; n],
        }
    }

    fn close_all(&mut self) {
        self.closed.append(&mut self.open);
    }

    fn score_static(&mut self, f: &FrameFeatures) {
        let (p, n) = (&self.p, self.z.len());
        let warm_frames = ((p.warmup_s * self.fps) as u32).max(3);
        if self.warm < warm_frames {
            let a = 1.0 / (self.warm as f32 + 1.0);
            for i in 0..n {
                let e = f.cell_energy[i];
                let d = (e - self.mu[i]).abs();
                self.mu[i] += a * (e - self.mu[i]);
                self.sigma[i] = if self.warm == 0 { 0.0 } else { self.sigma[i] + a * (d - self.sigma[i]) };
                self.z[i] = 0.0;
                self.active[i] = false;
            }
            self.warm += 1;
            return;
        }
        self.scratch.clear();
        for i in 0..n {
            self.z[i] = (f.cell_energy[i] - self.mu[i]) / (self.sigma[i] + p.eps);
            self.scratch.push(self.z[i]);
        }
        // Global-change normalisation: a uniform step (GOP pop, exposure) moves the median.
        let m = median(&mut self.scratch);
        for i in 0..n {
            self.z[i] -= m;
            self.active[i] = self.z[i] > p.theta_z;
            if !self.active[i] {
                let e = f.cell_energy[i];
                let d = (e - self.mu[i]).abs();
                self.mu[i] += p.alpha_stats * (e - self.mu[i]);
                self.sigma[i] += p.alpha_stats * (d - self.sigma[i]);
            }
        }
    }

    fn score_moving(&mut self, f: &FrameFeatures) {
        let (p, n) = (&self.p, self.z.len());
        const G0: f32 = 2.0;
        self.scratch.clear();
        self.scratch.extend((0..n).filter(|&i| !f.cell_invalid[i]).map(|i| f.cell_energy[i] / (f.cell_gradient[i] + G0)));
        if self.scratch.len() < 16 {
            self.z.fill(0.0);
            self.active.fill(false);
            return;
        }
        // Expected misregistration energy is proportional to local gradient, so the score is
        // the energy-to-gradient ratio in units of its robust spread over the frame.
        let b = median(&mut self.scratch);
        for v in self.scratch.iter_mut() {
            *v = (*v - b).abs();
        }
        let mut s = 1.4826 * median(&mut self.scratch) + p.eps_m;
        // Registration quality: when the camera model fits, almost no cell is far from the
        // median. If 1 % of the cells are (a mis-estimated frame, a layer the model missed),
        // the outliers come from the registration and the threshold rises with them, by at
        // most `tail_max` so that a large real event cannot hide itself.
        let k99 = self.scratch.len() * 99 / 100;
        let q99 = *self.scratch.select_nth_unstable_by(k99, |a, b| a.total_cmp(b)).1;
        s *= (q99 / s / p.tail_ref).clamp(1.0, p.tail_max);
        // Energy floor relative to the frame's own residual level: compression noise on a
        // fast-moving texture raises the 90th percentile, a small event does not.
        self.scratch.clear();
        self.scratch.extend((0..n).filter(|&i| !f.cell_invalid[i]).map(|i| f.cell_energy[i]));
        let k90 = self.scratch.len() * 9 / 10;
        let p90 = *self.scratch.select_nth_unstable_by(k90, |a, b| a.total_cmp(b)).1;
        let floor = p.min_energy_m.max(p.p90_factor * p90);
        for i in 0..n {
            if f.cell_invalid[i] {
                self.z[i] = 0.0;
                self.active[i] = false;
            } else {
                self.z[i] = (f.cell_energy[i] / (f.cell_gradient[i] + G0) - b) / s;
                self.active[i] = self.z[i] > p.theta_zm && f.cell_energy[i] > floor;
            }
        }
    }

    /// Connected components of the active mask (cells within one cell of each other join).
    fn components(&mut self, f: &FrameFeatures) -> Vec<Entry> {
        let (gw, gh) = (self.grid.gw as i32, self.grid.gh as i32);
        self.labels.fill(0);
        let mut out: Vec<Entry> = vec![];
        let mut stack: Vec<(i32, i32)> = vec![];
        for start in 0..self.active.len() {
            if !self.active[start] || self.labels[start] != 0 {
                continue;
            }
            let label = out.len() as u32 + 1;
            let (sx, sy) = (start as i32 % gw, start as i32 / gw);
            let mut bb = Rect::new(sx, sy, sx + 1, sy + 1);
            let (mut peak, mut sharp, mut cnt) = (0f32, 0f32, 0f32);
            self.labels[start] = label;
            stack.push((sx, sy));
            while let Some((x, y)) = stack.pop() {
                let i = (y * gw + x) as usize;
                bb = bb.union(&Rect::new(x, y, x + 1, y + 1));
                peak = peak.max(self.z[i]);
                sharp += f.sharpness_cells[i];
                cnt += 1.0;
                for dy in -2..=2 {
                    for dx in -2..=2 {
                        let (nx, ny) = (x + dx, y + dy);
                        if nx < 0 || ny < 0 || nx >= gw || ny >= gh {
                            continue;
                        }
                        let j = (ny * gw + nx) as usize;
                        if self.active[j] && self.labels[j] == 0 {
                            self.labels[j] = label;
                            stack.push((nx, ny));
                        }
                    }
                }
            }
            out.push(Entry { frame: f.index, bbox: bb, peak_z: peak, sharp: sharp / cnt });
        }
        out
    }

    pub fn finish(mut self) -> TrackerOutput {
        self.close_all();
        let (g, fps, p) = (self.grid, self.fps, self.p.clone());
        let act_count = std::mem::take(&mut self.act_count);
        let onsets = std::mem::take(&mut self.onsets);
        let frames = std::mem::take(&mut self.frames);
        let n_frames = frames.len() as u32;
        let pts = |f: u32| -> f64 {
            match frames.get(f as usize) {
                Some(s) => s.pts,
                None => frames.last().map(|s| s.pts + 1.0 / fps).unwrap_or(0.0),
            }
        };
        let mut events: Vec<Event> = vec![];
        for t in &self.closed {
            let (first, last) = (t.entries[0], *t.entries.last().unwrap());
            let peak = t.entries.iter().map(|e| e.peak_z).fold(0.0, f32::max);
            if t.entries.len() == 1 && (peak < p.single_frame_z || (t.mode == Mode::Moving && first.bbox.area() < p.min_blip_cells_m)) {
                continue;
            }
            let union = t.entries.iter().fold(first.bbox, |a, e| a.union(&e.bbox));
            let (c0, c1) = (first.bbox.center(), last.bbox.center());
            let disp = ((c1.0 - c0.0).powi(2) + (c1.1 - c0.1).powi(2)).sqrt();
            let moved = t.entries.len() >= 3 && disp > 2.0f64.max(0.5 * (first.bbox.w().max(first.bbox.h()) as f64));
            // Evidence frame: the sharpest entry in the central part of the track.
            let (lo, hi) = (t.entries.len() / 5, (t.entries.len() * 4).div_ceil(5).max(t.entries.len() / 5 + 1));
            let mut best = t.entries[lo..hi.min(t.entries.len())].iter().copied().max_by(|a, b| a.sharp.total_cmp(&b.sharp)).unwrap_or(first);
            // Moving camera: activity marks the instants at which something changed. The last
            // one may be the frame in which the event is already over, and weak activity before
            // the event may have been linked to it. The first strong entry is the onset, the
            // one frame that is certain to show the new state.
            if t.mode == Mode::Moving && !moved {
                best = t.entries.iter().copied().find(|e| e.peak_z >= 0.5 * peak).unwrap_or(first);
            }
            let dt = pts(last.frame) - pts(first.frame);
            let (kx, ky) = (g.cell as f64 * g.sx, g.cell as f64 * g.sy);
            let (vx, vy) = if moved && dt > 0.0 { ((c1.0 - c0.0) * kx / dt, (c1.1 - c0.1) * ky / dt) } else { (0.0, 0.0) };
            let dur = pts(last.frame + 1) - pts(first.frame);
            // Recurrence: how busy the event's cells are over the whole video, minus the event itself.
            let (mut acc, mut cells, mut busiest) = (0u64, 0u64, 0u32);
            for cy in union.y0..union.y1 {
                for cx in union.x0..union.x1 {
                    acc += act_count[cy as usize * g.gw + cx as usize] as u64;
                    busiest = busiest.max(onsets[cy as usize * g.gw + cx as usize]);
                    cells += 1;
                }
            }
            let own = (last.frame + 1 - first.frame) as f64;
            let recurrence = ((acc as f64 / cells.max(1) as f64 - own).max(0.0) / n_frames.max(1) as f64).min(1.0) as f32;
            events.push(Event {
                id: 0,
                kind: if moved { EventKind::ObjectMotion } else { EventKind::AppearanceChange },
                mode: t.mode,
                f_start: first.frame,
                f_end: last.frame + 1,
                t_start: pts(first.frame),
                t_end: pts(last.frame + 1),
                bbox: g.to_native(&union),
                crop_frame: best.frame,
                crop_bbox: g.to_native(&if moved { best.bbox } else { union }),
                peak_z: peak,
                recurrence,
                repeats: busiest.saturating_sub(1),
                persistent: t.mode == Mode::Static && (dur >= 0.9 * p.absorb_s || last.frame + 1 >= n_frames),
                speed_px_s: (vx * vx + vy * vy).sqrt(),
                direction_deg: if moved { Some(vy.atan2(vx).to_degrees()) } else { None },
            });
        }
        events.sort_by_key(|e| e.f_start);

        // Moving camera: a transient shows as an onset blip and an offset blip. Pair them.
        let mut used = vec![false; events.len()];
        let mut merged: Vec<Event> = vec![];
        for i in 0..events.len() {
            if used[i] {
                continue;
            }
            let mut a = events[i].clone();
            let short = |e: &Event| e.mode == Mode::Moving && e.kind == EventKind::AppearanceChange && e.f_end - e.f_start <= 3;
            if short(&a) {
                let partner = (i + 1..events.len()).find(|&j| {
                    !used[j]
                        && short(&events[j])
                        && events[j].f_start >= a.f_end
                        && events[j].t_start - a.t_end <= p.pair_window_s
                        && events[j].bbox.iou(&a.bbox) >= p.pair_iou
                });
                match partner {
                    Some(j) => {
                        used[j] = true;
                        let b = &events[j];
                        // Evidence: the onset frame or the one after it, whichever is sharper. The
                        // partner may be an unrelated later blip, so frames further into the
                        // interval are not certain to show the event.
                        let (lo, hi) = (a.crop_frame.max(a.f_start), b.f_start.max(a.f_start + 1));
                        let cand = (lo..(lo + 2).min(hi).max(lo + 1))
                            .max_by(|x, y| frames[*x as usize].sharpness.total_cmp(&frames[*y as usize].sharpness))
                            .unwrap_or(lo);
                        a.crop_frame = cand;
                        a.bbox = a.bbox.union(&b.bbox);
                        a.crop_bbox = a.bbox;
                        a.f_end = b.f_start;
                        a.t_end = b.t_start;
                        a.peak_z = a.peak_z.max(b.peak_z);
                    }
                    None => {
                        a.crop_frame = a.f_start;
                        a.persistent = true;
                    }
                }
            }
            merged.push(a);
        }
        for &f in &self.globals {
            merged.push(Event {
                id: 0,
                kind: EventKind::GlobalChange,
                mode: Mode::Static,
                f_start: f,
                f_end: f + 1,
                t_start: pts(f),
                t_end: pts(f + 1),
                bbox: Rect::new(0, 0, (g.aw as f64 * g.sx) as i32, (g.ah as f64 * g.sy) as i32),
                crop_frame: f,
                crop_bbox: Rect::new(0, 0, (g.aw as f64 * g.sx) as i32, (g.ah as f64 * g.sy) as i32),
                peak_z: 0.0,
                recurrence: 0.0,
                repeats: 0,
                persistent: true,
                speed_px_s: 0.0,
                direction_deg: None,
            });
        }
        merged.sort_by_key(|e| e.f_start);
        for (i, e) in merged.iter_mut().enumerate() {
            e.id = i;
        }

        // Repeated frames: delta near zero while the neighbourhood is changing.
        let mut anomalies = vec![];
        let deltas: Vec<f32> = frames.iter().map(|f| f.frame_delta).collect();
        let mut i = 1;
        while i < deltas.len() {
            let (lo, hi) = (i.saturating_sub(12), (i + 13).min(deltas.len()));
            let mut nb: Vec<f32> = deltas[lo..hi].to_vec();
            let local = median(&mut nb);
            if local > 0.5 && deltas[i] < 0.1 * local {
                let start = i;
                while i < deltas.len() && deltas[i] < 0.1 * local {
                    i += 1;
                }
                anomalies.push(Anomaly { kind: "frame_repeat", f_start: start as u32, t_start: pts(start as u32), frames: (i - start) as u32 });
            } else {
                i += 1;
            }
        }
        TrackerOutput { frames, events: merged, anomalies }
    }
}

impl FeatureSink for Tracker {
    fn push(&mut self, f: FrameFeatures) -> Feedback<'_> {
        let n = self.z.len();
        if f.mode != self.last_mode {
            self.close_all();
            self.age.fill(0);
            self.absorb.fill(false);
            if f.mode == Mode::Static {
                self.warm = 0;
            }
            self.last_mode = f.mode;
        }
        match f.mode {
            Mode::Static => self.score_static(&f),
            Mode::Moving => self.score_moving(&f),
        }
        let n_active = self.active.iter().filter(|a| **a).count();
        let frac = n_active as f32 / n as f32;
        let mut reset = false;
        if frac > self.p.global_frac {
            // Cut, fade or lighting step: one global event, then restart the statistics.
            if !self.in_global {
                self.globals.push(f.index);
            }
            self.in_global = true;
            self.active.fill(false);
            self.close_all();
            if f.mode == Mode::Static {
                reset = true;
                self.warm = 0;
            }
        } else {
            self.in_global = false;
        }
        let absorb_frames = (self.p.absorb_s * self.fps) as u32;
        let comps = self.components(&f);
        for i in 0..n {
            self.onsets[i] += (self.active[i] && self.age[i] == 0) as u32;
            self.age[i] = if self.active[i] { self.age[i] + 1 } else { 0 };
            self.act_count[i] += self.active[i] as u32;
            self.absorb[i] = f.mode == Mode::Static && self.age[i] > absorb_frames;
        }
        // Temporal linking.
        for c in comps {
            let best = self
                .open
                .iter()
                .enumerate()
                .filter(|(_, t)| t.entries.last().unwrap().bbox.gap(&c.bbox) <= self.p.link_gap_cells)
                .min_by_key(|(_, t)| (t.entries.last().unwrap().bbox.gap(&c.bbox), f.index - t.entries.last().unwrap().frame))
                .map(|(i, _)| i);
            match best {
                Some(i) => {
                    let last = self.open[i].entries.last_mut().unwrap();
                    if last.frame == f.index {
                        last.bbox = last.bbox.union(&c.bbox);
                        last.peak_z = last.peak_z.max(c.peak_z);
                    } else {
                        self.open[i].entries.push(c);
                    }
                }
                None => self.open.push(Track { entries: vec![c], mode: f.mode }),
            }
        }
        let gap = self.p.link_gap_frames;
        let mut k = 0;
        while k < self.open.len() {
            if f.index - self.open[k].entries.last().unwrap().frame > gap {
                let t = self.open.swap_remove(k);
                self.closed.push(t);
            } else {
                k += 1;
            }
        }
        self.frames.push(FrameSummary {
            index: f.index,
            pts: f.pts,
            key_frame: f.key_frame,
            mode: f.mode,
            sharpness: f.sharpness,
            frame_delta: f.frame_delta,
            active_frac: frac,
            motion: f.global_motion,
            confidence: f.motion_confidence,
        });
        Feedback { active: &self.active, absorb: &self.absorb, reset }
    }
}
