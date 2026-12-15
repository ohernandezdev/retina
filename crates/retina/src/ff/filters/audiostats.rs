//! astats: per-channel and overall time-domain statistics, printed in FFmpeg's log layout and,
//! with metadata=1, attached to every frame as `lavfi.astats.*`.
//!
//! Black-box runs of `ffmpeg` established the details not in its user documentation:
//! the log and metadata layouts and number formats, which values are in the sample format's own
//! units, the normalisation of 16-bit samples by 32767, the run rule of the flat factor, the
//! zero-crossing rule, the four bit-depth figures, how the overall figures combine the
//! channels, and the noise floor's window, including how it drops its older maxima when the
//! front one leaves the window while one other is queued.

use super::super::filter::*;
use super::super::graph::Opts;
use super::audio::{aframe, ain};
use super::{bool_opt, f64_opt, int_opt};
use anyhow::{bail, Result};
use std::collections::VecDeque;

/// The measures, in the documented flag names. The bit order is the order the figures are
/// printed in.
const MEASURES: [&str; 26] = [
    "DC_offset",
    "Min_level",
    "Max_level",
    "Min_difference",
    "Max_difference",
    "Mean_difference",
    "RMS_difference",
    "Peak_level",
    "RMS_level",
    "RMS_peak",
    "RMS_trough",
    "Crest_factor",
    "Flat_factor",
    "Peak_count",
    "Abs_Peak_count",
    "Noise_floor",
    "Noise_floor_count",
    "Entropy",
    "Bit_depth",
    "Dynamic_range",
    "Zero_crossings",
    "Zero_crossings_rate",
    "Number_of_NaNs",
    "Number_of_Infs",
    "Number_of_denormals",
    "Number_of_samples",
];

#[cfg(test)]
fn bit(name: &str) -> u32 {
    1 << MEASURES.iter().position(|m| *m == name).unwrap()
}

const ALL: u32 = (1 << MEASURES.len()) - 1;
const M_DC_OFFSET: u32 = 1 << 0;
const M_MIN_LEVEL: u32 = 1 << 1;
const M_MAX_LEVEL: u32 = 1 << 2;
const M_MIN_DIFFERENCE: u32 = 1 << 3;
const M_MAX_DIFFERENCE: u32 = 1 << 4;
const M_MEAN_DIFFERENCE: u32 = 1 << 5;
const M_RMS_DIFFERENCE: u32 = 1 << 6;
const M_PEAK_LEVEL: u32 = 1 << 7;
const M_RMS_LEVEL: u32 = 1 << 8;
const M_RMS_PEAK: u32 = 1 << 9;
const M_RMS_TROUGH: u32 = 1 << 10;
const M_CREST_FACTOR: u32 = 1 << 11;
const M_FLAT_FACTOR: u32 = 1 << 12;
const M_PEAK_COUNT: u32 = 1 << 13;
const M_ABS_PEAK_COUNT: u32 = 1 << 14;
const M_NOISE_FLOOR: u32 = 1 << 15;
const M_NOISE_FLOOR_COUNT: u32 = 1 << 16;
const M_ENTROPY: u32 = 1 << 17;
const M_BIT_DEPTH: u32 = 1 << 18;
const M_DYNAMIC_RANGE: u32 = 1 << 19;
const M_ZERO_CROSSINGS: u32 = 1 << 20;
const M_ZERO_CROSSINGS_RATE: u32 = 1 << 21;
const M_NUMBER_OF_NANS: u32 = 1 << 22;
const M_NUMBER_OF_INFS: u32 = 1 << 23;
const M_NUMBER_OF_DENORMALS: u32 = 1 << 24;
const M_NUMBER_OF_SAMPLES: u32 = 1 << 25;

/// A flags option: `all`, `none`, or names joined by `+` (a leading `-` removes one).
fn parse_measures(v: &str) -> Result<u32> {
    let mut set = 0u32;
    let mut rest = v.trim();
    while !rest.is_empty() {
        let (sign, body) = match rest.as_bytes()[0] {
            b'+' => (1, &rest[1..]),
            b'-' => (-1, &rest[1..]),
            _ => (1, rest),
        };
        let end = body.find(['+', '-', '|']).unwrap_or(body.len());
        let name = &body[..end];
        rest = body[end..].trim_start_matches('|');
        let f = match name {
            "all" => ALL,
            "none" => 0,
            "" => continue,
            n => match MEASURES.iter().position(|m| *m == n) {
                Some(i) => 1 << i,
                None => bail!("astats: unknown measure '{n}'"),
            },
        };
        if sign > 0 {
            if name == "none" {
                set = 0;
            }
            set |= f;
        } else {
            set &= !f;
        }
    }
    Ok(set)
}

