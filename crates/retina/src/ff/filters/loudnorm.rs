//! `loudnorm`: EBU R128 loudness normalisation (dynamic, or linear with measured values) and
//! a true-peak limiter, with FFmpeg's JSON or summary report.
//!
//! The `R128` meter below is the libebur128 algorithm (histogram mode) by Jan Kokemüller,
//! MIT licence: K-weighting for any rate and 0.1 LU histograms (ITU-R BS.1770-4, EBU Tech
//! 3341/3342).
//!
//! The normaliser follows the published design of `loudnorm` (2016) and was
//! checked against black-box runs of `ffmpeg`.

use super::super::filter::*;
use super::super::graph::Opts;
use super::audio::{aframe, ain};
use super::f64_opt;
use anyhow::{bail, Result};
use std::sync::OnceLock;

// ------------------------------------------------------------------ libebur128 (histogram mode)

struct Hist {
    energies: [f64; 1000],
    bounds: [f64; 1001],
}

fn hist() -> &'static Hist {
    static H: OnceLock<Hist> = OnceLock::new();
    H.get_or_init(|| {
        let mut energies = [0f64; 1000];
        let mut bounds = [0f64; 1001];
        for (i, e) in energies.iter_mut().enumerate() {
            *e = 10f64.powf((i as f64 / 10.0 - 69.95 + 0.691) / 10.0);
        }
        for (i, b) in bounds.iter_mut().enumerate().skip(1) {
            *b = 10f64.powf((i as f64 / 10.0 - 70.0 + 0.691) / 10.0);
        }
        bounds[0] = 10f64.powf((-70.0 + 0.691) / 10.0);
        Hist { energies, bounds }
    })
}

fn hist_index(e: f64) -> usize {
    let b = &hist().bounds;
    let (mut lo, mut hi) = (0usize, 1000usize);
    loop {
        let mid = (lo + hi) / 2;
        if e >= b[mid] {
            lo = mid;
        } else {
            hi = mid;
        }
        if hi - lo == 1 {
            return lo;
        }
    }
}

fn to_loudness(e: f64) -> f64 {
    10.0 * e.log10() - 0.691
}

/// libebur128 state for modes I, S, LRA and sample peak.
pub struct R128 {
    ch: usize,
    /// Channel weights (0: unused; 1; 1.41 surround; 2 dual mono) and filter state slot.
    map: Vec<(f64, usize)>,
    a: [f64; 5],
    b: [f64; 5],
    v: Vec<[f64; 5]>,
    data: Vec<f64>,
    data_frames: usize,
    data_index: usize,
    needed: usize,
    in100: usize,
    st_counter: usize,
    block_hist: Vec<u64>,
    st_hist: Vec<u64>,
    pub peak: Vec<f64>,
    /// The last short-term energy computed while adding (ring index, frames added, energy).
    st_cache: Option<(usize, u64, f64)>,
    total: u64,
}

