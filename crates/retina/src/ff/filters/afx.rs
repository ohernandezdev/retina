//! Audio effects and mixing with FFmpeg's arithmetic: volume (expressions, per-frame
//! evaluation), afade, acrossfade, adelay, apad, pan, amerge and the biquad filters
//! (highpass, lowpass, bandpass, bandreject, equalizer, bass, treble, lowshelf, highshelf). The
//! registry also lists amix, sidechaincompress and showwavespic, which live in their own modules.
//!
//! Frames carry f32 samples; the pad's [`SampleFmt`] says which format FFmpeg would hold, and
//! the filters that compute natively in integer formats (afade, the biquads) round as FFmpeg
//! does there.
//!
//! Behaviour matches FFmpeg's volume, afade, acrossfade, adelay, apad, pan, amerge and biquad
//! filters (used as the reference); this implementation is original. The biquad coefficients are
//! the published formulas of R. Bristow-Johnson's "Cookbook formulae for audio EQ biquad filter
//! coefficients".

use super::super::expr::{Expr, Regs};
use super::super::filter::*;
use super::super::graph::Opts;
use super::audio::{aframe, ain};
use super::fade_curve::{curve, fade_gain, Curve};
use super::{bool_opt, eval_with, f64_opt, int_opt};
use anyhow::{anyhow, bail, Result};
use std::collections::VecDeque;

/// A duration option as FFmpeg holds it (microseconds), then in samples (`av_rescale`).
fn dur_samples(us: i64, rate: u32) -> i64 {
    rescale(us, Q::new(1, 1_000_000), Q::new(1, rate as i64))
}

fn time_us(o: &Opts, keys: &[&str]) -> Result<Option<i64>> {
    o.any(keys).map(|v| super::super::args::parse_time(v).map(|t| (t * 1e6).round() as i64)).transpose()
}

/// The integer full scale of a format (None for float formats).
fn int_scale(f: SampleFmt) -> Option<f64> {
    match f {
        SampleFmt::U8 => Some(128.0),
        SampleFmt::S16 => Some(32768.0),
        SampleFmt::S32 => Some(2147483648.0),
        _ => None,
    }
}

/// `dst = src * gain` in the pad's format: integer formats truncate as C's conversion does.
#[inline]
fn scale_sample(x: f32, gain: f64, fmt: SampleFmt) -> f32 {
    match int_scale(fmt) {
        None => (x as f64 * gain) as f32,
        Some(s) => {
            let v = (x as f64 * s * gain).trunc().clamp(-s, s - 1.0);
            (v / s) as f32
        }
    }
}

// ------------------------------------------------------------------ volume

struct Volume {
    expr: Expr,
    text: String,
    precision: u8, // 0 fixed, 1 float, 2 double
    per_frame: bool,
    info: Option<AInfo>,
    out_fmt: SampleFmt,
    volume: f64,
    n: u64,
    consumed: u64,
    start_pts: Option<i64>,
    regs: Regs,
}

impl Volume {
    fn eval(&mut self, pts: Option<i64>, nb: usize) -> Result<f64> {
        let i = self.info.as_ref().unwrap();
        let tb = i.tb.f();
        let t = pts.map_or(f64::NAN, |p| p as f64 * tb);
        let sp = self.start_pts.map_or(f64::NAN, |p| p as f64);
        let vars = [
            ("n", self.n as f64),
            ("nb_channels", i.channels as f64),
            ("nb_consumed_samples", self.consumed as f64),
            ("nb_samples", nb as f64),
            ("pos", f64::NAN),
            ("pts", pts.map_or(f64::NAN, |p| p as f64)),
            ("sample_rate", i.rate as f64),
            ("startpts", sp),
            ("startt", sp * tb),
            ("t", t),
            ("tb", tb),
            ("volume", self.volume),
        ];
        eval_with(&self.expr, &vars, &mut self.regs)
    }
}