/// C's `%f`: six decimals; nan and inf spelled as C spells them.
fn cf(x: f64) -> String {
    if x.is_nan() {
        if x.is_sign_negative() {
            "-nan".into()
        } else {
            "nan".into()
        }
    } else if x.is_infinite() {
        if x > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        }
    } else {
        format!("{x:.6}")
    }
}

/// How the pad's samples are read: the format's own scale (`d`), the normalised value (`x`) and
/// the width of the integers the bit masks are taken of.
#[derive(Clone, Copy)]
struct Scale {
    float: bool,
    /// Frames hold samples in -1..1; `d = sample * to_d` (integer formats round).
    to_d: f64,
    /// `x = d / full` (full scale: 32767 for 16-bit, 2147483647 for 32-bit, 1 for float).
    full: f64,
    /// Bits of the integers the masks are made of; for float formats the sample is scaled
    /// by 2^(bits-1) and rounded.
    bits: u32,
}

impl Scale {
    fn of(fmt: SampleFmt) -> Scale {
        match fmt {
            SampleFmt::U8 | SampleFmt::S16 => Scale { float: false, to_d: 32768.0, full: 32767.0, bits: 16 },
            SampleFmt::S32 => Scale { float: false, to_d: 2147483648.0, full: 2147483647.0, bits: 32 },
            SampleFmt::Flt => Scale { float: true, to_d: 1.0, full: 1.0, bits: 32 },
            SampleFmt::Dbl => Scale { float: true, to_d: 1.0, full: 1.0, bits: 64 },
        }
    }
    fn d(&self, s: f32) -> f64 {
        if self.float {
            s as f64
        } else {
            super::rint(s as f64 * self.to_d)
        }
    }
    /// The integer the bit masks see. A float sample is scaled by 2^(bits-1) and rounded to a
    /// 64-bit integer, without clamping; out of range (and NaN) gives i64::MIN, as the x86
    /// conversion does. Only the low `bits` bits are kept.
    fn int(&self, d: f64) -> i64 {
        if self.float {
            let v = super::rint(d * 2f64.powi(self.bits as i32 - 1));
            if v.is_nan() || v.abs() >= 9.223_372_036_854_776e18 {
                i64::MIN
            } else {
                v as i64
            }
        } else {
            d as i64
        }
    }
    fn mask(&self) -> u64 {
        if self.bits == 64 {
            u64::MAX
        } else {
            (1u64 << self.bits) - 1
        }
    }
}

/// The noise floor: the smallest, over time, of the largest |x| in the last `tc` samples.
#[derive(Clone, Default)]
struct Floor {
    /// The last tc values of |x| (a ring: what leaves the window), and the candidate maxima.
    recent: Vec<f64>,
    at: usize,
    queue: VecDeque<f64>,
    seen: u64,
    /// -1 until the window first fills.
    floor: f64,
    count: u64,
}

impl Floor {
    fn new() -> Floor {
        Floor { floor: -1.0, ..Default::default() }
    }

    fn push(&mut self, a: f64, tc: usize) {
        if self.recent.len() < tc {
            self.recent.push(a);
        } else {
            let out = std::mem::replace(&mut self.recent[self.at], a);
            self.at = if self.at + 1 == tc { 0 } else { self.at + 1 };
            if self.queue.front() == Some(&out) {
                self.queue.pop_front();
                // When exactly one candidate stays behind, FFmpeg's window drops it as well.
                if self.queue.len() == 1 {
                    self.queue.clear();
                }
            }
        }
        while self.queue.back().is_some_and(|&b| b <= a) {
            self.queue.pop_back();
        }
        self.queue.push_back(a);
        self.seen += 1;
        if self.seen >= tc as u64 {
            let m = self.queue[0];
            if self.floor < 0.0 || m < self.floor {
                self.floor = m;
                self.count = 1;
            } else if m == self.floor {
                self.count += 1;
            }
        }
    }
}

