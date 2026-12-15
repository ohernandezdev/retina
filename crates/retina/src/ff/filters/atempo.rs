//! `atempo`: tempo change without pitch change by waveform-similarity
//! overlap-add (WSOLA: "An overlap-add technique based on
//! waveform similarity (WSOLA) for high quality time-scale modification of speech",
//! ICASSP 1993).
//!
//! Checked the overlap and timing against black-box runs of `ffmpeg`.
//!
//! Hann-windowed fragments of N samples (N the power of two at or above rate/24) are read
//! from the input every tempo*N/2 samples and laid on the output every N/2 samples. Before it
//! is added, each fragment is moved by up to N/2 samples to where the cross-correlation of
//! its loudest-channel signature with the previous fragment's peaks (computed with a real FFT
//! of twice the length). Positions are kept on an internal axis where the input's first
//! sample sits at N/2: the first fragment reads half a window of silence and the output
//! starts where the second fragment begins.
//!
//! The work is driven by the input frames as they arrive, which decides the end of the
//! stream: a fragment is read once its span has arrived and re-read after its correction
//! once the new span has arrived. At the end, a fragment still waiting for its first read is
//! completed with silence and corrected (its signature is not refreshed after the move); one
//! still waiting for its re-read is the last. The last fragment is overlap-added over at most
//! N/2 frames and the rest of its real samples follow unweighted. These end rules were
//! measured on the ffmpeg binary (WAV input, 4096-frame packets).

use super::super::filter::*;
use super::super::graph::Opts;
use super::audio::{aframe, ain};
use super::f64_opt;
use anyhow::{bail, Result};
use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

/// A placed fragment: its input and output positions (internal axis), its samples
/// (interleaved, N frames) and the spectrum of its signature.
struct Fragment {
    pin: i64,
    pout: i64,
    data: Vec<f32>,
    spec: Vec<Complex<f32>>,
}

/// The fragment after the previous one: waiting for its span at the unaligned position, or
/// (after its correction moved it) for its span at the new position.
#[derive(Clone, Copy)]
enum Step {
    Load { pin_un: i64 },
    Reload { pin: i64 },
}

struct ATempo {
    tempo: f64,
    rate: u32,
    ch: usize,
    fmt: SampleFmt,
    tb: Q,
    n: usize,
    hann: Vec<f32>,
    fwd: Option<Arc<dyn RealToComplex<f32>>>,
    inv: Option<Arc<dyn ComplexToReal<f32>>>,
    /// Input samples kept (interleaved) and the input index of the first of them.
    input: Vec<f32>,
    base: i64,
    /// Input frames received.
    total: i64,
    prev: Option<Fragment>,
    /// What the fragment after `prev` waits for.
    state: Step,
    finished: bool,
    first_pts: Option<i64>,
    /// Output frames emitted so far, the frame being filled and its capacity.
    emitted: i64,
    cur: Vec<f32>,
    cap: usize,
    /// Size of the input frame being processed (it sets the output frame size).
    in_frame: usize,
}

impl ATempo {
    fn half(&self) -> i64 {
        (self.n / 2) as i64
    }

    /// Integer scale of the pad's format (the signature and the blend work in it).
    fn scale(&self) -> f32 {
        match self.fmt {
            SampleFmt::S16 => 32768.0,
            SampleFmt::S32 => 2147483648.0,
            SampleFmt::U8 => 128.0,
            _ => 1.0,
        }
    }

    /// N frames from internal position `pin` (input index pin - N/2); outside the input or
    /// the kept history they are silence.
    fn load(&self, pin: i64) -> Vec<f32> {
        let ch = self.ch;
        let mut out = vec![0f32; self.n * ch];
        let start = pin - self.half();
        let kept_end = self.base + (self.input.len() / ch) as i64;
        for i in 0..self.n {
            let j = start + i as i64;
            if j >= self.base && j < kept_end {
                let s = (j - self.base) as usize * ch;
                out[i * ch..i * ch + ch].copy_from_slice(&self.input[s..s + ch]);
            }
        }
        out
    }