impl Filter for Volume {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let mut a = ain(inputs, "volume")?;
        self.out_fmt = match self.precision {
            0 => {
                if a.fmt.is_float() {
                    SampleFmt::S16
                } else {
                    a.fmt
                }
            }
            1 => SampleFmt::Flt,
            _ => SampleFmt::Dbl,
        };
        a.fmt = self.out_fmt;
        self.info = Some(a.clone());
        self.volume = 1.0;
        if !self.per_frame {
            let v = self.eval(None, 0)?;
            if v.is_nan() {
                bail!("volume: '{}' gives no number before the first frame (eval=frame reads it at every frame)", self.text);
            }
            self.volume = v;
        }
        Ok(vec![PadInfo::A(a)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut a = aframe(f, "volume")?;
        let nb = a.samples();
        if self.start_pts.is_none() {
            self.start_pts = Some(a.pts);
        }
        if self.per_frame {
            let v = self.eval(Some(a.pts), nb)?;
            self.volume = if v.is_nan() { 0.0 } else { v };
        }
        self.n += 1;
        self.consumed += nb as u64;
        if self.volume == 1.0 {
            ctx.emit(0, Frame::A(a));
            return Ok(());
        }
        match self.precision {
            0 => {
                // Fixed point: volume in 1/256 steps, (x * v + 128) >> 8 on the integer sample.
                let vi = (self.volume * 256.0 + 0.5) as i64;
                let s = int_scale(self.out_fmt).unwrap_or(32768.0);
                for x in a.data.iter_mut() {
                    let xi = (*x as f64 * s).round() as i64;
                    let y = ((xi * vi + 128) >> 8) as f64;
                    *x = (y.clamp(-s, s - 1.0) / s) as f32;
                }
            }
            1 => {
                let g = self.volume as f32;
                a.data.iter_mut().for_each(|x| *x *= g);
            }
            _ => {
                let g = self.volume;
                a.data.iter_mut().for_each(|x| *x = (*x as f64 * g) as f32);
            }
        }
        ctx.emit(0, Frame::A(a));
        Ok(())
    }
}

pub fn make_volume(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let text = o.any(&["volume"]).unwrap_or("1.0").to_string();
    let expr = Expr::parse(&text)?;
    let precision = match o.get("precision").unwrap_or("float") {
        "fixed" | "0" => 0,
        "float" | "1" => 1,
        "double" | "2" => 2,
        v => bail!("volume: invalid precision '{v}'"),
    };
    let per_frame = match o.get("eval").unwrap_or("once") {
        "once" | "0" => false,
        "frame" | "1" => true,
        v => bail!("volume: invalid eval '{v}'"),
    };
    if o.get("replaygain").is_some_and(|v| !matches!(v, "drop" | "ignore" | "0" | "1")) {
        return Err(super::super::args::unsupported("volume replaygain=track/album is not supported"));
    }
    Ok(Box::new(Volume {
        expr,
        text,
        precision,
        per_frame,
        info: None,
        out_fmt: SampleFmt::Flt,
        volume: 1.0,
        n: 0,
        consumed: 0,
        start_pts: None,
        regs: Regs::default(),
    }))
}

// ------------------------------------------------------------------ afade

struct AFade {
    fade_in: bool,
    start_sample: i64,
    nb_samples: i64,
    start_us: Option<i64>,
    dur_us: Option<i64>,
    curve: Curve,
    silence: f64,
    unity: f64,
    info: Option<AInfo>,
}

impl Filter for AFade {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "afade")?;
        if let Some(d) = self.dur_us.filter(|&d| d != 0) {
            self.nb_samples = dur_samples(d, a.rate);
        }
        if let Some(s) = self.start_us.filter(|&s| s != 0) {
            self.start_sample = dur_samples(s, a.rate);
        }
        self.info = Some(a.clone());
        Ok(vec![PadInfo::A(a)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut a = aframe(f, "afade")?;
        let i = self.info.as_ref().unwrap();
        let nb = a.samples() as i64;
        let cur = rescale(a.pts, i.tb, Q::new(1, i.rate as i64));
        let (ss, ns) = (self.start_sample, self.nb_samples);
        let fin = self.fade_in;
        if self.unity == 1.0 && ((fin && ss + ns < cur) || (!fin && cur + nb < ss)) {
            ctx.emit(0, Frame::A(a));
            return Ok(());
        }
        let c = a.channels.max(1);
        let fmt = i.fmt;
        if (fin && cur + nb < ss) || (!fin && ss + ns < cur) {
            let s = self.silence;
            a.data.iter_mut().for_each(|x| *x = if s == 0.0 { 0.0 } else { scale_sample(*x, s, fmt) });
        } else {
            let (start, dir) = if fin { (cur - ss, 1) } else { (ss + ns - cur, -1) };
            for (k, fr) in a.data.chunks_mut(c).enumerate() {
                let g = fade_gain(self.curve, start + k as i64 * dir, ns, self.silence, self.unity);
                for x in fr.iter_mut() {
                    *x = scale_sample(*x, g, fmt);
                }
            }
        }
        ctx.emit(0, Frame::A(a));
        Ok(())
    }
}

pub fn make_afade(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let fade_in = match o.any(&["type", "t"]).unwrap_or("in") {
        "in" | "0" => true,
        "out" | "1" => false,
        v => bail!("afade: invalid type '{v}'"),
    };
    Ok(Box::new(AFade {
        fade_in,
        start_sample: int_opt(o, &["start_sample", "ss"], 0)?,
        nb_samples: int_opt(o, &["nb_samples", "ns"], 44100)?,
        start_us: time_us(o, &["start_time", "st"])?,
        dur_us: time_us(o, &["duration", "d"])?,
        curve: curve(o.any(&["curve", "c"]).unwrap_or("tri"))?,
        silence: f64_opt(o, &["silence"], 0.0)?,
        unity: f64_opt(o, &["unity"], 1.0)?,
        info: None,
    }))
}

// ------------------------------------------------------------------ acrossfade

struct ACrossfade {
    nb: i64,
    dur_us: Option<i64>,
    overlap: bool,
    c1: Curve,
    c2: Curve,
    info: Option<AInfo>,
    /// The tail of input 0 held back (interleaved), and input 1 before input 0 ended.
    tail: VecDeque<f32>,
    held1: Vec<AFrame>,
    ended0: bool,
    crossed: bool,
    /// Input 1 samples still to be folded into the cross-fade.
    head1: Vec<f32>,
    next_pts: i64,
    last0_pts: Option<i64>,
    conv: Option<super::swr::Convert>,
}

impl ACrossfade {
    fn ch(&self) -> usize {
        self.info.as_ref().unwrap().channels.max(1)
    }
    fn out(&mut self, data: Vec<f32>, ctx: &mut Ctx) {
        if data.is_empty() {
            return;
        }
        let c = self.ch();
        let n = (data.len() / c) as i64;
        let i = self.info.as_ref().unwrap();
        let pts = self.next_pts;
        self.next_pts += rescale(n, Q::new(1, i.rate as i64), i.tb);
        ctx.emit(0, Frame::A(AFrame { pts, data, channels: c, meta: vec![] }));
    }
    /// Input 0 ended and enough of input 1 arrived: cross-fade, then pass input 1 on.
    fn try_cross(&mut self, ctx: &mut Ctx, eof1: bool) -> Result<()> {
        if !self.ended0 || self.crossed {
            return Ok(());
        }
        let c = self.ch();
        let n0 = (self.tail.len() / c) as i64;
        if n0 >= self.nb && (self.head1.len() / c) < self.nb as usize && !eof1 {
            return Ok(());
        }
        self.crossed = true;
        // FFmpeg 8: an input shorter than the fade means no fade: the first input's last nb
        // samples (all of it when shorter) are dropped and the second plays as it is.
        if n0 < self.nb || (self.head1.len() / c) < self.nb as usize {
            self.tail.clear();
            let rest = std::mem::take(&mut self.head1);
            self.out(rest, ctx);
            return Ok(());
        }
        let nb = self.nb;
        let n1 = ((self.head1.len() / c) as i64).min(nb);
        let fmt = self.info.as_ref().unwrap().fmt;
        let s0: Vec<f32> = self.tail.drain(..).collect();
        let s1: Vec<f32> = self.head1.drain(..(n1 as usize * c)).collect();
        let rest1 = std::mem::take(&mut self.head1);
        if self.overlap {
            let n = nb.min(n1);
            let mut out = Vec::with_capacity(n as usize * c);
            for i in 0..n as usize {
                let g0 = fade_gain(self.c1, n - 1 - i as i64, n, 0.0, 1.0);
                let g1 = fade_gain(self.c2, i as i64, n, 0.0, 1.0);
                for k in 0..c {
                    let v = s0[i * c + k] as f64 * g0 + s1[i * c + k] as f64 * g1;
                    out.push(match int_scale(fmt) {
                        None => v as f32,
                        Some(s) => ((v * s).trunc().clamp(-s, s - 1.0) / s) as f32,
                    });
                }
            }
            self.out(out, ctx);
        } else {
            let mut out = Vec::with_capacity(s0.len() + s1.len());
            for (i, fr) in s0.chunks(c).enumerate() {
                let g = fade_gain(self.c1, nb - 1 - i as i64, nb, 0.0, 1.0);
                out.extend(fr.iter().map(|&x| scale_sample(x, g, fmt)));
            }
            for (i, fr) in s1.chunks(c).enumerate() {
                let g = fade_gain(self.c2, i as i64, n1.max(1), 0.0, 1.0);
                out.extend(fr.iter().map(|&x| scale_sample(x, g, fmt)));
            }
            self.out(out, ctx);
        }
        self.out(rest1, ctx);
        Ok(())
    }
}

impl Filter for ACrossfade {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio, Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "acrossfade")?;
        if let Some(PadInfo::A(b)) = inputs.get(1) {
            self.conv = super::swr::Convert::new(b.rate, b.channels.max(1), a.rate, a.channels.max(1), true)?;
        }
        if let Some(d) = self.dur_us.filter(|&d| d != 0) {
            self.nb = dur_samples(d, a.rate);
        }
        self.info = Some(a.clone());
        Ok(vec![PadInfo::A(a)])
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut a = aframe(f, "acrossfade")?;
        if pad == 1 {
            if let Some(c) = self.conv.as_mut() {
                a.data = c.push(&a.data);
            }
        }
        let c = self.ch();
        if pad == 0 {
            if self.last0_pts.is_none() {
                self.next_pts = a.pts;
            }
            self.last0_pts = Some(a.pts);
            self.tail.extend(a.data);
            let keep = self.nb as usize * c;
            if self.tail.len() > keep {
                let n = (self.tail.len() - keep) / c * c;
                let d: Vec<f32> = self.tail.drain(..n).collect();
                self.out(d, ctx);
            }
        } else if self.crossed {
            self.out(a.data, ctx);
        } else {
            self.held1.push(a);
            if self.ended0 {
                for h in std::mem::take(&mut self.held1) {
                    self.head1.extend(h.data);
                }
                self.try_cross(ctx, false)?;
            }
        }
        Ok(())
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        if pad == 0 {
            self.ended0 = true;
            for h in std::mem::take(&mut self.held1) {
                self.head1.extend(h.data);
            }
            self.try_cross(ctx, false)?;
        } else {
            if let Some(c) = self.conv.as_mut() {
                let tail = c.flush();
                if self.crossed {
                    self.out(tail, ctx);
                } else {
                    let pts = 0;
                    self.held1.push(AFrame { pts, data: tail, channels: self.ch(), meta: vec![] });
                }
            }
            if !self.ended0 {
                // Input 1 ended first: keep what it gave for the cross-fade.
                for h in std::mem::take(&mut self.held1) {
                    self.head1.extend(h.data);
                }
                return Ok(());
            }
            self.try_cross(ctx, true)?;
        }
        Ok(())
    }
    fn finish(&mut self, ctx: &mut Ctx) -> Result<()> {
        self.ended0 = true;
        self.try_cross(ctx, true)
    }
}

