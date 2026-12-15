//! amix: the weighted sum of N audio inputs, with a gradual renormalisation when an input
//! drops out.
//!
//! Checked input weights and dropout behaviour against the `ffmpeg` binary.

use super::super::filter::*;
use super::super::graph::Opts;
use super::audio::aframe;
use super::swr::Convert;
use super::{bool_opt, f64_opt};
use anyhow::{bail, Result};
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Until {
    Longest,
    Shortest,
    First,
}

struct AMix {
    n: usize,
    until: Until,
    /// Seconds over which the survivors' gains rise when an input drops out.
    transition: f32,
    normalize: bool,
    weights: Vec<f32>,
    /// Σ|w| over every input, fixed at the start.
    total: f32,
    /// Per input: the divisor its weight's sign is scaled by (normalize=1).
    divisor: Vec<f32>,
    rate: u32,
    ch: usize,
    /// Interleaved samples waiting per input, already at the output rate and layout.
    held: Vec<VecDeque<f32>>,
    /// Input 0's frame sizes (samples), front first: they set the output's chunks.
    sizes0: VecDeque<usize>,
    ended: Vec<bool>,
    conv: Vec<Option<Convert>>,
    /// The inputs' time bases (input 0's first timestamp starts the output).
    tb_in: Vec<Q>,
    next_pts: Option<i64>,
    finished: bool,
}

impl AMix {
    fn held(&self, i: usize) -> usize {
        self.held[i].len() / self.ch
    }

    /// An input is live until it has ended and given out everything it held.
    fn live(&self, i: usize) -> bool {
        !(self.ended[i] && self.held[i].is_empty())
    }

    /// The size of the next chunk, or None to wait for more input.
    fn next_chunk(&self) -> Option<usize> {
        if self.live(0) {
            let mut k = *self.sizes0.front()?;
            for i in 1..self.n {
                if !self.live(i) {
                    continue;
                }
                let h = self.held(i);
                if self.ended[i] {
                    k = k.min(h);
                } else if h < k {
                    return None;
                }
            }
            Some(k)
        } else {
            let mut k = usize::MAX;
            for i in 1..self.n {
                if !self.live(i) {
                    continue;
                }
                let h = self.held(i);
                if h == 0 {
                    return None;
                }
                k = k.min(h);
            }
            (k != usize::MAX).then_some(k)
        }
    }

    /// Move the divisors of the live inputs toward the new total over `transition` seconds.
    fn settle(&mut self, k: usize) {
        let live_total: f32 = (0..self.n).filter(|&i| self.live(i)).map(|i| self.weights[i].abs()).sum();
        for i in 0..self.n {
            if !self.live(i) {
                continue;
            }
            let w = self.weights[i].abs();
            let target = live_total / w;
            if self.divisor[i] > target {
                // Evaluated left to right in float32, as FFmpeg's output shows.
                let dec = self.total / w / self.n as f32 * k as f32 / (self.transition * self.rate as f32);
                let d = self.divisor[i] - dec;
                self.divisor[i] = d.max(target);
            }
        }
    }

    /// The input's gain: |w| without normalisation, else sign(w)/divisor (all weights zero
    /// make that 0/NaN, and the output NaN, as in FFmpeg).
    fn gain(&self, i: usize) -> f32 {
        let w = self.weights[i];
        if !self.normalize {
            return w.abs();
        }
        let sign = if w > 0.0 {
            1.0
        } else if w < 0.0 {
            -1.0
        } else {
            0.0
        };
        sign / self.divisor[i]
    }

    fn run(&mut self, ctx: &mut Ctx) {
        while !self.finished {
            let any_gone = (0..self.n).any(|i| !self.live(i));
            let stop = match self.until {
                Until::Longest => (0..self.n).all(|i| !self.live(i)),
                Until::Shortest => any_gone,
                Until::First => !self.live(0),
            };
            if stop {
                self.finished = true;
                return;
            }
            let Some(k) = self.next_chunk() else { return };
            if k == 0 {
                return;
            }
            let from0 = self.live(0);
            self.settle(k);
            let ch = self.ch;
            let mut out = vec![0f32; k * ch];
            for i in 0..self.n {
                if !self.live(i) {
                    continue;
                }
                let g = self.gain(i);
                for (o, x) in out.iter_mut().zip(self.held[i].drain(..k * ch)) {
                    *o = x.mul_add(g, *o);
                }
            }
            if from0 {
                if let Some(f) = self.sizes0.front_mut() {
                    *f -= k;
                    if *f == 0 {
                        self.sizes0.pop_front();
                    }
                }
            }
            let pts = self.next_pts.unwrap_or(0);
            self.next_pts = Some(pts + k as i64);
            ctx.emit(0, Frame::A(AFrame { pts, data: out, channels: ch, meta: vec![] }));
        }
    }
}