/// One extreme (the minimum or the maximum) with its count and runs.
#[derive(Clone, Copy, Default)]
struct Extreme {
    v: f64,
    count: u64,
    /// The length of the run at the extreme still going on, and Σ length² of finished runs.
    run: u64,
    runs: f64,
}

impl Extreme {
    /// `beyond(d, v)`: d is a new extreme.
    fn update(&mut self, d: f64, first: bool, beyond: bool) {
        if first || beyond {
            self.v = d;
            self.count = 1;
            self.run = 1;
            self.runs = 0.0;
        } else if d == self.v {
            self.count += 1;
            self.run += 1;
        } else if self.run > 0 {
            self.runs += (self.run * self.run) as f64;
            self.run = 0;
        }
    }
}

const HIST: usize = 8192;

#[derive(Clone)]
struct Chan {
    n: u64,
    sum: f64,
    sum2: f64,
    lo: Extreme,
    hi: Extreme,
    prev: f64,
    diff_lo: f64,
    diff_hi: f64,
    diff_sum: f64,
    diff_sum2: f64,
    abs_peak: f64,
    abs_count: u64,
    ms: f64,
    /// Start below and above any mean square: a stream that ends just as its first window
    /// fills reports them (-nan and 3082.547156 dB, as FFmpeg does).
    rms_peak: f64,
    rms_trough: f64,
    floor: Floor,
    hist: Vec<u64>,
    or_abs: u64,
    or: u64,
    and: u64,
    or_diff: u64,
    prev_int: i64,
    smallest: f64,
    crossings: u64,
    positive: bool,
    nans: u64,
    infs: u64,
    denormals: u64,
}

impl Chan {
    fn new(mask: u64) -> Chan {
        Chan {
            n: 0,
            sum: 0.0,
            sum2: 0.0,
            lo: Extreme::default(),
            hi: Extreme::default(),
            prev: 0.0,
            diff_lo: f64::MAX,
            diff_hi: 0.0,
            diff_sum: 0.0,
            diff_sum2: 0.0,
            abs_peak: 0.0,
            abs_count: 0,
            ms: 0.0,
            rms_peak: -1.0,
            rms_trough: f64::MAX,
            floor: Floor::new(),
            hist: vec![0; HIST],
            or_abs: 0,
            or: 0,
            and: mask,
            or_diff: 0,
            prev_int: 0,
            smallest: f64::INFINITY,
            crossings: 0,
            positive: false,
            nans: 0,
            infs: 0,
            denormals: 0,
        }
    }

    /// Adds a sample; returns the integer its bit masks saw.
    fn add(&mut self, s: f32, sc: &Scale, tc: usize, mu: f64) -> i64 {
        let d = sc.d(s);
        let x = d / sc.full;
        let first = self.n == 0;
        self.sum += x;
        self.sum2 += x * x;
        self.lo.update(d, first, d < self.lo.v);
        self.hi.update(d, first, d > self.hi.v);
        if !first {
            let diff = (d - self.prev).abs();
            if diff < self.diff_lo {
                self.diff_lo = diff;
            }
            if diff > self.diff_hi {
                self.diff_hi = diff;
            }
            self.diff_sum += diff;
            self.diff_sum2 += diff * diff;
        }
        self.prev = d;
        let a = d.abs();
        if first || a > self.abs_peak {
            self.abs_peak = a;
            self.abs_count = 1;
        } else if a == self.abs_peak {
            self.abs_count += 1;
        }
        // The windowed mean square counts from sample tc on.
        self.ms = self.ms * mu + (1.0 - mu) * x * x;
        if self.n >= tc as u64 {
            if self.ms > self.rms_peak {
                self.rms_peak = self.ms;
            }
            if self.ms < self.rms_trough {
                self.rms_trough = self.ms;
            }
        }
        self.floor.push(x.abs(), tc);
        let b = if x.is_nan() { 0 } else { super::rint(x.abs() * (HIST - 1) as f64).min((HIST - 1) as f64) as usize };
        self.hist[b] += 1;
        let mask = sc.mask();
        let v = sc.int(d);
        self.or_abs |= v.unsigned_abs() & mask;
        self.or |= v as u64 & mask;
        self.and &= v as u64 & mask;
        if !first {
            self.or_diff |= v.wrapping_sub(self.prev_int) as u64 & mask;
        }
        self.prev_int = v;
        if a != 0.0 && a < self.smallest {
            self.smallest = a;
        }
        if x != 0.0 {
            let pos = x > 0.0;
            if pos != self.positive {
                self.crossings += 1;
            }
            self.positive = pos;
        }
        if sc.float {
            if s.is_nan() {
                self.nans += 1;
            } else if s.is_infinite() {
                self.infs += 1;
            } else if s.is_subnormal() {
                self.denormals += 1;
            }
        }
        self.n += 1;
        v
    }