    /// The spectrum of a fragment's mono signature: in each frame the value of the channel
    /// with the largest magnitude (capped at the format's maximum; the first channel wins
    /// ties), zero-padded to 2N.
    fn signature(&self, data: &[f32]) -> Vec<Complex<f32>> {
        let (scale, cap, offset) = match self.fmt {
            SampleFmt::S16 => (32768.0f64, 32767.0f64, 0.0f64),
            SampleFmt::S32 => (2147483648.0, 2147483647.0, 0.0),
            SampleFmt::U8 => (128.0, 127.0, 128.0),
            _ => (1.0, 1.0, 0.0),
        };
        let n = self.n;
        let mut sig = vec![0f32; 2 * n];
        for (i, f) in data.chunks_exact(self.ch).enumerate() {
            let mut best = 0f64;
            let mut mag = -1f64;
            for &v in f {
                let x = v as f64 * scale;
                let m = x.abs().min(cap);
                if m > mag {
                    mag = m;
                    best = x;
                }
            }
            // u8 samples are centred on 128 in their own scale; the offset cancels in the
            // magnitude but stays in the value.
            sig[i] = (best + offset) as f32;
        }
        let fwd = self.fwd.as_ref().unwrap();
        let mut spec = fwd.make_output_vec();
        fwd.process(&mut sig, &mut spec).expect("rfft");
        spec
    }

    /// The correction for a fragment with spectrum `cur` after `prev`, given the drift.
    fn correction(&self, prev: &[Complex<f32>], cur: &[Complex<f32>], drift: i64) -> i64 {
        let n = self.n as i64;
        let half = self.half();
        let mut prod: Vec<Complex<f32>> = prev.iter().zip(cur).map(|(a, b)| a * b.conj()).collect();
        let last = prod.len() - 1;
        prod[0].im = 0.0;
        prod[last].im = 0.0;
        let inv = self.inv.as_ref().unwrap();
        let mut corr = inv.make_output_vec();
        inv.process(&mut prod, &mut corr).expect("irfft");
        let i0 = (-drift).clamp(0, n);
        let i1 = (n - drift).min(n - n / 16).max(0);
        let mut best = -f32::MAX;
        let mut at = None;
        for i in i0..i1 {
            // The three weights multiply as integers, then scale the correlation in float32
            // (measured: this grouping reproduces FFmpeg's choice when two peaks tie).
            let m = corr[i as usize] * ((drift + i) * (i - i0) * (i1 - i)) as f32;
            if m > best {
                best = m;
                at = Some(i);
            }
        }
        match at {
            Some(i) => i - half,
            None => -drift,
        }
    }

    /// The correction of a fragment loaded at `pin_un` after `prev`: (aligned position,
    /// data at the unaligned position, its signature).
    fn adjust(&self, pin_un: i64) -> (i64, Vec<f32>, Vec<Complex<f32>>) {
        let prev = self.prev.as_ref().unwrap();
        let drift = (prev.pout as f64 * self.tempo - prev.pin as f64) as i64;
        let data = self.load(pin_un);
        let spec = self.signature(&data);
        let d = self.correction(&prev.spec, &spec, drift);
        (pin_un - d, data, spec)
    }

    /// Overlap-add the first `m` frames of `next` with the second half of the previous
    /// fragment, then append `next`'s frames `rest` unweighted.
    fn overlap(&mut self, next: &Fragment, m: usize, rest: std::ops::Range<usize>, out: &mut Vec<f32>) {
        let prev = self.prev.as_ref().unwrap();
        let ch = self.ch;
        let h = self.n / 2;
        let scale = self.scale();
        let start = next.pin - self.half();
        for i in 0..m {
            let (wa, wb) = (self.hann[h + i], self.hann[i]);
            let before_start = start + (i as i64) < 0;
            for c in 0..ch {
                let a = prev.data[(h + i) * ch + c];
                let b = next.data[i * ch + c];
                let v = match self.fmt {
                    SampleFmt::Flt => {
                        if before_start {
                            a
                        } else {
                            a * wa + b * wb
                        }
                    }
                    SampleFmt::Dbl => {
                        if before_start {
                            a
                        } else {
                            (a as f64 * wa as f64 + b as f64 * wb as f64) as f32
                        }
                    }
                    SampleFmt::U8 => {
                        let (ai, bi) = ((a * 128.0 + 128.0).round(), (b * 128.0 + 128.0).round());
                        let v = if before_start { ai } else { (ai * wa + bi * wb).trunc() };
                        (v.clamp(0.0, 255.0) - 128.0) / 128.0
                    }
                    SampleFmt::S16 | SampleFmt::S32 => {
                        let (ai, bi) = ((a * scale).round(), (b * scale).round());
                        let v = if before_start {
                            ai as f64
                        } else if self.fmt == SampleFmt::S16 {
                            (ai * wa + bi * wb).trunc() as f64
                        } else {
                            (ai as f64 * wa as f64 + bi as f64 * wb as f64).trunc()
                        };
                        (v.clamp(-(scale as f64), scale as f64 - 1.0) / scale as f64) as f32
                    }
                };
                out.push(v);
            }
        }
        for i in rest {
            out.extend_from_slice(&next.data[i * ch..i * ch + ch]);
        }
    }