impl R128 {
    pub fn new(ch: usize, rate: u32, dual_mono: bool) -> R128 {
        let rate_f = rate as f64;
        let (mut f0, g, mut q) = (1681.974450955533f64, 3.999843853973347f64, 0.7071752369554196f64);
        let mut k = (std::f64::consts::PI * f0 / rate_f).tan();
        let vh = 10f64.powf(g / 20.0);
        let vb = vh.powf(0.4996667741545416);
        let a0 = 1.0 + k / q + k * k;
        let pb = [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0];
        let pa = [1.0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0];
        f0 = 38.13547087602444;
        q = 0.5003270373238773;
        k = (std::f64::consts::PI * f0 / rate_f).tan();
        let rb = [1.0, -2.0, 1.0];
        let ra = [1.0, 2.0 * (k * k - 1.0) / (1.0 + k / q + k * k), (1.0 - k / q + k * k) / (1.0 + k / q + k * k)];
        let b = [pb[0] * rb[0], pb[0] * rb[1] + pb[1] * rb[0], pb[0] * rb[2] + pb[1] * rb[1] + pb[2] * rb[0], pb[1] * rb[2] + pb[2] * rb[1], pb[2] * rb[2]];
        let a = [pa[0] * ra[0], pa[0] * ra[1] + pa[1] * ra[0], pa[0] * ra[2] + pa[1] * ra[1] + pa[2] * ra[0], pa[1] * ra[2] + pa[2] * ra[1], pa[2] * ra[2]];
        // Default channel map: L, R, C, LFE (unused), Ls, Rs; the filter state slot is the
        // map value (libebur128 indexes its state by it).
        let map = (0..ch)
            .map(|c| {
                if ch == 4 {
                    match c {
                        0 => (1.0, 0),
                        1 => (1.0, 1),
                        2 => (1.41, 3),
                        _ => (1.41, 4),
                    }
                } else {
                    match c {
                        0 => (if ch == 1 && dual_mono { 2.0 } else { 1.0 }, 0),
                        1 => (1.0, 1),
                        2 => (1.0, 2),
                        3 => (0.0, 0),
                        4 => (1.41, 3),
                        5 => (1.41, 4),
                        _ => (0.0, 0),
                    }
                }
            })
            .collect();
        let in100 = ((rate + 5) / 10) as usize;
        let mut frames = (rate as usize) * 3000 / 1000;
        if frames % in100 != 0 {
            frames = (frames + in100) - (frames % in100);
        }
        R128 {
            ch,
            map,
            a,
            b,
            v: vec![[0.0; 5]; 5.max(ch)],
            data: vec![0.0; frames * ch],
            data_frames: frames,
            data_index: 0,
            needed: in100 * 4,
            in100,
            st_counter: 0,
            block_hist: vec![0; 1000],
            st_hist: vec![0; 1000],
            peak: vec![0.0; ch],
            st_cache: None,
            total: 0,
        }
    }

    fn filter(&mut self, src: &[f64], frames: usize) {
        let c = self.ch;
        for ch in 0..c {
            let mut m = 0f64;
            for i in 0..frames {
                let v = src[i * c + ch];
                if v > m {
                    m = v;
                } else if -v > m {
                    m = -v;
                }
            }
            if m > self.peak[ch] {
                self.peak[ch] = m;
            }
        }
        let base = self.data_index;
        let (a, b) = (self.a, self.b);
        for ch in 0..c {
            let (w, slot) = self.map[ch];
            if w == 0.0 {
                continue;
            }
            let v = &mut self.v[slot];
            for i in 0..frames {
                v[0] = src[i * c + ch] - a[1] * v[1] - a[2] * v[2] - a[3] * v[3] - a[4] * v[4];
                self.data[base + i * c + ch] = b[0] * v[0] + b[1] * v[1] + b[2] * v[2] + b[3] * v[3] + b[4] * v[4];
                v[4] = v[3];
                v[3] = v[2];
                v[2] = v[1];
                v[1] = v[0];
            }
            for k in 1..5 {
                if v[k].abs() < f64::MIN_POSITIVE {
                    v[k] = 0.0;
                }
            }
        }
    }

    /// Per-channel sums of squares over frames `lo..hi` of the ring, each summed in order
    /// (frame-major with one accumulator per channel: the same additions as channel by channel).
    fn sums(&self, lo: usize, hi: usize, acc: &mut [f64]) {
        let c = self.ch;
        let d = &self.data[lo * c..hi * c];
        if c == 2 {
            let (mut s0, mut s1) = (acc[0], acc[1]);
            for f in d.chunks_exact(2) {
                s0 += f[0] * f[0];
                s1 += f[1] * f[1];
            }
            acc[0] = s0;
            acc[1] = s1;
        } else {
            for f in d.chunks_exact(c) {
                for (a, x) in acc.iter_mut().zip(f) {
                    *a += x * x;
                }
            }
        }
    }

    fn block_energy(&self, frames_per_block: usize) -> f64 {
        let c = self.ch;
        let idx = self.data_index / c;
        let mut acc = vec![0f64; c];
        if self.data_index < frames_per_block * c {
            self.sums(0, idx, &mut acc);
            self.sums(self.data_frames - (frames_per_block - idx), self.data_frames, &mut acc);
        } else {
            self.sums(idx - frames_per_block, idx, &mut acc);
        }
        let mut sum = 0.0;
        for ch in 0..c {
            let (w, _) = self.map[ch];
            if w == 0.0 {
                continue;
            }
            let mut cs = acc[ch];
            if w != 1.0 {
                cs *= w;
            }
            sum += cs;
        }
        sum / frames_per_block as f64
    }