pub fn make_acrossfade(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(ACrossfade {
        nb: int_opt(o, &["nb_samples", "ns"], 44100)?.max(1),
        dur_us: time_us(o, &["duration", "d"])?,
        overlap: bool_opt(o, &["overlap", "o"], true)?,
        c1: curve(o.any(&["curve1", "c1"]).unwrap_or("tri"))?,
        c2: curve(o.any(&["curve2", "c2"]).unwrap_or("tri"))?,
        info: None,
        tail: VecDeque::new(),
        held1: vec![],
        ended0: false,
        crossed: false,
        head1: vec![],
        next_pts: 0,
        last0_pts: None,
        conv: None,
    }))
}

// ------------------------------------------------------------------ adelay

struct ADelay {
    spec: String,
    all: bool,
    delays: Vec<usize>,
    /// Per channel: the silence still to come out before the channel's own samples, and those
    /// samples (the delay of a channel that starts later than the others).
    lines: Vec<(usize, VecDeque<f32>)>,
    info: Option<AInfo>,
    next_pts: Option<i64>,
    max: usize,
    padding: usize,
    offset: i64,
    /// Silence of the shared delay still to emit, and the delayed tail once the input ended.
    lead: usize,
    tail: usize,
    /// Frames that arrived before the shared delay was all out.
    held: VecDeque<AFrame>,
}

/// Frames of silence emitted per call: a long delay goes downstream in pieces.
const DELAY_CHUNKS: usize = 16;

impl ADelay {
    fn ticks(&self, samples: usize) -> i64 {
        let i = self.info.as_ref().unwrap();
        rescale(samples as i64, Q::new(1, i.rate as i64), i.tb)
    }

    /// One sample through channel `k`'s delay.
    fn through(line: &mut (usize, VecDeque<f32>), x: f32) -> f32 {
        line.1.push_back(x);
        if line.0 > 0 {
            line.0 -= 1;
            0.0
        } else {
            line.1.pop_front().unwrap_or(0.0)
        }
    }

    /// Emit the next pieces: the shared silence, the frames behind it, the tail.
    fn go_on(&mut self, ctx: &mut Ctx) {
        let c = self.info.as_ref().unwrap().channels.max(1);
        for _ in 0..DELAY_CHUNKS {
            if self.lead > 0 {
                let n = self.lead.min(2048);
                let pts = self.next_pts.unwrap_or(0);
                ctx.emit(0, Frame::A(AFrame { pts, data: vec![0.0; n * c], channels: c, meta: vec![] }));
                self.next_pts = Some(pts + self.ticks(n));
                self.lead -= n;
            } else if let Some(mut a) = self.held.pop_front() {
                a.pts += self.offset;
                if self.max > 0 {
                    for fr in a.data.chunks_mut(c) {
                        for (k, x) in fr.iter_mut().enumerate().filter(|(k, _)| self.delays[*k] > 0) {
                            *x = Self::through(&mut self.lines[k], *x);
                        }
                    }
                }
                self.next_pts = Some(a.pts + self.ticks(a.samples()));
                ctx.emit(0, Frame::A(a));
            } else if self.tail > 0 {
                let n = self.tail.min(2048);
                let mut data = vec![0f32; n * c];
                for fr in data.chunks_mut(c) {
                    for (k, x) in fr.iter_mut().enumerate().filter(|(k, _)| self.delays[*k] > 0) {
                        *x = Self::through(&mut self.lines[k], 0.0);
                    }
                }
                let pts = self.next_pts.unwrap_or(0);
                ctx.emit(0, Frame::A(AFrame { pts, data, channels: c, meta: vec![] }));
                self.next_pts = Some(pts + self.ticks(n));
                self.tail -= n;
            } else {
                return;
            }
        }
    }
}