    fn peak(&self) -> f64 {
        self.lo.v.abs().max(self.hi.v.abs())
    }
    fn mean_square(&self) -> f64 {
        self.sum2 / self.n as f64
    }
    /// The windowed peak and trough; before the first window is full, the mean square so far.
    fn rms_extremes(&self, tc: usize) -> (f64, f64) {
        if self.n < tc as u64 {
            let m = self.mean_square();
            (m, m)
        } else {
            (self.rms_peak, self.rms_trough)
        }
    }

    /// Reporting before the first window is full also makes the mean square so far the
    /// starting peak and trough (what FFmpeg's metadata shows).
    fn settle_rms(&mut self, tc: usize) {
        if self.n < tc as u64 && self.n > 0 {
            let m = self.mean_square();
            self.rms_peak = m;
            self.rms_trough = m;
        }
    }
    fn peak_count(&self) -> u64 {
        self.lo.count + self.hi.count
    }
    fn runs(&self) -> f64 {
        self.lo.runs + self.hi.runs
    }
    fn entropy(&self) -> f64 {
        let n = self.n as f64;
        let mut sum = 0.0;
        for &c in &self.hist {
            let p = c as f64 / n;
            if p > 1e-8 {
                sum += p * p.log2();
            }
        }
        -sum / (HIST as f64).log2()
    }
}

/// The four bit-depth figures: bits used by |x|, by x, by the steps between samples, and the
/// bits that change at all.
fn depth(bits: u32, or_abs: u64, or: u64, changing: u64, or_diff: u64) -> [u32; 4] {
    let steps = if or_diff == 0 { 0 } else { bits - or_diff.trailing_zeros().min(bits) };
    [or_abs.count_ones(), or.count_ones(), steps, changing.count_ones()]
}

fn db(x: f64) -> f64 {
    20.0 * x.log10()
}
/// The level of a mean square, through its square root (the sign of a NaN follows sqrt's).
fn db_power(p: f64) -> f64 {
    db(p.sqrt())
}

struct AStats {
    tc: usize,
    mu: f64,
    metadata: bool,
    reset: u64,
    per: u32,
    overall: u32,
    length: f64,
    sc: Scale,
    ch: Vec<Chan>,
    /// The overall step mask runs over the interleaved samples.
    all_or_diff: u64,
    all_prev: Option<i64>,
    frames: u64,
}

/// Overall figures of the channels.
struct Overall {
    dc: f64,
    lo: f64,
    hi: f64,
    diff_lo: f64,
    diff_hi: f64,
    diff_mean: f64,
    diff_rms: f64,
    peak: f64,
    rms: f64,
    rms_peak: f64,
    rms_trough: f64,
    /// The smallest windowed mean square itself (the log leaves the trough out when it is 1).
    trough_ms: f64,
    flat: f64,
    peak_count: f64,
    abs_count: f64,
    floor: f64,
    floor_count: f64,
    entropy: f64,
    depth: [u32; 4],
    samples: u64,
    nans: f64,
    infs: f64,
    denormals: f64,
}

/// fmax/fmin: a NaN loses to a number.
fn fmax(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        b
    } else if b.is_nan() {
        a
    } else {
        a.max(b)
    }
}
fn fmin(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        b
    } else if b.is_nan() {
        a
    } else {
        a.min(b)
    }
}

impl AStats {
    fn reset_stats(&mut self) {
        let mask = self.sc.mask();
        for c in self.ch.iter_mut() {
            // The zero-crossing detector remembers the last sign across a reset.
            let positive = c.positive;
            *c = Chan::new(mask);
            c.positive = positive;
        }
        self.all_or_diff = 0;
        self.all_prev = None;
    }

    fn dc(c: &Chan) -> f64 {
        c.sum / c.n as f64
    }