    pub fn add(&mut self, src: &[f64]) {
        let c = self.ch;
        let mut frames = src.len() / c;
        self.total += frames as u64;
        let mut at = 0usize;
        while frames > 0 {
            if frames >= self.needed {
                let n = self.needed;
                self.filter(&src[at * c..], n);
                at += n;
                frames -= n;
                self.data_index += n * c;
                let e = self.block_energy(self.in100 * 4);
                if e >= hist().bounds[0] {
                    self.block_hist[hist_index(e)] += 1;
                }
                self.st_counter += n;
                if self.st_counter == self.in100 * 30 {
                    let e = self.block_energy(self.in100 * 30);
                    self.st_cache = Some((self.data_index, self.total, e));
                    if e >= hist().bounds[0] {
                        self.st_hist[hist_index(e)] += 1;
                    }
                    self.st_counter = self.in100 * 20;
                }
                self.needed = self.in100;
                if self.data_index == self.data_frames * c {
                    self.data_index = 0;
                }
            } else {
                self.filter(&src[at * c..], frames);
                self.data_index += frames * c;
                self.st_counter += frames;
                self.needed -= frames;
                frames = 0;
            }
        }
    }

    pub fn shortterm(&self) -> f64 {
        let e = match self.st_cache {
            Some((i, t, e)) if i == self.data_index && t == self.total => e,
            _ => self.block_energy(self.in100 * 30),
        };
        if e <= 0.0 {
            f64::NEG_INFINITY
        } else {
            to_loudness(e)
        }
    }

    /// Relative gate (energy), None without blocks.
    fn rel_gate(&self) -> Option<f64> {
        let h = hist();
        let (mut s, mut n) = (0.0, 0u64);
        for j in 0..1000 {
            s += self.block_hist[j] as f64 * h.energies[j];
            n += self.block_hist[j];
        }
        if n == 0 {
            None
        } else {
            Some(s / n as f64 * 0.1)
        }
    }

    pub fn relative_threshold(&self) -> f64 {
        match self.rel_gate() {
            None => -70.0,
            Some(e) => to_loudness(e),
        }
    }

    pub fn global(&self) -> f64 {
        let h = hist();
        let Some(rel) = self.rel_gate() else { return f64::NEG_INFINITY };
        let start = if rel < h.bounds[0] {
            0
        } else {
            let i = hist_index(rel);
            if rel > h.energies[i] {
                i + 1
            } else {
                i
            }
        };
        let (mut s, mut n) = (0.0, 0u64);
        for j in start..1000 {
            s += self.block_hist[j] as f64 * h.energies[j];
            n += self.block_hist[j];
        }
        if n == 0 {
            f64::NEG_INFINITY
        } else {
            to_loudness(s / n as f64)
        }
    }

    pub fn range(&self) -> f64 {
        let h = hist();
        let (mut size, mut power) = (0u64, 0.0);
        for j in 0..1000 {
            size += self.st_hist[j];
            power += self.st_hist[j] as f64 * h.energies[j];
        }
        if size == 0 {
            return 0.0;
        }
        power /= size as f64;
        let integ = 0.01 * power;
        let index = if integ < h.bounds[0] {
            0
        } else {
            let i = hist_index(integ);
            if integ > h.energies[i] {
                i + 1
            } else {
                i
            }
        };
        let size: u64 = self.st_hist[index..].iter().sum();
        if size == 0 {
            return 0.0;
        }
        let lo = ((size - 1) as f64 * 0.1 + 0.5) as u64;
        let hi = ((size - 1) as f64 * 0.95 + 0.5) as u64;
        let (mut acc, mut j) = (0u64, index);
        while acc <= lo {
            acc += self.st_hist[j];
            j += 1;
        }
        let l_en = h.energies[j - 1];
        while acc <= hi {
            acc += self.st_hist[j];
            j += 1;
        }
        let h_en = h.energies[j - 1];
        to_loudness(h_en) - to_loudness(l_en)
    }

    pub fn max_peak(&self) -> f64 {
        self.peak.iter().copied().fold(f64::NEG_INFINITY, f64::max)
    }
}

// ------------------------------------------------------------------ loudnorm