impl Filter for ADelay {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "adelay")?;
        let c = a.channels.max(1);
        let mut d = vec![0usize; c];
        let parts: Vec<&str> = self.spec.split('|').collect();
        let mut last = 0usize;
        for (i, p) in parts.iter().enumerate().take(c) {
            let p = p.trim();
            let v = if let Some(x) = p.strip_suffix('S') {
                x.trim().parse::<i64>().map_err(|_| anyhow!("adelay: invalid delay '{p}'"))?.max(0) as usize
            } else if let Some(x) = p.strip_suffix('s') {
                let s: f32 = x.trim().parse().map_err(|_| anyhow!("adelay: invalid delay '{p}'"))?;
                (s * a.rate as f32) as usize
            } else {
                let ms: f32 = p.parse().map_err(|_| anyhow!("adelay: invalid delay '{p}'"))?;
                if ms < 0.0 {
                    bail!("adelay: delay must be non negative");
                }
                (ms * a.rate as f32 / 1000.0) as usize
            };
            d[i] = v;
            last = v;
        }
        if self.all {
            for x in d.iter_mut().skip(parts.len().min(c)) {
                *x = last;
            }
        }
        // As FFmpeg: the delay all channels share goes out first as silence (frames of up to
        // 2048 samples); the rest is delayed inside the frames.
        self.padding = *d.iter().min().unwrap_or(&0);
        let d: Vec<usize> = d.iter().map(|x| x - self.padding).collect();
        self.max = *d.iter().max().unwrap_or(&0);
        self.lines = d.iter().map(|&n| (n, VecDeque::new())).collect();
        self.delays = d;
        self.info = Some(a.clone());
        Ok(vec![PadInfo::A(a)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let a = aframe(f, "adelay")?;
        if self.next_pts.is_none() {
            self.next_pts = Some(a.pts);
            self.lead = self.padding;
            self.offset = self.ticks(self.padding);
        }
        let waiting = self.backlog();
        self.held.push_back(a);
        if !waiting {
            self.go_on(ctx);
        }
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        // The delayed tail: max delay samples, channels with a shorter delay padded with zeros.
        if self.max > 0 && self.next_pts.is_some() {
            let waiting = self.backlog();
            self.tail = self.max;
            if !waiting {
                self.go_on(ctx);
            }
        }
        Ok(())
    }
    fn backlog(&self) -> bool {
        self.lead > 0 || !self.held.is_empty() || self.tail > 0
    }
    fn resume(&mut self, ctx: &mut Ctx) -> Result<()> {
        self.go_on(ctx);
        Ok(())
    }
}

pub fn make_adelay(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let spec = o.any(&["delays"]).ok_or_else(|| anyhow!("adelay: no delays given (adelay=1000|1000)"))?.to_string();
    Ok(Box::new(ADelay {
        spec,
        all: bool_opt(o, &["all"], false)?,
        delays: vec![],
        lines: vec![],
        info: None,
        next_pts: None,
        max: 0,
        padding: 0,
        offset: 0,
        lead: 0,
        tail: 0,
        held: VecDeque::new(),
    }))
}

// ------------------------------------------------------------------ apad

struct APad {
    packet: usize,
    pad_len: i64,
    whole_len: i64,
    pad_us: Option<i64>,
    whole_us: Option<i64>,
    info: Option<AInfo>,
    seen: i64,
    next_pts: Option<i64>,
    /// Samples of padding still to emit once the input ended (-1: endless).
    left: i64,
    ended: bool,
}

impl APad {
    fn chunk(&mut self) -> Option<AFrame> {
        if self.left == 0 {
            return None;
        }
        let i = self.info.as_ref().unwrap();
        let c = i.channels.max(1);
        let n = if self.left < 0 { self.packet as i64 } else { self.left.min(self.packet as i64) };
        if self.left > 0 {
            self.left -= n;
        }
        let pts = self.next_pts.unwrap_or(0);
        self.next_pts = Some(pts + rescale(n, Q::new(1, i.rate as i64), i.tb));
        Some(AFrame { pts, data: vec![0.0; n as usize * c], channels: c, meta: vec![] })
    }
}

impl Filter for APad {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "apad")?;
        if let Some(d) = self.pad_us.filter(|&d| d >= 0) {
            self.pad_len = dur_samples(d, a.rate);
        }
        if let Some(d) = self.whole_us.filter(|&d| d >= 0) {
            self.whole_len = dur_samples(d, a.rate);
        }
        self.info = Some(a.clone());
        Ok(vec![PadInfo::A(a)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let a = aframe(f, "apad")?;
        let i = self.info.as_ref().unwrap();
        self.seen += a.samples() as i64;
        self.next_pts = Some(a.pts + rescale(a.samples() as i64, Q::new(1, i.rate as i64), i.tb));
        ctx.emit(0, Frame::A(a));
        Ok(())
    }
    fn eof(&mut self, _pad: usize, _ctx: &mut Ctx) -> Result<()> {
        self.ended = true;
        self.left = if self.packet == 0 {
            0
        } else if self.pad_len >= 0 {
            // With both, FFmpeg adds pad_len (measured).
            self.pad_len
        } else if self.whole_len >= 0 {
            (self.whole_len - self.seen).max(0)
        } else {
            -1
        };
        // The padding is pulled packet by packet while something downstream wants it (as
        // FFmpeg's apad answers frame requests): emitting a finite length here at once made
        // whole_dur=1e9 allocate 44 trillion samples before -t could stop it.
        Ok(())
    }
    fn endless(&self) -> bool {
        self.left < 0
    }
    fn pull(&mut self, ctx: &mut Ctx) -> Result<bool> {
        if !self.ended || self.left == 0 {
            return Ok(false);
        }
        if let Some(f) = self.chunk() {
            ctx.emit(0, Frame::A(f));
        }
        Ok(true)
    }
}

pub fn make_apad(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let pad_len = int_opt(o, &["pad_len"], -1)?;
    let whole_len = int_opt(o, &["whole_len"], -1)?;
    let pad_us = time_us(o, &["pad_dur"])?;
    let whole_us = time_us(o, &["whole_dur"])?;
    Ok(Box::new(APad {
        packet: int_opt(o, &["packet_size"], 4096)?.max(0) as usize,
        pad_len,
        whole_len,
        pad_us,
        whole_us,
        info: None,
        seen: 0,
        next_pts: None,
        left: 0,
        ended: false,
    }))
}

// ------------------------------------------------------------------ pan

struct Pan {
    out_mask: u64,
    /// gains[out][in], normalisation done.
    gains: Vec<Vec<f64>>,
    defs: Vec<(usize, bool, Vec<(f64, PanSrc)>)>,
    info: Option<AInfo>,
}

#[derive(Clone, Debug)]
enum PanSrc {
    Index(usize),
    Name(u64),
}

fn chan_bit(name: &str) -> Option<u64> {
    Some(match name {
        "FL" => 1,
        "FR" => 2,
        "FC" => 4,
        "LFE" => 8,
        "BL" => 0x10,
        "BR" => 0x20,
        "FLC" => 0x40,
        "FRC" => 0x80,
        "BC" => 0x100,
        "SL" => 0x200,
        "SR" => 0x400,
        "TC" => 0x800,
        _ => return None,
    })
}

fn mask_index(mask: u64, bit: u64) -> Option<usize> {
    if mask & bit == 0 {
        return None;
    }
    Some((mask & (bit - 1)).count_ones() as usize)
}

fn parse_pan_channel(s: &str, mask: u64) -> Result<PanSrc> {
    let s = s.trim();
    if let Some(n) = s.strip_prefix('c').and_then(|x| x.parse::<usize>().ok()) {
        return Ok(PanSrc::Index(n));
    }
    let _ = mask;
    chan_bit(s).map(PanSrc::Name).ok_or_else(|| anyhow!("pan: unknown channel name '{s}'"))
}

