//! sidechaincompress: a feed-forward compressor whose level detector listens to a second input.
//!
//! Option ranges follow `ffmpeg -h filter=sidechaincompress`; output was checked
//! against black-box runs of `ffmpeg`.
//!
//! The design is the log-domain soft-knee gain computer with a one-pole attack/release level
//! smoother from "Digital Dynamic Range Compressor
//! Design — A Tutorial and Analysis", J. Audio Eng. Soc. 60(6), 2012. The knee is a cubic
//! Hermite spline (any numerical analysis textbook).

use super::super::filter::*;
use super::super::graph::Opts;
use super::audio::aframe;
use super::f64_opt;
use super::swr::Convert;
use anyhow::{bail, Result};
use std::collections::VecDeque;

/// Ratios above this count as infinite (a limiter).
const RATIO_INFINITE: f64 = 9000.0;

/// The settings, then the values derived from them for one sample rate.
#[derive(Clone, Debug)]
struct Settings {
    level_in: f64,
    upward: bool,
    threshold: f64,
    ratio: f64,
    attack_ms: f64,
    release_ms: f64,
    makeup: f64,
    knee: f64,
    maximum: bool,
    rms: bool,
    level_sc: f64,
    mix: f64,
}

#[derive(Clone, Debug, Default)]
struct Curve {
    /// ln threshold.
    t: f64,
    /// Knee start and end as levels, squared for rms detection (what the envelope compares to).
    start: f64,
    end: f64,
    /// Knee start and end in the log domain, and their compressed values.
    ks: f64,
    ke: f64,
    cks: f64,
    cke: f64,
    attack: f64,
    release: f64,
}

/// The cubic Hermite spline through (x0, p0) with slope m0 and (x1, p1) with slope m1, at x.
fn hermite_at(x: f64, (x0, p0, m0): (f64, f64, f64), (x1, p1, m1): (f64, f64, f64)) -> f64 {
    let w = x1 - x0;
    let u = (x - x0) / w;
    let (u2, u3) = (u * u, u * u * u);
    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
    let h10 = u3 - 2.0 * u2 + u;
    let h01 = -2.0 * u3 + 3.0 * u2;
    let h11 = u3 - u2;
    p0 * h00 + m0 * w * h10 + p1 * h01 + m1 * w * h11
}

impl Settings {
    fn curve(&self, rate: u32) -> Curve {
        let t = self.threshold.ln();
        let root = self.knee.sqrt();
        let (lo, hi) = (self.threshold / root, self.threshold * root);
        let (ks, ke) = (lo.ln(), hi.ln());
        let rate = rate as f64;
        Curve {
            t,
            start: if self.rms { lo * lo } else { lo },
            end: if self.rms { hi * hi } else { hi },
            ks,
            ke,
            cks: (ks - t) / self.ratio + t,
            cke: (ke - t) / self.ratio + t,
            attack: (1.0 / (self.attack_ms * rate / 4000.0)).min(1.0),
            release: (1.0 / (self.release_ms * rate / 4000.0)).min(1.0),
        }
    }

    /// The gain for an envelope value `e` past the point where compression starts.
    fn gain(&self, c: &Curve, e: f64) -> f64 {
        let s = if self.rms { 0.5 * e.ln() } else { e.ln() };
        let (mut y, slope) = if self.ratio > RATIO_INFINITE { (c.t, 0.0) } else { ((s - c.t) / self.ratio + c.t, 1.0 / self.ratio) };
        if self.knee > 1.0 {
            if !self.upward && s < c.ke {
                y = hermite_at(s, (c.ks, c.ks, 1.0), (c.ke, c.cke, slope));
            } else if self.upward && s > c.ks {
                y = hermite_at(s, (c.ke, c.ke, 1.0), (c.ks, c.cks, slope));
            }
        }
        (y - s).exp()
    }
}