    /// Run every step the input received so far allows; at the end, finish the stream.
    fn run(&mut self, eof: bool, ctx: &mut Ctx) {
        if self.finished {
            return;
        }
        let half = self.half();
        let n = self.n as i64;
        let step = (self.tempo * half as f64) as i64;
        let mut out = vec![];
        if self.prev.is_none() {
            // Fragment 0 covers half a window of silence and the first N/2 input frames.
            if self.total < half {
                if eof {
                    self.finished = true;
                }
                return;
            }
            let data = self.load(0);
            let spec = self.signature(&data);
            self.prev = Some(Fragment { pin: 0, pout: 0, data, spec });
            self.state = Step::Load { pin_un: step };
        }
        loop {
            let pout = self.prev.as_ref().unwrap().pout + half;
            match self.state {
                Step::Load { pin_un } if pin_un - half + n <= self.total => {
                    let (pin, data, spec) = self.adjust(pin_un);
                    if pin == pin_un {
                        self.place(Fragment { pin, pout, data, spec }, &mut out);
                        self.state = Step::Load { pin_un: pin + step };
                    } else {
                        self.state = Step::Reload { pin };
                    }
                }
                Step::Reload { pin } if pin - half + n <= self.total => {
                    let data = self.load(pin);
                    let spec = self.signature(&data);
                    self.place(Fragment { pin, pout, data, spec }, &mut out);
                    self.state = Step::Load { pin_un: pin + step };
                }
                _ if !eof => break,
                Step::Load { pin_un } => {
                    // End of input before the fragment's span arrived: silence completes it.
                    let (pin, data, spec) = self.adjust(pin_un);
                    let data = if pin == pin_un { data } else { self.load(pin) };
                    let next = Fragment { pin, pout, data, spec };
                    if pin - half + n <= self.total {
                        self.place(next, &mut out);
                        self.state = Step::Load { pin_un: pin + step };
                    } else {
                        self.finish_with(next, &mut out);
                        break;
                    }
                }
                Step::Reload { pin } => {
                    let data = self.load(pin);
                    let next = Fragment { pin, pout, data, spec: vec![] };
                    self.finish_with(next, &mut out);
                    break;
                }
            }
        }
        self.trim_history();
        self.deliver(out, eof, ctx);
    }

    /// Overlap-add a fragment over the previous one and make it the previous one.
    fn place(&mut self, next: Fragment, out: &mut Vec<f32>) {
        let half = self.half() as usize;
        self.overlap(&next, half, 0..0, out);
        self.prev = Some(next);
    }

    /// The last fragment: overlap-add at most N/2 frames, then its remaining real frames.
    fn finish_with(&mut self, last: Fragment, out: &mut Vec<f32>) {
        let half = self.half();
        let len = (self.total - (last.pin - half)).clamp(0, self.n as i64) as usize;
        let m = len.min(half as usize);
        self.overlap(&last, m, half as usize..len.max(half as usize), out);
        self.finished = true;
    }