impl Filter for Pan {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "pan")?;
        let inm = super::swr::default_mask(a.channels.max(1));
        let outc = self.out_mask.count_ones() as usize;
        let mut g = vec![vec![0f64; a.channels.max(1)]; outc];
        for (o, renorm, terms) in &self.defs {
            if *o >= outc {
                bail!("pan: output channel {o} is not in the layout");
            }
            for (gain, src) in terms {
                let i = match src {
                    PanSrc::Index(i) => *i,
                    PanSrc::Name(b) => mask_index(inm, *b).ok_or_else(|| anyhow!("pan: the input has no such channel"))?,
                };
                if i >= a.channels {
                    bail!("pan: input channel c{i} does not exist ({} channels)", a.channels);
                }
                g[*o][i] += gain;
            }
            if *renorm {
                let t: f64 = g[*o].iter().map(|x| x.abs()).sum();
                if t > 1e-5 {
                    g[*o].iter_mut().for_each(|x| *x /= t);
                }
            }
        }
        self.gains = g;
        let o = AInfo { rate: a.rate, channels: outc, tb: a.tb, fmt: a.fmt };
        self.info = Some(a);
        Ok(vec![PadInfo::A(o)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let a = aframe(f, "pan")?;
        let inch = a.channels.max(1);
        let data = super::swr::mix(&self.gains, &a.data, inch);
        ctx.emit(0, Frame::A(AFrame { pts: a.pts, data, channels: self.gains.len(), meta: a.meta }));
        Ok(())
    }
}

pub fn make_pan(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    // pan takes one string: LAYOUT|out=expr|out<expr...
    let args = o.any(&["args"]).ok_or_else(|| anyhow!("pan: no arguments (pan=stereo|c0=c0|c1=c1)"))?;
    let mut parts = args.split('|');
    let layout = parts.next().unwrap_or("").trim();
    let out_mask = super::swr::parse_layout(layout)?;
    let mut defs = vec![];
    for p in parts {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        let (lhs, rhs, renorm) = if let Some((l, r)) = p.split_once('<') {
            (l, r, true)
        } else if let Some((l, r)) = p.split_once('=') {
            (l, r, false)
        } else {
            bail!("pan: syntax error in '{p}'");
        };
        let o = match parse_pan_channel(lhs, out_mask)? {
            PanSrc::Index(i) => i,
            PanSrc::Name(b) => mask_index(out_mask, b).ok_or_else(|| anyhow!("pan: output channel '{lhs}' is not in {layout}"))?,
        };
        let mut terms = vec![];
        // Terms: [+|-][gain*]channel
        let rhs = rhs.trim().replace(' ', "");
        let mut cur = String::new();
        let mut toks = vec![];
        for (k, ch) in rhs.chars().enumerate() {
            // A sign splits terms, except in an exponent (2.5e-1) or after '*'.
            let exponent = cur.ends_with(['e', 'E']) && cur[..cur.len() - 1].ends_with(|c: char| c.is_ascii_digit() || c == '.');
            if (ch == '+' || ch == '-') && k > 0 && !exponent && !cur.ends_with('*') {
                toks.push(std::mem::take(&mut cur));
            }
            cur.push(ch);
        }
        toks.push(cur);
        for t in toks {
            if t.is_empty() {
                continue;
            }
            let (sign, t) = match t.strip_prefix('-') {
                Some(r) => (-1.0, r),
                None => (1.0, t.strip_prefix('+').unwrap_or(&t)),
            };
            let (gain, ch) = match t.split_once('*') {
                Some((g, c)) => (g.parse::<f64>().map_err(|_| anyhow!("pan: invalid gain '{g}'"))?, c),
                None => (1.0, t),
            };
            terms.push((sign * gain, parse_pan_channel(ch, 0)?));
        }
        defs.push((o, renorm, terms));
    }
    Ok(Box::new(Pan { out_mask, gains: vec![], defs, info: None }))
}

// ------------------------------------------------------------------ amerge

struct AMerge {
    n: usize,
    infos: Vec<AInfo>,
    bufs: Vec<VecDeque<f32>>,
    ended: Vec<bool>,
    next_pts: Option<i64>,
    /// For each output channel: (input, channel in that input).
    route: Vec<(usize, usize)>,
    done: bool,
    conv: Vec<Option<super::swr::Convert>>,
}

impl AMerge {
    fn drain(&mut self, ctx: &mut Ctx) {
        let avail = (0..self.n).map(|i| self.bufs[i].len() / self.infos[i].channels.max(1)).min().unwrap_or(0);
        if avail == 0 {
            if (0..self.n).any(|i| self.ended[i] && self.bufs[i].is_empty()) {
                self.done = true;
            }
            return;
        }
        let oc = self.route.len();
        let mut data = vec![0f32; avail * oc];
        let taken: Vec<Vec<f32>> = (0..self.n).map(|i| self.bufs[i].drain(..avail * self.infos[i].channels.max(1)).collect()).collect();
        for s in 0..avail {
            for (o, &(i, c)) in self.route.iter().enumerate() {
                data[s * oc + o] = taken[i][s * self.infos[i].channels.max(1) + c];
            }
        }
        let i0 = &self.infos[0];
        let pts = self.next_pts.unwrap_or(0);
        self.next_pts = Some(pts + rescale(avail as i64, Q::new(1, i0.rate as i64), i0.tb));
        ctx.emit(0, Frame::A(AFrame { pts, data, channels: oc, meta: vec![] }));
        // An input that ended and is drained ends the output.
        if (0..self.n).any(|i| self.ended[i] && self.bufs[i].is_empty()) {
            self.done = true;
        }
    }
}

impl Filter for AMerge {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio; self.n]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let mut infos = vec![];
        for p in inputs {
            match p {
                PadInfo::A(a) => infos.push(a.clone()),
                _ => bail!("amerge needs audio inputs"),
            }
        }
        let a0 = infos[0].clone();
        // Other rates are resampled to the first input's.
        self.conv = infos.iter().map(|a| super::swr::Convert::new(a.rate, a.channels.max(1), a0.rate, a.channels.max(1), true)).collect::<Result<_>>()?;
        let masks: Vec<u64> = infos.iter().map(|a| super::swr::default_mask(a.channels.max(1))).collect();
        let overlap = masks.iter().enumerate().any(|(i, m)| masks.iter().skip(i + 1).any(|n| m & n != 0));
        let total: usize = infos.iter().map(|a| a.channels.max(1)).sum();
        let mut route = vec![];
        if overlap {
            for (i, a) in infos.iter().enumerate() {
                for c in 0..a.channels.max(1) {
                    route.push((i, c));
                }
            }
        } else {
            // Channels in the merged layout's order.
            let all: u64 = masks.iter().fold(0, |x, m| x | m);
            for b in 0..64 {
                if all & (1 << b) == 0 {
                    continue;
                }
                for (i, m) in masks.iter().enumerate() {
                    if m & (1 << b) != 0 {
                        route.push((i, mask_index(*m, 1 << b).unwrap()));
                    }
                }
            }
        }
        let _ = total;
        self.bufs = vec![VecDeque::new(); self.n];
        self.ended = vec![false; self.n];
        let fmt = a0.fmt;
        self.infos = infos;
        let out = AInfo { rate: a0.rate, channels: route.len(), tb: a0.tb, fmt };
        self.route = route;
        Ok(vec![PadInfo::A(out)])
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut a = aframe(f, "amerge")?;
        if self.done {
            return Ok(());
        }
        if let Some(c) = self.conv.get_mut(pad).and_then(|c| c.as_mut()) {
            a.data = c.push(&a.data);
        }
        if pad == 0 && self.next_pts.is_none() {
            self.next_pts = Some(a.pts);
        }
        self.bufs[pad].extend(a.data);
        self.drain(ctx);
        Ok(())
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        if let Some(c) = self.conv.get_mut(pad).and_then(|c| c.as_mut()) {
            let tail = c.flush();
            self.bufs[pad].extend(tail);
        }
        self.ended[pad] = true;
        self.drain(ctx);
        // The shortest input ends the output.
        if self.bufs[pad].is_empty() {
            self.done = true;
        }
        Ok(())
    }
    fn done(&self) -> bool {
        self.done
    }
}