impl Filter for AMix {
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
                _ => bail!("amix needs audio inputs"),
            }
        }
        if infos.len() != self.n {
            bail!("amix: {} inputs connected, {} expected", infos.len(), self.n);
        }
        // Every input is brought to the first one's rate and layout.
        let (rate, ch) = (infos[0].rate, infos[0].channels.max(1));
        self.conv = infos.iter().map(|a| Convert::new(a.rate, a.channels.max(1), rate, ch, true)).collect::<Result<_>>()?;
        self.rate = rate;
        self.ch = ch;
        self.held = vec![VecDeque::new(); self.n];
        self.ended = vec![false; self.n];
        self.total = self.weights.iter().map(|w| w.abs()).sum();
        self.divisor = self.weights.iter().map(|w| self.total / w.abs()).collect();
        self.tb_in = infos.iter().map(|a| a.tb).collect();
        Ok(vec![PadInfo::A(AInfo { rate, channels: ch, tb: Q::new(1, rate as i64), fmt: SampleFmt::Flt })])
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut a = aframe(f, "amix")?;
        if self.finished || self.ended[pad] {
            return Ok(());
        }
        if let Some(c) = self.conv[pad].as_mut() {
            a.data = c.push(&a.data);
        }
        if pad == 0 && self.next_pts.is_none() {
            self.next_pts = Some(rescale(a.pts, self.tb_in[0], Q::new(1, self.rate as i64)));
        }
        let k = a.data.len() / self.ch;
        if k > 0 {
            if pad == 0 {
                self.sizes0.push_back(k);
            }
            self.held[pad].extend(a.data);
        }
        self.run(ctx);
        Ok(())
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        if self.ended[pad] {
            return Ok(());
        }
        if let Some(c) = self.conv[pad].as_mut() {
            let tail = c.flush();
            let k = tail.len() / self.ch;
            if k > 0 && !self.finished {
                if pad == 0 {
                    self.sizes0.push_back(k);
                }
                self.held[pad].extend(tail);
            }
        }
        self.ended[pad] = true;
        self.run(ctx);
        Ok(())
    }
    fn done(&self) -> bool {
        self.finished
    }
}

pub fn make_amix(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let n = super::pads_opt(o, &["inputs"], 2)?;
    if !(1..=32767).contains(&n) {
        bail!("amix: inputs must be 1 to 32767");
    }
    let n = n as usize;
    let until = match o.any(&["duration"]).unwrap_or("longest") {
        "longest" | "0" => Until::Longest,
        "shortest" | "1" => Until::Shortest,
        "first" | "2" => Until::First,
        v => bail!("amix: invalid duration '{v}'"),
    };
    let transition = f64_opt(o, &["dropout_transition"], 2.0)? as f32;
    if transition < 0.0 {
        bail!("amix: dropout_transition must not be negative");
    }
    // "1 0.3": the last weight given also serves the inputs after it.
    let mut weights = vec![];
    for t in o.any(&["weights"]).unwrap_or("1 1").split_whitespace() {
        let w = t.parse::<f64>().or_else(|_| super::super::expr::Expr::constant(t)).map_err(|_| anyhow::anyhow!("amix: invalid weight '{t}'"))?;
        if weights.len() < n {
            weights.push(w as f32);
        }
    }
    let last = weights.last().copied().unwrap_or(1.0);
    weights.resize(n, last);
    Ok(Box::new(AMix {
        n,
        until,
        transition,
        normalize: bool_opt(o, &["normalize"], true)?,
        weights,
        total: 0.0,
        divisor: vec![],
        rate: 0,
        ch: 1,
        held: vec![],
        sizes0: VecDeque::new(),
        ended: vec![],
        conv: vec![],
        next_pts: None,
        finished: false,
        tb_in: vec![],
    }))
}