    fn overall(&self) -> Overall {
        let k = self.ch.len() as f64;
        let mut o = Overall {
            dc: 0.0,
            lo: f64::INFINITY,
            hi: f64::NEG_INFINITY,
            diff_lo: f64::INFINITY,
            diff_hi: f64::NEG_INFINITY,
            diff_mean: 0.0,
            diff_rms: 0.0,
            peak: 0.0,
            rms: 0.0,
            rms_peak: f64::NAN,
            rms_trough: f64::NAN,
            trough_ms: f64::NAN,
            flat: 0.0,
            peak_count: 0.0,
            abs_count: 0.0,
            floor: f64::NAN,
            floor_count: 0.0,
            entropy: 0.0,
            depth: [0; 4],
            samples: self.ch.first().map_or(0, |c| c.n),
            nans: 0.0,
            infs: 0.0,
            denormals: 0.0,
        };
        let (mut sum2, mut n, mut dsum, mut dsum2, mut dn, mut runs, mut counts) = (0.0, 0u64, 0.0, 0.0, 0u64, 0.0, 0u64);
        let (mut or_abs, mut or, mut changing) = (0u64, 0u64, 0u64);
        let mut peak = f64::NEG_INFINITY;
        for (i, c) in self.ch.iter().enumerate() {
            let dc = Self::dc(c);
            if i == 0 || dc.abs() > o.dc.abs() {
                o.dc = dc;
            }
            o.lo = o.lo.min(c.lo.v);
            o.hi = o.hi.max(c.hi.v);
            o.diff_lo = o.diff_lo.min(c.diff_lo);
            o.diff_hi = o.diff_hi.max(c.diff_hi);
            dsum += c.diff_sum;
            dsum2 += c.diff_sum2;
            dn += c.n.saturating_sub(1);
            peak = peak.max(c.peak());
            sum2 += c.sum2;
            n += c.n;
            let (p, t) = c.rms_extremes(self.tc);
            o.rms_peak = fmax(o.rms_peak, db_power(p));
            o.rms_trough = fmin(o.rms_trough, db_power(t));
            o.trough_ms = fmin(o.trough_ms, t);
            runs += c.runs();
            counts += c.peak_count();
            o.peak_count += c.peak_count() as f64;
            o.abs_count += c.abs_count as f64;
            o.floor = fmax(o.floor, db(c.floor.floor));
            o.floor_count += c.floor.count as f64;
            o.entropy += c.entropy();
            or_abs |= c.or_abs;
            or |= c.or;
            changing |= c.or & !c.and;
            o.nans += c.nans as f64;
            o.infs += c.infs as f64;
            o.denormals += c.denormals as f64;
        }
        o.diff_mean = dsum / dn as f64;
        o.diff_rms = (dsum2 / dn as f64).sqrt();
        o.peak = db(peak / self.sc.full);
        o.rms = db_power(sum2 / n as f64);
        o.flat = db(runs / counts as f64);
        o.peak_count /= k;
        o.abs_count /= k;
        o.floor_count /= k;
        o.entropy /= k;
        o.nans /= k;
        o.infs /= k;
        o.denormals /= k;
        o.depth = depth(self.sc.bits, or_abs, or, changing, self.all_or_diff);
        o
    }