pub fn make_amerge(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let n = super::pads_opt(o, &["inputs"], 2)?;
    if !(1..=64).contains(&n) {
        bail!("amerge: inputs must be 1 to 64");
    }
    Ok(Box::new(AMerge { n: n as usize, infos: vec![], bufs: vec![], ended: vec![], next_pts: None, route: vec![], done: false, conv: vec![] }))
}

// ------------------------------------------------------------------ biquads

#[derive(Clone, Copy, PartialEq, Debug)]
enum BqKind {
    Highpass,
    Lowpass,
    Bandpass,
    Bandreject,
    Allpass,
    Equalizer,
    Bass,
    Treble,
    Lowshelf,
    Highshelf,
}

struct Biquad {
    kind: BqKind,
    freq: f64,
    width_type: char,
    width: f64,
    gain: f64,
    poles: i64,
    mix: f64,
    csg: bool,
    normalize: bool,
    chans: Option<Vec<usize>>,
    /// a1, a2 (negated), b0, b1, b2 as FFmpeg's float or double path holds them.
    coef: [f64; 5],
    state: Vec<[f64; 4]>,
    fmt: SampleFmt,
}

impl Biquad {
    fn coefficients(&mut self, rate: u32) {
        use std::f64::consts::PI;
        let a_ = 10f64.powf(self.gain / 40.0);
        let w0 = 2.0 * PI * self.freq / rate as f64;
        let (sw, cw) = (w0.sin(), w0.cos());
        let alpha = match self.width_type {
            'h' => sw / (2.0 * self.freq / self.width),
            'k' => sw / (2.0 * self.freq / (self.width * 1000.0)),
            'o' => sw * ((2f64).ln() / 2.0 * self.width * w0 / sw).sinh(),
            's' => sw / 2.0 * ((a_ + 1.0 / a_) * (1.0 / self.width - 1.0) + 2.0).sqrt(),
            _ => sw / (2.0 * self.width),
        };
        let mut beta = 2.0 * a_.sqrt();
        let (a0, a1, a2, b0, b1, b2);
        match self.kind {
            BqKind::Equalizer => {
                a0 = 1.0 + alpha / a_;
                a1 = -2.0 * cw;
                a2 = 1.0 - alpha / a_;
                b0 = 1.0 + alpha * a_;
                b1 = -2.0 * cw;
                b2 = 1.0 - alpha * a_;
            }
            BqKind::Bass | BqKind::Lowshelf => {
                if self.kind == BqKind::Bass {
                    beta = ((a_ * a_ + 1.0) - (a_ - 1.0) * (a_ - 1.0)).sqrt();
                }
                a0 = (a_ + 1.0) + (a_ - 1.0) * cw + beta * alpha;
                a1 = -2.0 * ((a_ - 1.0) + (a_ + 1.0) * cw);
                a2 = (a_ + 1.0) + (a_ - 1.0) * cw - beta * alpha;
                b0 = a_ * ((a_ + 1.0) - (a_ - 1.0) * cw + beta * alpha);
                b1 = 2.0 * a_ * ((a_ - 1.0) - (a_ + 1.0) * cw);
                b2 = a_ * ((a_ + 1.0) - (a_ - 1.0) * cw - beta * alpha);
            }
            BqKind::Treble | BqKind::Highshelf => {
                if self.kind == BqKind::Treble {
                    beta = ((a_ * a_ + 1.0) - (a_ - 1.0) * (a_ - 1.0)).sqrt();
                }
                a0 = (a_ + 1.0) - (a_ - 1.0) * cw + beta * alpha;
                a1 = 2.0 * ((a_ - 1.0) - (a_ + 1.0) * cw);
                a2 = (a_ + 1.0) - (a_ - 1.0) * cw - beta * alpha;
                b0 = a_ * ((a_ + 1.0) + (a_ - 1.0) * cw + beta * alpha);
                b1 = -2.0 * a_ * ((a_ - 1.0) + (a_ + 1.0) * cw);
                b2 = a_ * ((a_ + 1.0) + (a_ - 1.0) * cw - beta * alpha);
            }
            BqKind::Bandpass => {
                a0 = 1.0 + alpha;
                a1 = -2.0 * cw;
                a2 = 1.0 - alpha;
                if self.csg {
                    b0 = sw / 2.0;
                    b1 = 0.0;
                    b2 = -sw / 2.0;
                } else {
                    b0 = alpha;
                    b1 = 0.0;
                    b2 = -alpha;
                }
            }
            BqKind::Bandreject => {
                a0 = 1.0 + alpha;
                a1 = -2.0 * cw;
                a2 = 1.0 - alpha;
                b0 = 1.0;
                b1 = -2.0 * cw;
                b2 = 1.0;
            }
            BqKind::Allpass => {
                a0 = 1.0 + alpha;
                a1 = -2.0 * cw;
                a2 = 1.0 - alpha;
                b0 = 1.0 - alpha;
                b1 = -2.0 * cw;
                b2 = 1.0 + alpha;
            }
            BqKind::Lowpass => {
                if self.poles == 1 {
                    a0 = 1.0;
                    a1 = -(-w0).exp();
                    a2 = 0.0;
                    b0 = 1.0 + a1;
                    b1 = 0.0;
                    b2 = 0.0;
                } else {
                    a0 = 1.0 + alpha;
                    a1 = -2.0 * cw;
                    a2 = 1.0 - alpha;
                    b0 = (1.0 - cw) / 2.0;
                    b1 = 1.0 - cw;
                    b2 = (1.0 - cw) / 2.0;
                }
            }
            BqKind::Highpass => {
                if self.poles == 1 {
                    a0 = 1.0;
                    a1 = -(-w0).exp();
                    a2 = 0.0;
                    b0 = (1.0 - a1) / 2.0;
                    b1 = -b0;
                    b2 = 0.0;
                } else {
                    a0 = 1.0 + alpha;
                    a1 = -2.0 * cw;
                    a2 = 1.0 - alpha;
                    b0 = (1.0 + cw) / 2.0;
                    b1 = -(1.0 + cw);
                    b2 = (1.0 + cw) / 2.0;
                }
            }
        }
        let (mut a1, mut a2, mut b0, mut b1, mut b2) = (a1 / a0, a2 / a0, b0 / a0, b1 / a0, b2 / a0);
        let a0 = 1.0;
        if self.normalize && (b0 + b1 + b2).abs() > 1e-6 {
            let factor = (a0 + a1 + a2) / (b0 + b1 + b2);
            b0 *= factor;
            b1 *= factor;
            b2 *= factor;
        }
        a1 = -a1;
        a2 = -a2;
        self.coef = [a1, a2, b0, b1, b2];
    }
}