struct SidechainCompress {
    s: Settings,
    c: Curve,
    rate: u32,
    ch: usize,
    sc_ch: usize,
    tb: Q,
    /// Main input samples waiting for their side-chain samples, and the reverse.
    main: VecDeque<f32>,
    side: VecDeque<f32>,
    conv: Option<Convert>,
    /// The level envelope, kept across frames.
    env: f64,
    first_pts: Option<i64>,
    produced: i64,
    /// Per input: it ended. The output ends once an ended input has given out all it held.
    ended: [bool; 2],
    finished: bool,
}

impl SidechainCompress {
    fn run(&mut self, ctx: &mut Ctx) {
        self.process(ctx);
        // The shorter input ends the output: once an ended input is drained, nothing more pairs.
        if (self.ended[0] && self.main.len() < self.ch) || (self.ended[1] && self.side.len() < self.sc_ch) {
            self.finished = true;
            self.main.clear();
            self.side.clear();
        }
    }

    fn process(&mut self, ctx: &mut Ctx) {
        let k = (self.main.len() / self.ch).min(self.side.len() / self.sc_ch);
        if k == 0 || self.finished {
            return;
        }
        let (ch, sc_ch) = (self.ch, self.sc_ch);
        let s = &self.s;
        let c = &self.c;
        let mut out = Vec::with_capacity(k * ch);
        let side: Vec<f32> = self.side.drain(..k * sc_ch).collect();
        let main: Vec<f32> = self.main.drain(..k * ch).collect();
        let wet = s.makeup * s.mix;
        let dry = 1.0 - s.mix;
        for (fm, fs) in main.chunks_exact(ch).zip(side.chunks_exact(sc_ch)) {
            let mut d = if s.maximum {
                fs.iter().fold(0f64, |m, &x| m.max((x as f64 * s.level_sc).abs()))
            } else {
                fs.iter().map(|&x| (x as f64 * s.level_sc).abs()).sum::<f64>() / sc_ch as f64
            };
            if s.rms {
                d *= d;
            }
            let a = if d > self.env { c.attack } else { c.release };
            self.env += (d - self.env) * a;
            let e = self.env;
            let squeeze = e > 0.0 && if s.upward { e < c.end } else { e > c.start };
            let g = if squeeze { s.gain(c, e) } else { 1.0 };
            let f = g * wet + dry;
            out.extend(fm.iter().map(|&x| (x as f64 * s.level_in * f) as f32));
        }
        let pts = self.first_pts.unwrap_or(0) + rescale(self.produced, Q::new(1, self.rate as i64), self.tb);
        self.produced += k as i64;
        ctx.emit(0, Frame::A(AFrame { pts, data: out, channels: ch, meta: vec![] }));
    }
}

impl Filter for SidechainCompress {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio, Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let (a, b) = match inputs {
            [PadInfo::A(a), PadInfo::A(b)] => (a.clone(), b.clone()),
            _ => bail!("sidechaincompress needs two audio inputs (main, side chain)"),
        };
        self.rate = a.rate;
        self.ch = a.channels.max(1);
        self.sc_ch = b.channels.max(1);
        self.tb = a.tb;
        // The side chain is brought to the main input's rate; it keeps its own channels.
        self.conv = Convert::new(b.rate, self.sc_ch, a.rate, self.sc_ch, true)?;
        self.c = self.s.curve(a.rate);
        Ok(vec![PadInfo::A(AInfo { rate: a.rate, channels: self.ch, tb: a.tb, fmt: SampleFmt::Dbl })])
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let a = aframe(f, "sidechaincompress")?;
        if self.finished {
            return Ok(());
        }
        if pad == 0 {
            if self.first_pts.is_none() {
                self.first_pts = Some(a.pts);
            }
            self.main.extend(a.data);
        } else {
            let data = match self.conv.as_mut() {
                Some(c) => c.push(&a.data),
                None => a.data,
            };
            self.side.extend(data);
        }
        self.run(ctx);
        Ok(())
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        if pad == 1 {
            if let Some(c) = self.conv.as_mut() {
                let tail = c.flush();
                self.side.extend(tail);
            }
        }
        self.ended[pad.min(1)] = true;
        self.run(ctx);
        Ok(())
    }
    fn done(&self) -> bool {
        self.finished
    }
}

