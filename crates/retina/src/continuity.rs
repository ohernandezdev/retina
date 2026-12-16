//! Short changes to the geometry of a subject against a stable background.

use std::collections::VecDeque;

const WIDTH: usize = 96;
const HEIGHT: usize = 54;
const TILE: usize = 6;
const CONTEXT_S: f64 = 0.12;

struct Frame {
    index: u32,
    time: f64,
    luma: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Change {
    pub start: u32,
    pub end: u32,
    pub abrupt: bool,
    pub geometry_confirmed: bool,
    score: f32,
}

pub(crate) struct Detector {
    width: usize,
    height: usize,
    frames: VecDeque<Frame>,
    next: usize,
    pending: Option<Candidate>,
    changes: Vec<Change>,
}

struct Candidate {
    change: Change,
    before: Vec<u8>,
    after: Vec<u8>,
}

impl Detector {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, frames: VecDeque::new(), next: 1, pending: None, changes: Vec::new() }
    }

    pub fn push(&mut self, index: usize, time: f64, luma: &[u8]) {
        if self.width < WIDTH || self.height < HEIGHT {
            return;
        }
        let (width, height) = (self.width, self.height);
        let luma = (0..HEIGHT)
            .flat_map(|y| {
                (0..WIDTH).map(move |x| {
                    // Integrate four subpixel locations to reduce sensitivity to texture aliasing.
                    let row = |offset| ((4 * y + offset) * height / (4 * HEIGHT)) * width;
                    let col = |offset| (4 * x + offset) * width / (4 * WIDTH);
                    let sum: u16 =
                        [luma[row(1) + col(1)], luma[row(1) + col(3)], luma[row(3) + col(1)], luma[row(3) + col(3)]].into_iter().map(u16::from).sum();
                    (sum / 4) as u8
                })
            })
            .collect();
        self.frames.push_back(Frame { index: index as u32, time, luma });
        while self.next < self.frames.len() && self.frames[self.next].time + CONTEXT_S <= time {
            if let Some((change, start)) = self.detect(self.next) {
                if self.pending.as_ref().is_some_and(|p| change.start > p.change.end) {
                    self.flush();
                }
                if self.pending.as_ref().is_none_or(|p| (change.abrupt, change.score) > (p.change.abrupt, p.change.score)) {
                    self.pending = Some(Candidate { change, before: self.frames[start].luma.clone(), after: self.frames[self.next].luma.clone() });
                }
            }
            self.next += 1;
        }
        while self.next > 1 && (self.frames[1].time < time - 0.85 || self.frames.len() > 256) {
            self.frames.pop_front();
            self.next -= 1;
        }
        if self.frames.len() > 256 {
            self.frames.pop_front();
        }
    }

    pub fn finish(mut self) -> Vec<Change> {
        self.flush();
        self.changes
    }

    fn flush(&mut self) {
        if let Some(mut p) = self.pending.take() {
            p.change.geometry_confirmed = geometry_changed(&p.before, &p.after);
            self.changes.push(p.change);
        }
    }

    fn at(&self, time: f64) -> usize {
        let i = self.frames.partition_point(|f| f.time < time);
        match (i.checked_sub(1).and_then(|j| self.frames.get(j)), self.frames.get(i)) {
            (Some(a), Some(b)) if (time - a.time) < (b.time - time) => i - 1,
            (_, Some(_)) => i,
            _ => self.frames.len() - 1,
        }
    }

    fn detect(&self, end: usize) -> Option<(Change, usize)> {
        let b = &self.frames[end];
        let after = &self.frames[self.at(b.time + CONTEXT_S)];
        let mut best: Option<(Change, usize)> = None;
        for start in [end - 1, self.at(b.time - 0.28), self.at(b.time - 0.42), self.at(b.time - 0.52)] {
            let a = &self.frames[start];
            let abrupt = start == end - 1;
            if start >= end || b.time - a.time > 0.64 || (!abrupt && end - start < 4) {
                continue;
            }
            let before = &self.frames[self.at(a.time - CONTEXT_S)];
            if a.time - before.time < 0.06 || after.time - b.time < 0.06 {
                continue;
            }
            let energy = mse(&a.luma, &b.luma);
            if energy < 13.0 * 13.0 || mse(&before.luma, &a.luma).max(mse(&b.luma, &after.luma)) > 0.23 * energy {
                continue;
            }
            if !localized(&a.luma, &b.luma) {
                continue;
            }
            let score = if abrupt {
                energy
            } else {
                let mut last = 0.0;
                let mut error: f32 = 0.0;
                for fraction in [0.25, 0.5, 0.75] {
                    let middle = self.at(a.time + fraction * (b.time - a.time));
                    let (phase, residual) = blend_fit(&a.luma, &b.luma, &self.frames[middle].luma, energy);
                    if phase < last + 0.09 || phase > 0.94 {
                        error = 1.0;
                        break;
                    }
                    last = phase;
                    error = error.max(residual);
                }
                if error > 0.09 {
                    continue;
                }
                energy * (1.0 - 4.0 * error)
            };
            let change = Change { start: if abrupt { b.index } else { a.index + 1 }, end: b.index, abrupt, geometry_confirmed: false, score };
            if abrupt {
                return Some((change, start));
            }
            if best.is_none_or(|(old, _)| score > old.score) {
                best = Some((change, start));
            }
        }
        best
    }
}