/// Working rate of the dynamic mode.
const RATE: u32 = 192_000;
/// 100 ms at the working rate: one analysis step.
const STEP: usize = 19_200;
/// The limiter's look-ahead and attack (10 ms).
const LOOKAHEAD: usize = 1_920;
/// The limiter's release (100 ms), also how far ahead it looks for the next peak while holding.
const RELEASE: usize = 19_200;
/// Samples the limiter must see beyond a position before deciding it.
const LIMITER_SPAN: usize = LOOKAHEAD + RELEASE + 12;

/// Gaussian smoothing weights over 21 steps, sigma 3.5, normalised.
fn gauss() -> [f64; 21] {
    let mut w = [0f64; 21];
    let mut sum = 0.0;
    for (i, v) in w.iter_mut().enumerate() {
        let d = i as f64 - 10.0;
        *v = (-(d * d) / (2.0 * 3.5 * 3.5)).exp();
        sum += *v;
    }
    for v in w.iter_mut() {
        *v /= sum;
    }
    w
}

fn db_to_lin(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

#[derive(Clone, Copy, PartialEq)]
enum Lim {
    Out,
    Sustain,
    Release,
}

/// The true-peak limiter on the gained signal (interleaved f64), streaming.
struct Limiter {
    ch: usize,
    ceiling: f64,
    /// Gained samples from absolute frame `base` on.
    z: Vec<f64>,
    base: usize,
    /// Next frame to output.
    pos: usize,
    state: Lim,
    gain: f64,
    peak: f64,
    /// A ramp in progress: (start frame, start gain, target gain, length, end frame).
    ramp: Option<(usize, f64, f64, usize, usize)>,
    /// Release in progress: (start frame, start gain).
    release: Option<(usize, f64)>,
    started: bool,
}

impl Limiter {
    fn new(ch: usize, tp: f64) -> Limiter {
        Limiter { ch, ceiling: db_to_lin(tp), z: vec![], base: 0, pos: 0, state: Lim::Out, gain: 1.0, peak: 0.0, ramp: None, release: None, started: false }
    }

    fn frames(&self) -> usize {
        self.base + self.z.len() / self.ch
    }

    fn at(&self, f: usize, c: usize) -> f64 {
        self.z[(f - self.base) * self.ch + c].abs()
    }

    /// The peak value at frame `p` (the largest |x| over the channels) when any channel has a
    /// local maximum above the ceiling there that none of the next 10 samples exceeds.
    fn peak_at(&self, p: usize) -> Option<f64> {
        let end = self.frames();
        if p == 0 || p >= end {
            return None;
        }
        let mut hit = false;
        let mut top = 0f64;
        for c in 0..self.ch {
            let v = self.at(p, c);
            top = top.max(v);
            if v <= self.ceiling || v < self.at(p - 1, c) || (p + 1 < end && v < self.at(p + 1, c)) {
                continue;
            }
            if (p + 2..(p + 12).min(end)).any(|q| self.at(q, c) > v) {
                continue;
            }
            hit = true;
        }
        hit.then_some(top)
    }

    /// Output frames while the look-ahead allows (all of them at the end).
    fn run(&mut self, eof: bool, out: &mut Vec<f64>) {
        let end = self.frames();
        let ch = self.ch;
        if !self.started && (end >= LOOKAHEAD || eof) {
            self.started = true;
            // The first look-ahead: if it exceeds the ceiling, scale it all down and hold.
            let n = LOOKAHEAD.min(end);
            let mut m = 0f64;
            for f in 0..n {
                for c in 0..ch {
                    m = m.max(self.at(f, c));
                }
            }
            if m > self.ceiling {
                self.gain = self.ceiling / m;
                self.peak = m;
                self.state = Lim::Sustain;
                for f in 0..n {
                    let g = self.gain;
                    self.emit(f, g, out);
                }
                self.pos = n;
            }
        }
        if !self.started {
            return;
        }
        while self.pos < end && (eof || self.pos + LIMITER_SPAN <= end) {
            let p = self.pos;
            if let Some((start, g0, t, len, stop)) = self.ramp {
                let i = p - start;
                let g = g0 + (t - g0) * i as f64 / (len.max(2) - 1) as f64;
                self.emit(p, g, out);
                self.pos += 1;
                if self.pos == stop {
                    self.ramp = None;
                    self.gain = t;
                    self.state = Lim::Sustain;
                }
                continue;
            }
            match self.state {
                Lim::Out | Lim::Release => {
                    if let Some(v) = self.peak_at(p + LOOKAHEAD) {
                        let t = self.ceiling / v;
                        if self.state == Lim::Out || t < self.gain {
                            let g0 = if self.state == Lim::Out { 1.0 } else { self.gain };
                            self.ramp = Some((p, g0, t, LOOKAHEAD, p + LOOKAHEAD));
                            self.peak = v;
                            self.release = None;
                            continue;
                        }
                    }
                    if self.state == Lim::Out {
                        self.emit(p, 1.0, out);
                    } else {
                        let (start, g0) = self.release.unwrap();
                        let i = p - start;
                        let g = g0 + (1.0 - g0) * i as f64 / (RELEASE - 1) as f64;
                        self.gain = g;
                        self.emit(p, g, out);
                        if i + 1 >= RELEASE {
                            self.state = Lim::Out;
                            self.gain = 1.0;
                            self.release = None;
                        }
                    }
                    self.pos += 1;
                }
                Lim::Sustain => {
                    // The next peak within the release length decides: a higher one is ramped
                    // to, a lower one held until; none starts the release here.
                    let next = (p + 1..(p + RELEASE + 1).min(end)).find_map(|q| self.peak_at(q).map(|v| (q, v)));
                    match next {
                        None => {
                            self.state = Lim::Release;
                            self.release = Some((p, self.gain));
                        }
                        Some((q, v)) if v > self.peak => {
                            let t = self.ceiling / v;
                            self.ramp = Some((p, self.gain, t, q - p, q));
                            self.peak = v;
                        }
                        Some((q, _)) => {
                            for f in p..q {
                                let g = self.gain;
                                self.emit(f, g, out);
                            }
                            self.pos = q;
                        }
                    }
                }
            }
        }
        // Keep what the peak tests may still read (one frame back).
        let keep = self.pos.saturating_sub(1);
        if keep > self.base + 8 * STEP {
            self.z.drain(..(keep - self.base) * ch);
            self.base = keep;
        }
    }

    fn emit(&self, f: usize, g: f64, out: &mut Vec<f64>) {
        let i = (f - self.base) * self.ch;
        out.extend(self.z[i..i + self.ch].iter().map(|v| v * g));
    }
}

struct LoudNorm {
    target_i: f64,
    target_lra: f64,
    target_tp: f64,
    measured_i: f64,
    measured_thresh: f64,
    offset: f64,
    dual_mono: bool,
    print: u8,
    linear: bool,
    /// The constant gain of the linear mode (or of a short input).
    linear_gain: f64,
    ch: usize,
    out_rate: u32,
    in_tb: Q,
    upsample: Option<super::swr::Resampler>,
    r128_in: Option<R128>,
    r128_out: Option<R128>,
    // Dynamic mode.
    /// Input at the working rate (interleaved) from absolute frame `xbase` on.
    x: Vec<f64>,
    xbase: usize,
    /// Frames received at the working rate, and frames the analysis steps have read.
    total: usize,
    read: usize,
    /// Analysis steps done after the first 3 s.
    steps: usize,
    started: bool,
    ring: [f64; 30],
    raw_prev: f64,
    s_prev: f64,
    below: bool,
    /// Gain segments: (first frame, end frame, gain at the first frame, gain one step later).
    segs: Vec<(usize, usize, f64, f64)>,
    /// Frames the steps have output so far, and frames gained for the limiter.
    out_end: usize,
    gained: usize,
    limiter: Option<Limiter>,
    weights: [f64; 21],
    first_pts: Option<i64>,
    emitted: i64,
    finished: bool,
}

impl LoudNorm {
    fn smoothed(&self, k: usize) -> f64 {
        let st = k % 30;
        let mut s = 0.0;
        for (q, w) in self.weights.iter().enumerate() {
            s += w * self.ring[(st + q) % 30];
        }
        s
    }

    fn frames_x(&self) -> usize {
        self.xbase + self.x.len() / self.ch
    }

    /// Gain frames `gained..upto` with the segments (or `flush` from `out_end` on) and hand
    /// them to the limiter.
    fn gain_until(&mut self, upto: usize, flush: Option<f64>) {
        let ch = self.ch;
        let off = db_to_lin(self.offset);
        let lim = self.limiter.as_mut().unwrap();
        let mut si = 0;
        for f in self.gained..upto {
            let g = match flush {
                Some(g) if f >= self.out_end => g,
                _ => {
                    while si + 1 < self.segs.len() && f >= self.segs[si].1 {
                        si += 1;
                    }
                    let (a, _, g0, g1) = self.segs[si];
                    g0 + (g1 - g0) * (f - a) as f64 / STEP as f64
                }
            };
            let i = (f - self.xbase) * ch;
            for c in 0..ch {
                lim.z.push(self.x[i + c] * g * off);
            }
        }
        self.gained = upto;
        // Drop gained input and spent segments.
        let keep = self.gained.min(self.read);
        if keep > self.xbase + 4 * STEP {
            self.x.drain(..(keep - self.xbase) * ch);
            self.xbase = keep;
        }
        while self.segs.len() > 2 && self.segs[1].0 <= self.gained {
            self.segs.remove(0);
        }
    }

    /// The first 3 s: the starting gain fills the history.
    fn first_step(&mut self) {
        let n = 30 * STEP;
        let ch = self.ch;
        let r = self.r128_in.as_mut().unwrap();
        r.add(&self.x[..n * ch]);
        let s = r.shortterm();
        let offset = if s <= -70.0 {
            0.0
        } else if s < self.measured_thresh {
            self.below = true;
            self.target_i - self.measured_i
        } else {
            self.target_i - s
        };
        let g = db_to_lin(offset);
        self.ring = [g; 30];
        self.raw_prev = g;
        self.s_prev = g;
        self.segs = vec![(0, STEP + LOOKAHEAD, g, g)];
        self.read = n;
        self.out_end = STEP;
        self.started = true;
    }

    /// One analysis step over the next `m` frames (100 ms, or the last part).
    fn step(&mut self, m: usize) {
        let ch = self.ch;
        let k = 30 + self.steps;
        let (s, global, gate) = {
            let a = (self.read - self.xbase) * ch;
            let r = self.r128_in.as_mut().unwrap();
            r.add(&self.x[a..a + m * ch]);
            (r.shortterm(), r.global(), r.relative_threshold())
        };
        self.read += m;
        let mut raw = self.raw_prev;
        if self.below {
            if s > self.measured_thresh {
                raw *= 1.0058;
            }
            let out_s = self.r128_out.as_ref().map_or(f64::NEG_INFINITY, |o| o.shortterm());
            if out_s >= self.target_i {
                self.below = false;
            }
        }
        if !(s < gate || s <= -70.0 || self.below) {
            let env = (s - global).clamp(-self.target_lra / 2.0, self.target_lra / 2.0);
            raw = db_to_lin(env + self.target_i - s);
        }
        let sm = self.smoothed(k);
        self.ring[k % 30] = raw;
        self.raw_prev = raw;
        let start = self.out_end + LOOKAHEAD;
        self.segs.push((start, start + STEP, self.s_prev, sm));
        self.s_prev = sm;
        self.out_end += m;
        self.steps += 1;
    }

    fn deliver(&mut self, data: Vec<f64>, ctx: &mut Ctx) {
        if data.is_empty() {
            return;
        }
        if let Some(r) = self.r128_out.as_mut() {
            r.add(&data);
        }
        let frames = (data.len() / self.ch) as i64;
        let start = rescale(self.first_pts.unwrap_or(0), self.in_tb, Q::new(1, self.out_rate as i64));
        let pts = start + self.emitted;
        self.emitted += frames;
        let data: Vec<f32> = data.iter().map(|&v| v as f32).collect();
        ctx.emit(0, Frame::A(AFrame { pts, data, channels: self.ch, meta: vec![] }));
    }

    /// Dynamic mode: run the steps the input allows, gain and limit what is final.
    fn run(&mut self, eof: bool, ctx: &mut Ctx) {
        if self.finished {
            return;
        }
        if !self.started {
            if self.total < 30 * STEP {
                if eof {
                    self.short_input(ctx);
                }
                return;
            }
            self.first_step();
        }
        while self.frames_x() - self.read >= STEP {
            self.step(STEP);
            let upto = self.out_end;
            self.gain_until(upto, None);
        }
        let mut out = vec![];
        if eof {
            let rest = self.frames_x() - self.read;
            if rest > 0 {
                self.step(rest);
            }
            let upto = self.out_end;
            self.gain_until(upto, None);
            // FFmpeg measures the frames the end flushes a second time (measured: the input
            // statistics of the report include them twice).
            let (a, b) = ((self.out_end - self.xbase) * self.ch, (self.frames_x() - self.xbase) * self.ch);
            if b > a {
                self.r128_in.as_mut().unwrap().add(&self.x[a..b]);
            }
            let flush = self.smoothed(30 + self.steps);
            let total = self.frames_x();
            self.gain_until(total, Some(flush));
            self.limiter.as_mut().unwrap().run(true, &mut out);
            self.finished = true;
        } else {
            self.limiter.as_mut().unwrap().run(false, &mut out);
        }
        self.deliver(out, ctx);
    }

    /// An input shorter than 3 s: one gain to the target (or to the true-peak ceiling).
    fn short_input(&mut self, ctx: &mut Ctx) {
        let ch = self.ch;
        let r = self.r128_in.as_mut().unwrap();
        let n = self.x.len() / ch;
        r.add(&self.x[..n * ch]);
        let global = r.global();
        let peak = r.max_peak();
        let mut g = db_to_lin(self.target_i - global);
        let ceiling = db_to_lin(self.target_tp);
        if peak * g > ceiling {
            g = ceiling / peak;
        }
        self.linear = true;
        self.linear_gain = g;
        let data: Vec<f64> = self.x.iter().map(|v| v * g).collect();
        self.x.clear();
        self.finished = true;
        self.deliver(data, ctx);
    }

    fn report(&self, ctx: &mut Ctx) {
        let (Some(i), Some(o)) = (self.r128_in.as_ref(), self.r128_out.as_ref()) else { return };
        let tp = |r: &R128| 20.0 * r.max_peak().log10();
        let (ii, itp, ilra, ith) = (i.global(), tp(i), i.range(), i.relative_threshold());
        let (oi, otp, olra, oth) = (o.global(), tp(o), o.range(), o.relative_threshold());
        let kind = if self.linear { "linear" } else { "dynamic" };
        let target_offset = self.target_i - oi;
        match self.print {
            1 => ctx.info(&format!(
                "\n{{\n\t\"input_i\" : \"{ii:.2}\",\n\t\"input_tp\" : \"{itp:+.2}\",\n\t\"input_lra\" : \"{ilra:.2}\",\n\t\"input_thresh\" : \"{ith:.2}\",\n\t\"output_i\" : \"{oi:.2}\",\n\t\"output_tp\" : \"{otp:+.2}\",\n\t\"output_lra\" : \"{olra:.2}\",\n\t\"output_thresh\" : \"{oth:.2}\",\n\t\"normalization_type\" : \"{kind}\",\n\t\"target_offset\" : \"{target_offset:.2}\"\n}}"
            )),
            2 => ctx.info(&format!(
                "\nInput Integrated:   {ii:6.1} LUFS\nInput True Peak:    {itp:6.1} dBTP\nInput LRA:          {ilra:6.1} LU\nInput Threshold:    {ith:6.1} LUFS\n\nOutput Integrated:  {oi:6.1} LUFS\nOutput True Peak:   {otp:6.1} dBTP\nOutput LRA:         {olra:6.1} LU\nOutput Threshold:   {oth:6.1} LUFS\n\nNormalization Type:   {}\nTarget Offset:      {target_offset:+6.1} LU",
                if self.linear { "Linear" } else { "Dynamic" }
            )),
            _ => {}
        }
    }
}

impl Filter for LoudNorm {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "loudnorm")?;
        self.ch = a.channels.max(1);
        self.out_rate = if self.linear { a.rate } else { RATE };
        if !self.linear && a.rate != RATE {
            self.upsample = Some(super::swr::Resampler::new(a.rate, RATE, self.ch, super::swr::Tuning::default())?);
        }
        self.r128_in = Some(R128::new(self.ch, self.out_rate, self.dual_mono));
        self.r128_out = Some(R128::new(self.ch, self.out_rate, self.dual_mono));
        self.limiter = Some(Limiter::new(self.ch, self.target_tp));
        self.in_tb = a.tb;
        Ok(vec![PadInfo::A(AInfo { rate: self.out_rate, channels: self.ch, tb: Q::new(1, self.out_rate as i64), fmt: SampleFmt::Dbl })])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let a = aframe(f, "loudnorm")?;
        if self.first_pts.is_none() {
            self.first_pts = Some(a.pts);
        }
        if self.linear {
            let data: Vec<f64> = a.data.iter().map(|&v| v as f64).collect();
            self.r128_in.as_mut().unwrap().add(&data);
            let g = self.linear_gain;
            let out: Vec<f64> = data.iter().map(|v| v * g).collect();
            self.deliver(out, ctx);
            return Ok(());
        }
        let mut up = vec![];
        match self.upsample.as_mut() {
            Some(rs) => rs.push(&a.data, &mut up),
            None => up.extend_from_slice(&a.data),
        }
        self.total += up.len() / self.ch;
        self.x.extend(up.iter().map(|&v| v as f64));
        self.run(false, ctx);
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        if self.linear {
            return Ok(());
        }
        if let Some(rs) = self.upsample.as_mut() {
            let mut up = vec![];
            rs.flush(&mut up);
            self.total += up.len() / self.ch;
            self.x.extend(up.iter().map(|&v| v as f64));
        }
        self.run(true, ctx);
        Ok(())
    }
    fn finish(&mut self, ctx: &mut Ctx) -> Result<()> {
        self.report(ctx);
        Ok(())
    }
}

