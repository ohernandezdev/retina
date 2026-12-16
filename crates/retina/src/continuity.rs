//! Short, localized picture changes with matching background detail on both sides.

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
    score: f32,
}

pub(crate) struct Detector {
    width: usize,
    height: usize,
    frames: VecDeque<Frame>,
    next: usize,
    changes: Vec<Change>,
}

impl Detector {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, frames: VecDeque::new(), next: 1, changes: Vec::new() }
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
            if let Some(change) = self.detect(self.next) {
                match self.changes.last_mut() {
                    Some(previous) if change.start <= previous.end => {
                        if (change.abrupt, change.score) > (previous.abrupt, previous.score) {
                            *previous = change;
                        }
                    }
                    _ => self.changes.push(change),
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

    pub fn finish(self) -> Vec<Change> {
        self.changes
    }

    fn at(&self, time: f64) -> usize {
        let i = self.frames.partition_point(|f| f.time < time);
        match (i.checked_sub(1).and_then(|j| self.frames.get(j)), self.frames.get(i)) {
            (Some(a), Some(b)) if (time - a.time) < (b.time - time) => i - 1,
            (_, Some(_)) => i,
            _ => self.frames.len() - 1,
        }
    }

    fn detect(&self, end: usize) -> Option<Change> {
        let b = &self.frames[end];
        let after = &self.frames[self.at(b.time + CONTEXT_S)];
        let mut best: Option<Change> = None;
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
            let change = Change { start: if abrupt { b.index } else { a.index + 1 }, end: b.index, abrupt, score };
            if abrupt {
                return Some(change);
            }
            if best.is_none_or(|old| score > old.score) {
                best = Some(change);
            }
        }
        best
    }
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