const PATCH: usize = 25;

struct Anchor {
    x: usize,
    y: usize,
    patch: [f32; PATCH],
    same_place: f32,
}

// Keep the full interpolation footprint in the miniature for every searched scale.
const PATCH_MARGIN: usize = 8;

fn patch(image: &[u8], x: usize, y: usize, offsets: &[(isize, f32); 5]) -> Option<[f32; PATCH]> {
    let mut values = [0.0; PATCH];
    for (row, &(dy, fy)) in offsets.iter().enumerate() {
        for (col, &(dx, fx)) in offsets.iter().enumerate() {
            let i = (y as isize + dy) as usize * WIDTH + (x as isize + dx) as usize;
            let top = f32::from(image[i]) * (1.0 - fx) + f32::from(image[i + 1]) * fx;
            let bottom = f32::from(image[i + WIDTH]) * (1.0 - fx) + f32::from(image[i + WIDTH + 1]) * fx;
            values[row * 5 + col] = top * (1.0 - fy) + bottom * fy;
        }
    }
    let average = values.iter().sum::<f32>() / PATCH as f32;
    let norm = values
        .iter_mut()
        .map(|v| {
            *v -= average;
            *v * *v
        })
        .sum::<f32>()
        .sqrt();
    if norm < 40.0 {
        return None;
    }
    values.iter_mut().for_each(|v| *v /= norm);
    Some(values)
}