impl Filter for Biquad {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "biquad")?;
        // Native formats: s16 (float maths, clipped), s32 (double), flt, dbl. u8 goes to s16.
        self.fmt = if a.fmt == SampleFmt::U8 { SampleFmt::S16 } else { a.fmt };
        self.coefficients(a.rate);
        self.state = vec![[0.0; 4]; a.channels.max(1)];
        Ok(vec![PadInfo::A(AInfo { fmt: self.fmt, ..a })])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut a = aframe(f, "biquad")?;
        let c = a.channels.max(1);
        let [a1, a2, b0, b1, b2] = self.coef;
        let (wet, dry) = (self.mix, 1.0 - self.mix);
        let fmt = self.fmt;
        for ch in 0..c {
            if self.chans.as_ref().is_some_and(|v| !v.contains(&ch)) {
                continue;
            }
            let st = &mut self.state[ch];
            match fmt {
                SampleFmt::Flt | SampleFmt::S16 => {
                    // float state and coefficients
                    let (a1, a2, b0, b1, b2) = (a1 as f32, a2 as f32, b0 as f32, b1 as f32, b2 as f32);
                    let (wet, dry) = (wet as f32, dry as f32);
                    let (mut i1, mut i2, mut o1, mut o2) = (st[0] as f32, st[1] as f32, st[2] as f32, st[3] as f32);
                    let s = if fmt == SampleFmt::S16 { 32768f32 } else { 1.0 };
                    let mut k = ch;
                    while k < a.data.len() {
                        let x = a.data[k] * s;
                        let o0 = i2 * b2 + i1 * b1 + x * b0 + o2 * a2 + o1 * a1;
                        i2 = i1;
                        i1 = x;
                        o2 = o1;
                        o1 = o0;
                        let out = o0 * wet + x * dry;
                        a.data[k] = if fmt == SampleFmt::S16 { out.clamp(-32768.0, 32767.0).trunc() / 32768.0 } else { out };
                        k += c;
                    }
                    *st = [i1 as f64, i2 as f64, o1 as f64, o2 as f64];
                }
                _ => {
                    let (mut i1, mut i2, mut o1, mut o2) = (st[0], st[1], st[2], st[3]);
                    let s = if fmt == SampleFmt::S32 { 2147483648.0 } else { 1.0 };
                    let mut k = ch;
                    while k < a.data.len() {
                        let x = a.data[k] as f64 * s;
                        let o0 = i2 * b2 + i1 * b1 + x * b0 + o2 * a2 + o1 * a1;
                        i2 = i1;
                        i1 = x;
                        o2 = o1;
                        o1 = o0;
                        let out = o0 * wet + x * dry;
                        a.data[k] = if fmt == SampleFmt::S32 { (out.clamp(-s, s - 1.0).trunc() / s) as f32 } else { out as f32 };
                        k += c;
                    }
                    *st = [i1, i2, o1, o2];
                }
            }
        }
        ctx.emit(0, Frame::A(a));
        Ok(())
    }
}

fn make_biquad(o: &Opts, kind: BqKind) -> Result<Box<dyn Filter>> {
    let (f, w, wt) = match kind {
        BqKind::Highpass => (3000.0, 0.707, 'q'),
        BqKind::Lowpass => (500.0, 0.707, 'q'),
        BqKind::Bandpass | BqKind::Bandreject => (3000.0, 0.5, 'q'),
        BqKind::Allpass => (3000.0, 0.707, 'q'),
        BqKind::Equalizer => (0.0, 1.0, 'q'),
        BqKind::Bass | BqKind::Lowshelf => (100.0, 0.5, 'q'),
        BqKind::Treble | BqKind::Highshelf => (3000.0, 0.5, 'q'),
    };
    let width_type = match o.any(&["width_type", "t"]).unwrap_or(match wt {
        'q' => "q",
        _ => "q",
    }) {
        "h" | "1" => 'h',
        "q" | "2" => 'q',
        "o" | "3" => 'o',
        "s" | "4" => 's',
        "k" | "5" => 'k',
        v => bail!("invalid width_type '{v}'"),
    };
    let chans = match o.any(&["channels", "c"]) {
        None | Some("all") => None,
        Some(v) => {
            let mut out = vec![];
            for p in v.split(['|', '+']) {
                let n = p.trim().strip_prefix('c').unwrap_or(p.trim());
                out.push(n.parse::<usize>().map_err(|_| anyhow!("unsupported channel selection '{v}' (use c0|c1)"))?);
            }
            Some(out)
        }
    };
    let poles = int_opt(o, &["poles", "p"], 2)?;
    if poles == 1 && !matches!(kind, BqKind::Lowpass | BqKind::Highpass) {
        return Err(super::super::args::unsupported("poles=1: only lowpass and highpass have a one-pole form here"));
    }
    super::only(o, &["blocksize", "b"], &["0"], "filtering backwards and forwards in blocks is not implemented")?;
    super::only(o, &["precision", "r"], &["auto", "-1"], "the sample format of the arithmetic cannot be chosen")?;
    if o.any(&["transform", "a"]).is_some_and(|v| !matches!(v, "di" | "0")) {
        return Err(super::super::args::unsupported("biquad transform other than di is not supported"));
    }
    Ok(Box::new(Biquad {
        kind,
        freq: f64_opt(o, &["frequency", "f"], f)?,
        width_type,
        width: f64_opt(o, &["width", "w"], w)?,
        gain: f64_opt(o, &["gain", "g"], 0.0)?,
        poles,
        mix: f64_opt(o, &["mix", "m"], 1.0)?,
        csg: bool_opt(o, &["csg"], false)?,
        normalize: bool_opt(o, &["normalize", "n"], false)?,
        chans,
        coef: [0.0; 5],
        state: vec![],
        fmt: SampleFmt::Flt,
    }))
}

