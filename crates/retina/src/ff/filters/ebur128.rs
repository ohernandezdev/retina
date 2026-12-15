//! `ebur128`: momentary, short-term and integrated loudness, loudness range, sample
//! and true peaks, FFmpeg's per-100 ms log line, frame metadata and end summary.
//!
//! Checked the measurements and reporting intervals against the `ffmpeg` binary.
//!
//! References: ITU-R BS.1770-4 (K-weighting, 400 ms blocks, gating at -70 LUFS and -10 LU),
//! EBU Tech 3341 (momentary and short-term loudness) and EBU Tech 3342 (loudness range).
//! The K-weighting at any sample rate uses the analogue parametrisation published in
//! libebur128 by Jan Kokemüller (MIT licence): shelf f0 = 1681.974450955533 Hz,
//! G = 3.999843853973347 dB, Q = 0.7071752369554196; high-pass f0 = 38.13547087602444 Hz,
//! Q = 0.5003270373238773; bilinear transform with prewarping.

use super::super::filter::*;
use super::super::graph::Opts;
use super::audio::{aframe, ain};
use super::{bool_opt, f64_opt, int_opt};
use anyhow::{bail, Result};

/// The histograms cover -70..+10 LUFS in 0.01 LU steps.
const BINS: usize = 8000;
const DEFAULT_PANLAW: f64 = -3.01029995663978;

fn loudness(power: f64) -> f64 {
    -0.691 + 10.0 * power.log10()
}

/// Mean power of a histogram bin (its lower edge).
fn bin_power(b: usize) -> f64 {
    10f64.powf((-70.0 + b as f64 / 100.0 + 0.691) / 10.0)
}

fn bin_of(l: f64) -> usize {
    (((l + 70.0) * 100.0) as i64).clamp(0, BINS as i64 - 1) as usize
}

fn bin_loudness(b: usize) -> f64 {
    -70.0 + b as f64 / 100.0
}

/// A biquad's coefficients: b0, b1, b2, a1, a2 (a0 = 1).
type Biquad = [f64; 5];