    /// Per-channel figures as (measure, log label, log text, metadata key, metadata value).
    fn chan_lines(&self, c: &Chan) -> Vec<(u32, &'static str, String, &'static str, String)> {
        let sc = &self.sc;
        let mut v = vec![];
        let n = c.n as f64;
        let dn = (c.n.saturating_sub(1)) as f64;
        let peak = c.peak();
        let rms = c.mean_square().sqrt();
        let (rp, rt) = c.rms_extremes(self.tc);
        let dep = depth(sc.bits, c.or_abs, c.or, c.or & !c.and, c.or_diff);
        let mut push = |m: u32, label: &'static str, text: String, key: &'static str, val: String| v.push((m, label, text, key, val));
        {
            let t = cf(Self::dc(c));
            push(M_DC_OFFSET, "DC offset", t.clone(), "DC_offset", t);
        }
        {
            let t = cf(c.lo.v);
            push(M_MIN_LEVEL, "Min level", t.clone(), "Min_level", t);
        }
        {
            let t = cf(c.hi.v);
            push(M_MAX_LEVEL, "Max level", t.clone(), "Max_level", t);
        }
        {
            let t = cf(c.diff_lo);
            push(M_MIN_DIFFERENCE, "Min difference", t.clone(), "Min_difference", t);
        }
        {
            let t = cf(c.diff_hi);
            push(M_MAX_DIFFERENCE, "Max difference", t.clone(), "Max_difference", t);
        }
        {
            let t = cf(c.diff_sum / dn);
            push(M_MEAN_DIFFERENCE, "Mean difference", t.clone(), "Mean_difference", t);
        }
        {
            let t = cf((c.diff_sum2 / dn).sqrt());
            push(M_RMS_DIFFERENCE, "RMS difference", t.clone(), "RMS_difference", t);
        }
        {
            let t = cf(db(peak / sc.full));
            push(M_PEAK_LEVEL, "Peak level dB", t.clone(), "Peak_level", t);
        }
        {
            let t = cf(db(rms));
            push(M_RMS_LEVEL, "RMS level dB", t.clone(), "RMS_level", t);
        }
        {
            let t = cf(db_power(rp));
            push(M_RMS_PEAK, "RMS peak dB", t.clone(), "RMS_peak", t);
        }
        {
            let t = cf(db_power(rt));
            push(M_RMS_TROUGH, "RMS through dB", t.clone(), "RMS_trough", t);
        }
        // The metadata's crest factor divides the peak in the format's units by the RMS level.
        let (crest, crest_meta) = if rms != 0.0 { (peak / sc.full / rms, peak / rms) } else { (1.0, 1.0) };
        push(M_CREST_FACTOR, "Crest factor", cf(crest), "Crest_factor", cf(crest_meta));
        let flat = cf(db(c.runs() / c.peak_count() as f64));
        push(M_FLAT_FACTOR, "Flat factor", flat.clone(), "Flat_factor", flat);
        push(M_PEAK_COUNT, "Peak count", c.peak_count().to_string(), "Peak_count", cf(c.peak_count() as f64));
        // In the metadata, the absolute peak count is written under the Peak_count key.
        push(M_ABS_PEAK_COUNT, "Abs Peak count", c.abs_count.to_string(), "Peak_count", cf(c.abs_count as f64));
        {
            let t = cf(db(c.floor.floor));
            push(M_NOISE_FLOOR, "Noise floor dB", t.clone(), "Noise_floor", t);
        }
        push(M_NOISE_FLOOR_COUNT, "Noise floor count", c.floor.count.to_string(), "Noise_floor_count", cf(c.floor.count as f64));
        {
            let t = cf(c.entropy());
            push(M_ENTROPY, "Entropy", t.clone(), "Entropy", t);
        }
        push(M_BIT_DEPTH, "Bit depth", format!("{}/{}/{}/{}", dep[0], dep[1], dep[2], dep[3]), "Bit_depth", String::new());
        let dr = db(2.0 * peak / c.smallest);
        {
            let t = cf(dr);
            push(M_DYNAMIC_RANGE, "Dynamic range", t.clone(), "Dynamic_range", t);
        }
        push(M_ZERO_CROSSINGS, "Zero crossings", c.crossings.to_string(), "Zero_crossings", cf(c.crossings as f64));
        {
            let t = cf(c.crossings as f64 / n);
            push(M_ZERO_CROSSINGS_RATE, "Zero crossings rate", t.clone(), "Zero_crossings_rate", t);
        }
        if sc.float {
            // FFmpeg's metadata keys for these three are spelled with spaces.
            push(M_NUMBER_OF_NANS, "Number of NaNs", c.nans.to_string(), "Number of NaNs", cf(c.nans as f64));
            push(M_NUMBER_OF_INFS, "Number of Infs", c.infs.to_string(), "Number of Infs", cf(c.infs as f64));
            push(M_NUMBER_OF_DENORMALS, "Number of denormals", c.denormals.to_string(), "Number of denormals", cf(c.denormals as f64));
        }
        v
    }