fn ranged(o: &Opts, keys: &[&str], default: f64, lo: f64, hi: f64) -> Result<f64> {
    let v = f64_opt(o, keys, default)?;
    if !(lo..=hi).contains(&v) {
        bail!("sidechaincompress: {} {v} out of range [{lo} - {hi}]", keys[0]);
    }
    Ok(v)
}

fn choice(o: &Opts, key: &str, names: [&str; 2]) -> Result<bool> {
    match o.any(&[key]) {
        None => Ok(false),
        Some(v) if v == names[0] || v == "0" => Ok(false),
        Some(v) if v == names[1] || v == "1" => Ok(true),
        Some(v) => bail!("sidechaincompress: invalid {key} '{v}'"),
    }
}

pub fn make_sidechaincompress(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let detection_rms = match o.any(&["detection"]) {
        None => true,
        Some(_) => choice(o, "detection", ["peak", "rms"])?,
    };
    let s = Settings {
        level_in: ranged(o, &["level_in"], 1.0, 0.015625, 64.0)?,
        upward: choice(o, "mode", ["downward", "upward"])?,
        threshold: ranged(o, &["threshold"], 0.125, 0.000976563, 1.0)?,
        ratio: ranged(o, &["ratio"], 2.0, 1.0, 20.0)?,
        attack_ms: ranged(o, &["attack"], 20.0, 0.01, 2000.0)?,
        release_ms: ranged(o, &["release"], 250.0, 0.01, 9000.0)?,
        makeup: ranged(o, &["makeup"], 1.0, 1.0, 64.0)?,
        knee: ranged(o, &["knee"], 2.82843, 1.0, 8.0)?,
        maximum: choice(o, "link", ["average", "maximum"])?,
        rms: detection_rms,
        level_sc: ranged(o, &["level_sc"], 1.0, 0.015625, 64.0)?,
        mix: ranged(o, &["mix"], 1.0, 0.0, 1.0)?,
    };
    Ok(Box::new(SidechainCompress {
        s,
        c: Curve::default(),
        rate: 0,
        ch: 1,
        sc_ch: 1,
        tb: Q::new(1, 1),
        main: VecDeque::new(),
        side: VecDeque::new(),
        conv: None,
        env: 0.0,
        first_pts: None,
        produced: 0,
        ended: [false; 2],
        finished: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hermite_meets_its_ends() {
        let a = (1.0, 2.0, 1.0);
        let b = (3.0, 2.5, 0.25);
        assert!((hermite_at(1.0, a, b) - 2.0).abs() < 1e-12);
        assert!((hermite_at(3.0, a, b) - 2.5).abs() < 1e-12);
        // Slopes at the ends, by finite differences.
        let h = 1e-6;
        assert!(((hermite_at(1.0 + h, a, b) - 2.0) / h - 1.0).abs() < 1e-4);
        assert!(((2.5 - hermite_at(3.0 - h, a, b)) / h - 0.25).abs() < 1e-4);
    }

    #[test]
    fn hard_ratio_above_the_knee() {
        let s = Settings {
            level_in: 1.0,
            upward: false,
            threshold: 0.125,
            ratio: 4.0,
            attack_ms: 20.0,
            release_ms: 250.0,
            makeup: 1.0,
            knee: 1.0,
            maximum: false,
            rms: false,
            level_sc: 1.0,
            mix: 1.0,
        };
        let c = s.curve(48000);
        // 4:1 above 0.125: a level 16 times the threshold comes out 2 times the threshold.
        let g = s.gain(&c, 2.0);
        assert!((2.0 * g - 0.25).abs() < 1e-12);
    }
}