fn k_weighting(rate: f64) -> (Biquad, Biquad) {
    let pi = std::f64::consts::PI;
    let (f0, g, q) = (1681.974450955533f64, 3.999843853973347f64, 0.7071752369554196f64);
    let k = (pi * f0 / rate).tan();
    let vh = 10f64.powf(g / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf = [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0];
    let (f0, q) = (38.13547087602444f64, 0.5003270373238773f64);
    let k = (pi * f0 / rate).tan();
    let d = 1.0 + k / q + k * k;
    let hp = [1.0, -2.0, 1.0, 2.0 * (k * k - 1.0) / d, (1.0 - k / q + k * k) / d];
    (shelf, hp)
}

/// A gated histogram of block loudness values (integrated loudness or loudness range).
struct Gated {
    hist: Vec<u64>,
    power_sum: f64,
    count: u64,
}

impl Gated {
    fn new() -> Gated {
        Gated { hist: vec![0; BINS], power_sum: 0.0, count: 0 }
    }
    fn add(&mut self, power: f64) {
        let l = loudness(power);
        if l >= -70.0 {
            self.hist[bin_of(l)] += 1;
            self.power_sum += power;
            self.count += 1;
        }
    }
    /// The relative gate, `offset` LU under the mean of the counted values.
    fn gate(&self, offset: f64) -> f64 {
        let mean = if self.count == 0 { 0.0 } else { self.power_sum / self.count as f64 };
        loudness(if mean == 0.0 { 1e-12 } else { mean }) + offset
    }
}

/// The meter state (one filter instance).
struct Meter {
    ch: usize,
    shelf: Biquad,
    hp: Biquad,
    /// Per channel: shelf x1, x2, y1, y2, then high-pass y1, y2 (its inputs are the shelf's).
    z: Vec<[f64; 6]>,
    weight: Vec<f64>,
    /// Dual-mono power scale.
    scale: f64,
    /// 3 s of squared filtered samples per channel (the 400 ms window is its newest part).
    ring: Vec<Vec<f64>>,
    pos: usize,
    n400: usize,
    n3000: usize,
    sum400: Vec<f64>,
    sum3000: Vec<f64>,
    seen: u64,
    integrated: Gated,
    range: Gated,
    // Results, FFmpeg's starting values until there is something to measure.
    m: f64,
    s: f64,
    i: f64,
    i_thresh: f64,
    lra: f64,
    lra_thresh: f64,
    lra_low: f64,
    lra_high: f64,
}

impl Meter {
    fn new(rate: u32, ch: usize, dualmono: bool, panlaw: f64) -> Meter {
        let (shelf, hp) = k_weighting(rate as f64);
        // Channel weights for the default layouts: L, R, C at 1, LFE 0, surround 1.41.
        let mask = super::swr::default_mask(ch);
        let mut weight = vec![];
        for bit in 0..64 {
            if mask >> bit & 1 == 0 {
                continue;
            }
            weight.push(match 1u64 << bit {
                8 => 0.0,
                0x10 | 0x20 | 0x200 | 0x400 => 1.41,
                _ => 1.0,
            });
        }
        weight.resize(ch, 1.0);
        // Dual mono: the mono channel counts for both sides of the pan law (-3 dB by default,
        // so twice its power). FFmpeg scales the whole block power, the 1e-12 floor included.
        let scale = if ch == 1 && dualmono { 10f64.powf(-panlaw / 10.0) } else { 1.0 };
        let n400 = (rate as usize * 4 / 10).max(1);
        let n3000 = (rate as usize * 3).max(1);
        Meter {
            ch,
            shelf,
            hp,
            z: vec![[0.0; 6]; ch],
            weight,
            scale,
            ring: vec![vec![0.0; n3000]; ch],
            pos: 0,
            n400,
            n3000,
            sum400: vec![0.0; ch],
            sum3000: vec![0.0; ch],
            seen: 0,
            integrated: Gated::new(),
            range: Gated::new(),
            m: loudness(1e-12),
            s: loudness(1e-12),
            i: -70.0,
            i_thresh: 0.0,
            lra: 0.0,
            lra_thresh: 0.0,
            lra_low: 0.0,
            lra_high: 0.0,
        }
    }

    /// One sample frame (one value per channel).
    fn sample(&mut self, x: &[f32]) {
        let (b, h) = (self.shelf, self.hp);
        let old400 = (self.pos + self.n3000 - self.n400) % self.n3000;
        for c in 0..self.ch {
            let v = x[c] as f64;
            let z = &mut self.z[c];
            let y = b[0] * v + b[1] * z[0] + b[2] * z[1] - b[3] * z[2] - b[4] * z[3];
            let w = h[0] * y + h[1] * z[2] + h[2] * z[3] - h[3] * z[4] - h[4] * z[5];
            z[1] = z[0];
            z[0] = v;
            z[5] = z[4];
            z[4] = w;
            // The high-pass reads the shelf's output history, so update it after.
            z[3] = z[2];
            z[2] = y;
            let sq = w * w;
            let ring = &mut self.ring[c];
            self.sum400[c] += sq;
            self.sum400[c] -= ring[old400];
            self.sum3000[c] += sq;
            self.sum3000[c] -= ring[self.pos];
            ring[self.pos] = sq;
        }
        self.pos += 1;
        if self.pos == self.n3000 {
            self.pos = 0;
        }
        self.seen += 1;
    }

    fn power(&self, sums: &[f64], n: usize) -> f64 {
        let p = if self.seen < n as u64 {
            1e-12
        } else {
            let mut s = 0.0;
            for (c, v) in sums.iter().enumerate() {
                s += self.weight[c] * v;
            }
            1e-12 + s / n as f64
        };
        if self.scale == 1.0 {
            p
        } else {
            p * self.scale
        }
    }

    /// The 100 ms update.
    fn tick(&mut self) {
        let p400 = self.power(&self.sum400, self.n400);
        let p3000 = self.power(&self.sum3000, self.n3000);
        self.m = loudness(p400);
        self.s = loudness(p3000);
        self.integrated.add(p400);
        self.range.add(p3000);
        if self.integrated.count > 0 {
            let gate = self.integrated.gate(-10.0);
            self.i_thresh = gate;
            let h = &self.integrated.hist;
            let (mut e, mut n) = (0.0, 0u64);
            for (b, &c) in h.iter().enumerate().skip(bin_of(gate)) {
                if c > 0 {
                    e += c as f64 * bin_power(b);
                    n += c;
                }
            }
            if n > 0 {
                self.i = loudness(e / n as f64);
            }
        }
        if self.range.count > 0 {
            let gate = self.range.gate(-20.0);
            self.lra_thresh = gate;
            let start = bin_of(gate);
            let h = &self.range.hist[start..];
            let n: u64 = h.iter().sum();
            if n > 0 {
                let lo_n = (0.10 * n as f64).round() as u64;
                let hi_n = (0.95 * n as f64).round() as u64;
                let mut cum = 0u64;
                let mut low = 0;
                for (b, &c) in h.iter().enumerate() {
                    cum += c;
                    if cum >= lo_n {
                        low = b;
                        break;
                    }
                }
                let mut rest = n;
                let mut high = 0;
                for (b, &c) in h.iter().enumerate().rev() {
                    rest -= c;
                    if rest < hi_n {
                        high = b;
                        break;
                    }
                }
                self.lra_low = bin_loudness(start + low);
                self.lra_high = bin_loudness(start + high);
                self.lra = self.lra_high - self.lra_low;
            }
        }
    }
}

fn db(v: f64) -> f64 {
    20.0 * v.log10()
}

struct Ebur128 {
    target: i64,
    relative: bool,
    /// Log level of the per-100 ms line (FFmpeg's numbers; below QUIET+1: none).
    framelog: i32,
    metadata: bool,
    sample_peak: bool,
    true_peak: bool,
    dualmono: bool,
    panlaw: f64,
    rate: u32,
    tb: Q,
    meter: Option<Meter>,
    n100: usize,
    /// Samples since the last tick.
    since: usize,
    spk: Vec<f64>,
    tpk: Vec<f64>,
    ftpk: Vec<f64>,
    upsampler: Option<super::swr::Resampler>,
    /// 100 ms framing (metadata or true peak): samples waiting and the next output pts.
    fifo: Vec<f32>,
    next_pts: Option<i64>,
    out_samples: i64,
}

impl Ebur128 {
    fn reframes(&self) -> bool {
        self.metadata || self.true_peak
    }

    /// `t` is the tick's sample time in 1/rate.
    fn log_line(&self, t: i64, m: &Meter, ctx: &mut Ctx) {
        if self.framelog <= QUIET || ctx.level < self.framelog {
            return;
        }
        let rel = if self.relative { self.target as f64 } else { 0.0 };
        let mut s = format!(
            "t: {:<10} TARGET:{} LUFS    M:{:6.1} S:{:6.1}     I:{:6.1} {}       LRA:{:6.1} LU",
            ts_str(t, Q::new(1, self.rate as i64)),
            self.target,
            m.m - rel,
            m.s - rel,
            m.i - rel,
            if self.relative { "LU" } else { "LUFS" },
            m.lra
        );
        let peaks = |s: &mut String, name: &str, v: &[f64]| {
            s.push_str(&format!("  {name}:"));
            for p in v {
                s.push_str(&format!(" {:5.1}", db(*p)));
            }
            s.push_str(" dBFS");
        };
        if self.sample_peak {
            peaks(&mut s, "SPK", &self.spk);
        }
        if self.true_peak {
            peaks(&mut s, "FTPK", &self.ftpk);
            peaks(&mut s, "TPK", &self.tpk);
        }
        eprintln!("[{} @ 0x{:012x}] {s}", ctx.label, ctx.addr);
    }

    fn metadata_of(&self, m: &Meter) -> Vec<(String, String)> {
        let mut v = vec![];
        let mut put = |k: &str, x: f64| v.push((format!("lavfi.r128.{k}"), format!("{x:.3}")));
        put("M", m.m);
        put("S", m.s);
        put("I", m.i);
        put("LRA", m.lra);
        put("LRA.low", m.lra_low);
        put("LRA.high", m.lra_high);
        let max = |p: &[f64]| p.iter().copied().fold(0.0, f64::max);
        if self.sample_peak {
            for (c, p) in self.spk.iter().enumerate() {
                put(&format!("sample_peaks_ch{c}"), *p);
            }
            put("sample_peak", max(&self.spk));
        }
        if self.true_peak {
            for (c, p) in self.tpk.iter().enumerate() {
                put(&format!("true_peaks_ch{c}"), *p);
            }
            put("true_peak", max(&self.tpk));
        }
        v
    }

    /// Measure one frame (interleaved) whose first sample is at `pts`; returns the frame
    /// metadata when a tick fell in it.
    fn measure(&mut self, data: &[f32], pts: i64, ctx: &mut Ctx) -> Option<Vec<(String, String)>> {
        let mut meter = self.meter.take()?;
        let ch = meter.ch;
        if self.sample_peak {
            for f in data.chunks_exact(ch) {
                for (p, v) in self.spk.iter_mut().zip(f) {
                    *p = p.max(v.abs() as f64);
                }
            }
        }
        if let Some(up) = self.upsampler.as_mut() {
            let mut o = Vec::with_capacity(data.len() * 4 + 64);
            up.push(data, &mut o);
            self.ftpk.iter_mut().for_each(|p| *p = 0.0);
            for f in o.chunks_exact(ch) {
                for (p, v) in self.ftpk.iter_mut().zip(f) {
                    *p = p.max(v.abs() as f64);
                }
            }
            for (t, f) in self.tpk.iter_mut().zip(&self.ftpk) {
                *t = t.max(*f);
            }
        }
        let t0 = rescale(pts, self.tb, Q::new(1, self.rate as i64));
        let mut meta = None;
        for (i, f) in data.chunks_exact(ch).enumerate() {
            meter.sample(f);
            self.since += 1;
            if self.since == self.n100 {
                self.since = 0;
                meter.tick();
                self.log_line(t0 + i as i64, &meter, ctx);
                if self.metadata {
                    meta = Some(self.metadata_of(&meter));
                }
            }
        }
        self.meter = Some(meter);
        meta
    }

    fn emit_chunk(&mut self, n: usize, ctx: &mut Ctx) {
        let ch = self.meter.as_ref().map_or(1, |m| m.ch);
        let data: Vec<f32> = self.fifo.drain(..n * ch).collect();
        let pts = self.next_pts.unwrap_or(0) + rescale(self.out_samples, Q::new(1, self.rate as i64), self.tb);
        self.out_samples += n as i64;
        let meta = self.measure(&data, pts, ctx).unwrap_or_default();
        ctx.emit(0, Frame::A(AFrame { pts, data, channels: ch, meta }));
    }
}

impl Filter for Ebur128 {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "ebur128")?;
        let ch = a.channels.max(1);
        self.rate = a.rate;
        self.tb = a.tb;
        self.n100 = (a.rate as usize / 10).max(1);
        self.meter = Some(Meter::new(a.rate, ch, self.dualmono, self.panlaw));
        self.spk = vec![0.0; ch];
        self.tpk = vec![0.0; ch];
        self.ftpk = vec![0.0; ch];
        if self.true_peak {
            self.upsampler = Some(super::swr::Resampler::new(a.rate, 192_000, ch, super::swr::Tuning::default())?);
        }
        let mut o = a.clone();
        o.fmt = SampleFmt::Dbl;
        Ok(vec![PadInfo::A(o)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut a = aframe(f, "ebur128")?;
        if !self.reframes() {
            if let Some(meta) = self.measure(&a.data, a.pts, ctx) {
                a.meta.extend(meta);
            }
            ctx.emit(0, Frame::A(a));
            return Ok(());
        }
        if self.next_pts.is_none() {
            self.next_pts = Some(a.pts);
        }
        self.fifo.extend_from_slice(&a.data);
        let ch = a.channels.max(1);
        while self.fifo.len() >= self.n100 * ch {
            self.emit_chunk(self.n100, ctx);
        }
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        if self.reframes() {
            let ch = self.meter.as_ref().map_or(1, |m| m.ch);
            let n = self.fifo.len() / ch;
            if n > 0 {
                self.emit_chunk(n, ctx);
            }
        }
        Ok(())
    }
    fn finish(&mut self, ctx: &mut Ctx) -> Result<()> {
        let Some(m) = self.meter.as_ref() else { return Ok(()) };
        let mut s = String::from("Summary:\n\n");
        s.push_str("  Integrated loudness:\n");
        s.push_str(&format!("    I:         {:5.1} LUFS\n", m.i));
        s.push_str(&format!("    Threshold: {:5.1} LUFS\n\n", m.i_thresh));
        s.push_str("  Loudness range:\n");
        s.push_str(&format!("    LRA:       {:5.1} LU\n", m.lra));
        s.push_str(&format!("    Threshold: {:5.1} LUFS\n", m.lra_thresh));
        s.push_str(&format!("    LRA low:   {:5.1} LUFS\n", m.lra_low));
        s.push_str(&format!("    LRA high:  {:5.1} LUFS", m.lra_high));
        let max = |p: &[f64]| p.iter().copied().fold(0.0, f64::max);
        if self.sample_peak {
            s.push_str(&format!("\n\n  Sample peak:\n    Peak:      {:5.1} dBFS", db(max(&self.spk))));
        }
        if self.true_peak {
            s.push_str(&format!("\n\n  True peak:\n    Peak:      {:5.1} dBFS", db(max(&self.tpk))));
        }
        ctx.info(&s);
        Ok(())
    }
}

fn make_ebur128(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    if bool_opt(o, &["video"], false)? {
        return Err(super::super::args::unsupported("ebur128: video=1 (the meter picture) is not supported"));
    }
    let (mut sample_peak, mut true_peak) = (false, false);
    if let Some(v) = o.get("peak") {
        for flag in v.split(['+', '|']) {
            match flag.trim_start_matches('+') {
                "" | "none" | "0" => {}
                "sample" => sample_peak = true,
                "true" => true_peak = true,
                f => bail!("ebur128: invalid peak flag '{f}' (none, sample, true)"),
            }
        }
    }
    let metadata = bool_opt(o, &["metadata"], false)?;
    let framelog = match o.get("framelog") {
        None => {
            if metadata {
                VERBOSE
            } else {
                INFO
            }
        }
        Some("quiet") => QUIET,
        Some("info") => INFO,
        Some("verbose") => VERBOSE,
        Some(_) => int_opt(o, &["framelog"], -1)? as i32,
    };
    let target = int_opt(o, &["target"], -23)?;
    if !(-23..=0).contains(&target) {
        bail!("ebur128: target {target} is out of range [-23, 0]");
    }
    let relative = match o.get("scale") {
        None | Some("absolute" | "LUFS" | "0") => false,
        Some("relative" | "LU" | "1") => true,
        Some(v) => bail!("ebur128: invalid scale '{v}'"),
    };
    let panlaw = f64_opt(o, &["panlaw"], DEFAULT_PANLAW)?;
    if !(-10.0..=0.0).contains(&panlaw) {
        bail!("ebur128: panlaw {panlaw} is out of range [-10, 0]");
    }
    Ok(Box::new(Ebur128 {
        target,
        relative,
        framelog,
        metadata,
        sample_peak,
        true_peak,
        dualmono: bool_opt(o, &["dualmono"], false)?,
        panlaw,
        rate: 0,
        tb: Q::new(1, 1),
        meter: None,
        n100: 1,
        since: 0,
        spk: vec![],
        tpk: vec![],
        ftpk: vec![],
        upsampler: None,
        fifo: vec![],
        next_pts: None,
        out_samples: 0,
    }))
}

pub static FILTERS: &[FilterDef] = &[FilterDef {
    name: "ebur128",
    help: "EBU R128 loudness: M, S, I, LRA every 100 ms and a summary (peak=true, metadata=1)",
    shorthand: &[],
    options: &["target", "peak", "framelog", "metadata", "video", "size", "meter", "dualmono", "panlaw", "gauge", "scale"],
    pads: "A->A",
    make: make_ebur128,
}];