    fn overall_lines(&self, o: &Overall) -> Vec<(u32, &'static str, String, &'static str, String)> {
        let mut v = vec![];
        let mut push = |m: u32, label: &'static str, text: String, key: &'static str| v.push((m, label, text.clone(), key, text));
        push(M_DC_OFFSET, "DC offset", cf(o.dc), "DC_offset");
        push(M_MIN_LEVEL, "Min level", cf(o.lo), "Min_level");
        push(M_MAX_LEVEL, "Max level", cf(o.hi), "Max_level");
        push(M_MIN_DIFFERENCE, "Min difference", cf(o.diff_lo), "Min_difference");
        push(M_MAX_DIFFERENCE, "Max difference", cf(o.diff_hi), "Max_difference");
        push(M_MEAN_DIFFERENCE, "Mean difference", cf(o.diff_mean), "Mean_difference");
        push(M_RMS_DIFFERENCE, "RMS difference", cf(o.diff_rms), "RMS_difference");
        push(M_PEAK_LEVEL, "Peak level dB", cf(o.peak), "Peak_level");
        push(M_RMS_LEVEL, "RMS level dB", cf(o.rms), "RMS_level");
        push(M_RMS_PEAK, "RMS peak dB", cf(o.rms_peak), "RMS_peak");
        push(M_RMS_TROUGH, "RMS through dB", cf(o.rms_trough), "RMS_trough");
        push(M_FLAT_FACTOR, "Flat factor", cf(o.flat), "Flat_factor");
        push(M_PEAK_COUNT, "Peak count", cf(o.peak_count), "Peak_count");
        push(M_ABS_PEAK_COUNT, "Abs Peak count", cf(o.abs_count), "Abs_Peak_count");
        push(M_NOISE_FLOOR, "Noise floor dB", cf(o.floor), "Noise_floor");
        push(M_NOISE_FLOOR_COUNT, "Noise floor count", cf(o.floor_count), "Noise_floor_count");
        push(M_ENTROPY, "Entropy", cf(o.entropy), "Entropy");
        let d = o.depth;
        push(M_BIT_DEPTH, "Bit depth", format!("{}/{}/{}/{}", d[0], d[1], d[2], d[3]), "Bit_depth");
        v.push((M_NUMBER_OF_SAMPLES, "Number of samples", o.samples.to_string(), "Number_of_samples", cf(o.samples as f64)));
        if self.sc.float {
            // Spelled with spaces and without "Overall." in FFmpeg's metadata.
            v.push((M_NUMBER_OF_NANS, "Number of NaNs", cf(o.nans), "@Number of NaNs", cf(o.nans)));
            v.push((M_NUMBER_OF_INFS, "Number of Infs", cf(o.infs), "@Number of Infs", cf(o.infs)));
            v.push((M_NUMBER_OF_DENORMALS, "Number of denormals", cf(o.denormals), "@Number of denormals", cf(o.denormals)));
        }
        v
    }

    fn depth_meta(prefix: &str, d: [u32; 4], meta: &mut Vec<(String, String)>) {
        for (i, x) in d.iter().enumerate() {
            let key = if i == 0 { format!("{prefix}.Bit_depth") } else { format!("{prefix}.Bit_depth{}", i + 1) };
            super::meta_set(meta, key, cf(*x as f64));
        }
    }

    fn set_metadata(&self, meta: &mut Vec<(String, String)>) {
        for (i, c) in self.ch.iter().enumerate() {
            let prefix = format!("lavfi.astats.{}", i + 1);
            for (m, _, _, key, val) in self.chan_lines(c) {
                if self.per & m == 0 {
                    continue;
                }
                if key == "Bit_depth" {
                    let d = depth(self.sc.bits, c.or_abs, c.or, c.or & !c.and, c.or_diff);
                    Self::depth_meta(&prefix, d, meta);
                } else {
                    super::meta_set(meta, format!("{prefix}.{key}"), val);
                }
            }
        }
        if self.overall != 0 {
            let o = self.overall();
            for (m, _, _, key, val) in self.overall_lines(&o) {
                if self.overall & m == 0 {
                    continue;
                }
                if key == "Bit_depth" {
                    Self::depth_meta("lavfi.astats.Overall", o.depth, meta);
                } else if let Some(k) = key.strip_prefix('@') {
                    super::meta_set(meta, format!("lavfi.astats.{k}"), val);
                } else {
                    super::meta_set(meta, format!("lavfi.astats.Overall.{key}"), val);
                }
            }
        }
    }