pub fn make_loudnorm(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let print = match o.get("print_format").unwrap_or("none") {
        "none" | "0" => 0,
        "json" | "1" => 1,
        "summary" | "2" => 2,
        v => bail!("loudnorm: invalid print_format '{v}' (none, json, summary)"),
    };
    let opt = |keys: &[&str], default: f64, lo: f64, hi: f64| -> Result<f64> {
        let v = f64_opt(o, keys, default)?;
        if !(lo..=hi).contains(&v) {
            bail!("loudnorm: {} {v} is out of range [{lo}, {hi}]", keys[0]);
        }
        Ok(v)
    };
    let target_i = opt(&["I", "i"], -24.0, -70.0, -5.0)?;
    let target_lra = opt(&["LRA", "lra"], 7.0, 1.0, 50.0)?;
    let target_tp = opt(&["TP", "tp"], -2.0, -9.0, 0.0)?;
    let measured_i = opt(&["measured_I", "measured_i"], 0.0, -99.0, 0.0)?;
    let measured_lra = opt(&["measured_LRA", "measured_lra"], 0.0, 0.0, 99.0)?;
    let measured_tp = opt(&["measured_TP", "measured_tp"], 99.0, -99.0, 99.0)?;
    let measured_thresh = opt(&["measured_thresh"], -70.0, -99.0, 0.0)?;
    let offset = opt(&["offset"], 0.0, -99.0, 99.0)?;
    // Linear when asked for, measured values were given, and one gain keeps the true peak
    // and the loudness range within the targets.
    let gain_db = target_i - measured_i;
    let linear = super::bool_opt(o, &["linear"], true)?
        && measured_tp != 99.0
        && measured_thresh != -70.0
        && measured_lra != 0.0
        && measured_i != 0.0
        && measured_tp + gain_db <= target_tp
        && measured_lra <= target_lra;
    Ok(Box::new(LoudNorm {
        target_i,
        target_lra,
        target_tp,
        measured_i,
        measured_thresh,
        offset,
        dual_mono: super::bool_opt(o, &["dual_mono"], false)?,
        print,
        linear,
        linear_gain: db_to_lin(gain_db),
        ch: 1,
        out_rate: RATE,
        in_tb: Q::new(1, 1),
        upsample: None,
        r128_in: None,
        r128_out: None,
        x: vec![],
        xbase: 0,
        total: 0,
        read: 0,
        steps: 0,
        started: false,
        ring: [1.0; 30],
        raw_prev: 1.0,
        s_prev: 1.0,
        below: false,
        segs: vec![],
        out_end: 0,
        gained: 0,
        limiter: None,
        weights: gauss(),
        first_pts: None,
        emitted: 0,
        finished: false,
    }))
}