fn correlation(a: &[f32; PATCH], b: &[f32; PATCH]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn offsets(scale: f32) -> [(isize, f32); 5] {
    [-4.0, -2.0, 0.0, 2.0, 4.0].map(|o| {
        let p = o * scale;
        (p.floor() as isize, p - p.floor())
    })
}

fn anchors(a: &[u8], b: &[u8]) -> Vec<Anchor> {
    let unit = offsets(1.0);
    (PATCH_MARGIN..HEIGHT - PATCH_MARGIN)
        .step_by(TILE)
        .flat_map(|y| {
            (PATCH_MARGIN..WIDTH - PATCH_MARGIN).step_by(TILE).filter_map(move |x| {
                let p = patch(a, x, y, &unit)?;
                let same_place = patch(b, x, y, &unit).map_or(0.0, |q| correlation(&p, &q));
                let center = y * WIDTH + x;
                let delta = (-2..=2)
                    .flat_map(|dy| (-2..=2).map(move |dx| (center as isize + dy * WIDTH as isize + dx) as usize))
                    .map(|i| u32::from(a[i].abs_diff(b[i])))
                    .sum::<u32>();
                (delta >= 25 * 13 && same_place < 0.75).then_some(Anchor { x, y, patch: p, same_place })
            })
        })
        .collect()
}

fn matches(p: &Anchor, x: usize, y: usize, q: &[f32; PATCH]) -> bool {
    x.abs_diff(p.x) + y.abs_diff(p.y) >= 3 && correlation(&p.patch, q) >= (p.same_place + 0.19).max(0.84)
}

#[derive(Clone, Copy)]
struct Transform {
    scale: f32,
    dx: f32,
    dy: f32,
}

impl Transform {
    fn project(self, x: usize, y: usize) -> (isize, isize) {
        let project = |p: usize, span: usize, offset: f32| {
            let center = span as f32 * 0.5;
            (center + self.scale * (p as f32 - center) + offset).round() as isize
        };
        (project(x, WIDTH, self.dx), project(y, HEIGHT, self.dy))
    }

    fn inverse(self) -> Self {
        Self { scale: self.scale.recip(), dx: -self.dx / self.scale, dy: -self.dy / self.scale }
    }
}

fn supports(image: &[u8], anchors: &[Anchor], transform: Transform, needed: usize) -> bool {
    let sampling = offsets(transform.scale);
    anchors
        .iter()
        .filter(|p| {
            let (x, y) = transform.project(p.x, p.y);
            (-1..=1).any(|dy| {
                (-1..=1).any(|dx| {
                    let (x, y) = ((x + dx) as usize, (y + dy) as usize);
                    (PATCH_MARGIN..WIDTH - PATCH_MARGIN).contains(&x)
                        && (PATCH_MARGIN..HEIGHT - PATCH_MARGIN).contains(&y)
                        && patch(image, x, y, &sampling).is_some_and(|q| matches(p, x, y, &q))
                })
            })
        })
        .take(needed)
        .count()
        == needed
}

/// Vote for a common translation at each scale. Votes require texture to match
/// better after alignment. Check the inverse transform as well, so one-sided
/// matches contributed by added or removed overlays cannot establish continuity.
fn geometry_changed(a: &[u8], b: &[u8]) -> bool {
    let forward = anchors(a, b);
    let reverse = anchors(b, a);
    let support = |p: &[Anchor]| p.len().div_ceil(7).max(5);
    let needed = support(&forward);
    let back = support(&reverse);
    if forward.len() < needed || reverse.len() < back {
        return false;
    }

    // Two-pixel translation cells allow for sampling error. Search a bounded
    // range of scales in reciprocal pairs around the identity.
    for step in [0, -1, 1, -2, 2, -3, 3, -4, 4, -5, 5, -6, 6, -7, 7] {
        let scale = 1.06_f32.powi(step);
        let offsets = offsets(scale);
        let mut votes = [[0u8; WIDTH]; HEIGHT];
        let mut seen = [[0u8; WIDTH]; HEIGHT];
        let models: Vec<_> = (PATCH_MARGIN..HEIGHT - PATCH_MARGIN)
            .flat_map(|y| (PATCH_MARGIN..WIDTH - PATCH_MARGIN).filter_map(move |x| patch(b, x, y, &offsets).map(|p| (x, y, p))))
            .collect();
        for (id, p) in forward.iter().enumerate() {
            let (x, y) = (Transform { scale, dx: 0.0, dy: 0.0 }).project(p.x, p.y);
            for (bx, by, q) in &models {
                if !matches(p, *bx, *by, q) {
                    continue;
                }
                let dx = *bx as isize - x;
                let dy = *by as isize - y;
                for ty in [dy.div_euclid(2), (dy + 1).div_euclid(2)] {
                    for tx in [dx.div_euclid(2), (dx + 1).div_euclid(2)] {
                        let u = (tx + WIDTH as isize / 2) as usize;
                        let v = (ty + HEIGHT as isize / 2) as usize;
                        if u < WIDTH && v < HEIGHT && seen[v][u] != id as u8 + 1 {
                            seen[v][u] = id as u8 + 1;
                            votes[v][u] += 1;
                            let model = Transform { scale, dx: (tx * 2) as f32, dy: (ty * 2) as f32 };
                            if votes[v][u] as usize == needed && supports(a, &reverse, model.inverse(), back) {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }
    false
}

fn mse(a: &[u8], b: &[u8]) -> f32 {
    let sum: u64 = a.iter().zip(b).map(|(&x, &y)| (i32::from(x) - i32::from(y)).pow(2) as u64).sum();
    sum as f32 / a.len() as f32
}

/// A miniature of the frame must contain both strongly changed tiles and recognizable
/// fixed detail. Low-texture backgrounds and letterbox bars cannot establish continuity.
fn localized(a: &[u8], b: &[u8]) -> bool {
    let mut fixed = 0;
    let mut changed = 0;
    for y in (0..HEIGHT).step_by(TILE) {
        for x in (0..WIDTH).step_by(TILE) {
            let mut sum = 0u32;
            let mut square = 0u32;
            let mut diff = 0u32;
            for row in y..y + TILE {
                for col in x..x + TILE {
                    let k = row * WIDTH + col;
                    let luma = u32::from(a[k]);
                    sum += luma;
                    square += luma * luma;
                    diff += u32::from(a[k].abs_diff(b[k]));
                }
            }
            let n = (TILE * TILE) as u32;
            fixed += usize::from(diff <= 6 * n && square * n - sum * sum >= 64 * n * n);
            changed += usize::from(diff >= 17 * n);
        }
    }
    let tiles = WIDTH * HEIGHT / (TILE * TILE);
    fixed * 5 >= tiles && changed * 8 >= tiles
}

/// Fraction of the endpoint change already seen, and the remaining squared error relative
/// to that change. A short crossfade follows this line in pixel space. A moving or zooming
/// picture usually moves edges between pixels instead.
fn blend_fit(a: &[u8], b: &[u8], middle: &[u8], energy: f32) -> (f32, f32) {
    let (mut dot, mut norm) = (0i32, 0i32);
    for ((&a, &b), &m) in a.iter().zip(b).zip(middle) {
        let step = i32::from(m) - i32::from(a);
        dot += step * (i32::from(b) - i32::from(a));
        norm += step * step;
    }
    let total = energy * a.len() as f32;
    let phase = dot as f32 / total;
    (phase, (norm as f32 / total - phase * phase).max(0.0))
}