    fn print(&self, ctx: &mut Ctx) {
        if self.per != 0 {
            for (i, c) in self.ch.iter().enumerate() {
                ctx.info(&format!("Channel: {}", i + 1));
                // FFmpeg's log leaves out a trough whose mean square is exactly 1.
                let full = c.rms_extremes(self.tc).1 == 1.0;
                for (m, label, text, _, _) in self.chan_lines(c) {
                    if self.per & m != 0 && !(full && m == M_RMS_TROUGH) {
                        ctx.info(&format!("{label}: {text}"));
                    }
                }
            }
        }
        if self.overall != 0 {
            ctx.info("Overall");
            let o = self.overall();
            let full = o.trough_ms == 1.0;
            for (m, label, text, _, _) in self.overall_lines(&o) {
                if self.overall & m != 0 && !(full && m == M_RMS_TROUGH) {
                    ctx.info(&format!("{label}: {text}"));
                }
            }
        }
    }
}

impl Filter for AStats {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "astats")?;
        self.sc = Scale::of(a.fmt);
        self.tc = ((self.length * a.rate as f64).round() as usize).max(1);
        self.mu = (-1.0 / self.tc as f64).exp();
        let mask = self.sc.mask();
        self.ch = vec![Chan::new(mask); a.channels.max(1)];
        Ok(vec![PadInfo::A(a)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut a = aframe(f, "astats")?;
        // A reset takes effect when the next frame comes, so the final report keeps the last
        // period.
        if self.reset > 0 && self.frames > 0 && self.frames % self.reset == 0 {
            self.reset_stats();
        }
        let k = self.ch.len();
        let (sc, tc, mu) = (self.sc, self.tc, self.mu);
        let mask = sc.mask();
        for fr in a.data.chunks_exact(k) {
            for (c, &s) in self.ch.iter_mut().zip(fr) {
                let v = c.add(s, &sc, tc, mu);
                if let Some(p) = self.all_prev {
                    self.all_or_diff |= v.wrapping_sub(p) as u64 & mask;
                }
                self.all_prev = Some(v);
            }
        }
        if self.metadata {
            for c in self.ch.iter_mut() {
                c.settle_rms(tc);
            }
            self.set_metadata(&mut a.meta);
        }
        self.frames += 1;
        ctx.emit(0, Frame::A(a));
        Ok(())
    }
    fn finish(&mut self, ctx: &mut Ctx) -> Result<()> {
        self.print(ctx);
        Ok(())
    }
}

pub fn make_astats(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let length = f64_opt(o, &["length"], 0.05)?;
    if !(0.0..=10.0).contains(&length) {
        bail!("astats: length {length} out of range [0 - 10]");
    }
    let reset = int_opt(o, &["reset"], 0)?;
    if reset < 0 {
        bail!("astats: reset must not be negative");
    }
    let per = match o.any(&["measure_perchannel"]) {
        Some(v) => parse_measures(v)?,
        None => ALL,
    };
    let overall = match o.any(&["measure_overall"]) {
        Some(v) => parse_measures(v)?,
        None => ALL,
    };
    Ok(Box::new(AStats {
        tc: 1,
        mu: 0.0,
        metadata: bool_opt(o, &["metadata"], false)?,
        reset: reset as u64,
        per,
        overall,
        length,
        sc: Scale::of(SampleFmt::S16),
        ch: vec![],
        all_or_diff: 0,
        all_prev: None,
        frames: 0,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_flags() {
        assert_eq!(parse_measures("all").unwrap(), ALL);
        assert_eq!(parse_measures("none").unwrap(), 0);
        assert_eq!(parse_measures("Peak_level+RMS_level").unwrap(), bit("Peak_level") | bit("RMS_level"));
        assert_eq!(parse_measures("all-Entropy").unwrap(), ALL & !bit("Entropy"));
        assert!(parse_measures("Bogus").is_err());
    }

    #[test]
    fn c_style_numbers() {
        assert_eq!(cf(0.5), "0.500000");
        assert_eq!(cf(f64::NEG_INFINITY), "-inf");
        assert_eq!(cf(f64::NAN), "nan");
    }

    #[test]
    fn flat_runs_count_finished_runs() {
        // 100 100 50 50 50 100 100 100 50: finished runs 2, 3 and 3 over 9 samples at a peak.
        let sc = Scale::of(SampleFmt::S16);
        let mut c = Chan::new(sc.mask());
        for d in [100, 100, 50, 50, 50, 100, 100, 100, 50] {
            let _ = c.add(d as f32 / 32768.0, &sc, 10, 0.9);
        }
        assert_eq!(c.runs(), 22.0);
        assert_eq!(c.peak_count(), 9);
    }
}