    /// Keep the input from well before the last fragment (a correction never reaches back
    /// further than N/2 before it).
    fn trim_history(&mut self) {
        let Some(prev) = self.prev.as_ref() else { return };
        let keep_from = prev.pin - self.half() - 2 * self.n as i64;
        if keep_from > self.base + 4 * self.n as i64 {
            let drop = (keep_from - self.base) as usize;
            self.input.drain(..drop * self.ch);
            self.base += drop as i64;
        }
    }

    /// Cut the output into frames sized like FFmpeg's (the input frame's size over the
    /// tempo, rounded; at the end everything left in one frame), with consecutive timestamps
    /// from the first input frame's.
    fn deliver(&mut self, out: Vec<f32>, eof: bool, ctx: &mut Ctx) {
        let ch = self.ch;
        if eof {
            // At the end the open frame is filled to its size, then whatever is left leaves
            // as one more frame, whatever its size.
            let mut src = &out[..];
            if self.cap > 0 {
                let take = ((self.cap - self.cur.len() / ch) * ch).min(src.len());
                self.cur.extend_from_slice(&src[..take]);
                src = &src[take..];
                if !self.cur.is_empty() {
                    self.emit(ctx);
                }
            }
            self.cur.extend_from_slice(src);
            if !self.cur.is_empty() {
                self.emit(ctx);
            }
            return;
        }
        let mut src = &out[..];
        while !src.is_empty() {
            if self.cap == 0 {
                self.cap = ((self.in_frame as f64 / self.tempo).round() as usize).max(1);
            }
            let room = (self.cap - self.cur.len() / ch) * ch;
            let take = room.min(src.len());
            self.cur.extend_from_slice(&src[..take]);
            src = &src[take..];
            if self.cur.len() / ch == self.cap {
                self.emit(ctx);
            }
        }
    }

    fn emit(&mut self, ctx: &mut Ctx) {
        let data = std::mem::take(&mut self.cur);
        let frames = (data.len() / self.ch) as i64;
        let pts = self.first_pts.unwrap_or(0) + rescale(self.emitted, Q::new(1, self.rate as i64), self.tb);
        self.emitted += frames;
        self.cap = 0;
        ctx.emit(0, Frame::A(AFrame { pts, data, channels: self.ch, meta: vec![] }));
    }
}

impl Filter for ATempo {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "atempo")?;
        self.rate = a.rate;
        self.ch = a.channels.max(1);
        self.fmt = a.fmt;
        self.tb = a.tb;
        self.n = ((a.rate / 24).max(1) as usize).next_power_of_two();
        let n = self.n;
        self.hann = (0..n)
            .map(|i| {
                let d = (n - 1).max(1) as f64;
                (0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / d).cos())) as f32
            })
            .collect();
        let mut planner = RealFftPlanner::<f32>::new();
        self.fwd = Some(planner.plan_fft_forward(2 * n));
        self.inv = Some(planner.plan_fft_inverse(2 * n));
        Ok(vec![PadInfo::A(a)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let a = aframe(f, "atempo")?;
        if self.first_pts.is_none() {
            self.first_pts = Some(a.pts);
        }
        self.in_frame = a.samples();
        // FFmpeg opens its output frame when an input frame arrives (sized from that frame),
        // not when the output is produced.
        if self.cap == 0 {
            self.cap = ((self.in_frame as f64 / self.tempo).round() as usize).max(1);
        }
        self.total += a.samples() as i64;
        self.input.extend_from_slice(&a.data);
        self.run(false, ctx);
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        self.run(true, ctx);
        Ok(())
    }
}

pub fn make_atempo(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let tempo = f64_opt(o, &["tempo"], 1.0)?;
    if !(0.5..=100.0).contains(&tempo) {
        bail!("atempo: tempo {tempo} is out of range [0.5, 100]");
    }
    Ok(Box::new(ATempo {
        tempo,
        rate: 0,
        ch: 1,
        fmt: SampleFmt::Flt,
        tb: Q::new(1, 1),
        n: 0,
        hann: vec![],
        fwd: None,
        inv: None,
        input: vec![],
        base: 0,
        total: 0,
        prev: None,
        state: Step::Load { pin_un: 0 },
        finished: false,
        first_pts: None,
        emitted: 0,
        cur: vec![],
        cap: 0,
        in_frame: 1024,
    }))
}