pub fn make_highpass(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_biquad(o, BqKind::Highpass)
}
pub fn make_lowpass(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_biquad(o, BqKind::Lowpass)
}
pub fn make_bandpass(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_biquad(o, BqKind::Bandpass)
}
pub fn make_bandreject(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_biquad(o, BqKind::Bandreject)
}
pub fn make_allpass(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_biquad(o, BqKind::Allpass)
}
pub fn make_equalizer(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_biquad(o, BqKind::Equalizer)
}
pub fn make_bass(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_biquad(o, BqKind::Bass)
}
pub fn make_treble(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_biquad(o, BqKind::Treble)
}
pub fn make_lowshelf(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_biquad(o, BqKind::Lowshelf)
}
pub fn make_highshelf(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_biquad(o, BqKind::Highshelf)
}

// ------------------------------------------------------------------ registry

const BQ_OPTS: &[&str] = &[
    "frequency",
    "f",
    "width_type",
    "t",
    "width",
    "w",
    "gain",
    "g",
    "poles",
    "p",
    "mix",
    "m",
    "channels",
    "c",
    "normalize",
    "n",
    "transform",
    "a",
    "precision",
    "r",
    "csg",
    "blocksize",
    "b",
];

pub static FILTERS: &[FilterDef] = &[
    FilterDef {
        name: "showwavespic",
        help: "the waveform as one picture (s=600x240, split_channels, colors, scale, draw, filter)",
        shorthand: &[],
        options: &["size", "s", "split_channels", "colors", "scale", "draw", "filter"],
        pads: "A->V",
        make: super::waveform::make_showwavespic,
    },
    FilterDef {
        name: "loudnorm",
        help: "EBU R128 normalisation (I=-16:TP=-1.5:LRA=11; measured_* for pass two; print_format=json)",
        shorthand: &[],
        options: &[
            "I",
            "i",
            "LRA",
            "lra",
            "TP",
            "tp",
            "measured_I",
            "measured_i",
            "measured_LRA",
            "measured_lra",
            "measured_TP",
            "measured_tp",
            "measured_thresh",
            "offset",
            "linear",
            "dual_mono",
            "print_format",
        ],
        pads: "A->A",
        make: super::loudnorm::make_loudnorm,
    },
    FilterDef {
        name: "atempo",
        help: "change the speed, keep the pitch (0.5 to 100; chain for more: atempo=2,atempo=2)",
        shorthand: &["tempo"],
        options: &["tempo"],
        pads: "A->A",
        make: super::atempo::make_atempo,
    },
    FilterDef {
        name: "volume",
        help: "change the level: 0.5, 2, -6dB, or an expression with eval=frame (t, n, pts)",
        shorthand: &["volume"],
        options: &["volume", "precision", "eval", "replaygain", "replaygain_preamp", "replaygain_noclip"],
        pads: "A->A",
        make: make_volume,
    },
    FilterDef {
        name: "afade",
        help: "fade in or out (t=in|out, st, d, curve)",
        shorthand: &[],
        options: &["type", "t", "start_sample", "ss", "nb_samples", "ns", "start_time", "st", "duration", "d", "curve", "c", "silence", "unity"],
        pads: "A->A",
        make: make_afade,
    },
    FilterDef {
        name: "acrossfade",
        help: "cross-fade the end of the first input into the start of the second (d, c1, c2)",
        shorthand: &[],
        options: &["nb_samples", "ns", "duration", "d", "overlap", "o", "curve1", "c1", "curve2", "c2"],
        pads: "AA->A",
        make: make_acrossfade,
    },
    FilterDef {
        name: "adelay",
        help: "delay channels (delays=1000|1000 ms, 500S samples, 0.5s; all=1)",
        shorthand: &["delays", "all"],
        options: &["delays", "all"],
        pads: "A->A",
        make: make_adelay,
    },
    FilterDef {
        name: "apad",
        help: "pad the end with silence (pad_dur, whole_dur, pad_len, whole_len; endless without)",
        shorthand: &[],
        options: &["packet_size", "pad_len", "whole_len", "pad_dur", "whole_dur"],
        pads: "A->A",
        make: make_apad,
    },
    FilterDef {
        name: "pan",
        help: "remix channels (pan=mono|c0=0.5*c0+0.5*c1, '<' normalises)",
        shorthand: &["args"],
        options: &["args"],
        pads: "A->A",
        make: make_pan,
    },
    FilterDef {
        name: "amerge",
        help: "merge inputs' channels into one stream (inputs=2)",
        shorthand: &["inputs"],
        options: &["inputs"],
        pads: "AA->A",
        make: make_amerge,
    },
    FilterDef {
        name: "amix",
        help: "mix inputs (inputs, duration=longest|shortest|first, weights, normalize, dropout_transition)",
        shorthand: &["inputs", "duration", "dropout_transition", "weights", "normalize"],
        options: &["inputs", "duration", "dropout_transition", "weights", "normalize"],
        pads: "AA->A",
        make: super::amix::make_amix,
    },
    FilterDef { name: "highpass", help: "high-pass biquad (f=3000, p, t, w)", shorthand: &["frequency"], options: BQ_OPTS, pads: "A->A", make: make_highpass },
    FilterDef { name: "lowpass", help: "low-pass biquad (f=500, p, t, w)", shorthand: &["frequency"], options: BQ_OPTS, pads: "A->A", make: make_lowpass },
    FilterDef { name: "bandpass", help: "band-pass biquad (f, w, csg)", shorthand: &["frequency"], options: BQ_OPTS, pads: "A->A", make: make_bandpass },
    FilterDef { name: "bandreject", help: "band-reject biquad (f, w)", shorthand: &["frequency"], options: BQ_OPTS, pads: "A->A", make: make_bandreject },
    FilterDef { name: "allpass", help: "all-pass biquad (f, w)", shorthand: &["frequency"], options: BQ_OPTS, pads: "A->A", make: make_allpass },
    FilterDef {
        name: "equalizer",
        help: "peaking EQ biquad (f, w, g)",
        shorthand: &["frequency", "width_type", "width", "gain"],
        options: BQ_OPTS,
        pads: "A->A",
        make: make_equalizer,
    },
    FilterDef { name: "bass", help: "low shelf boost or cut (g, f=100)", shorthand: &["gain"], options: BQ_OPTS, pads: "A->A", make: make_bass },
    FilterDef { name: "lowshelf", help: "low shelf (g, f=100)", shorthand: &["gain"], options: BQ_OPTS, pads: "A->A", make: make_lowshelf },
    FilterDef { name: "treble", help: "high shelf boost or cut (g, f=3000)", shorthand: &["gain"], options: BQ_OPTS, pads: "A->A", make: make_treble },
    FilterDef { name: "highshelf", help: "high shelf (g, f=3000)", shorthand: &["gain"], options: BQ_OPTS, pads: "A->A", make: make_highshelf },
    FilterDef {
        name: "sidechaincompress",
        help: "compress the first input by the level of the second (ducking: threshold, ratio, attack, release)",
        shorthand: &[],
        options: &["level_in", "mode", "threshold", "ratio", "attack", "release", "makeup", "knee", "link", "detection", "level_sc", "mix"],
        pads: "AA->A",
        make: super::sidechain::make_sidechaincompress,
    },
];
