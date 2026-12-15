//! Resampler and channel mixer (`aresample`, `-ar`, `-ac`, implicit conversions).
//!
//! Checked sample values and channel mixing against the `ffmpeg` binary.
//!
//! Resampling is a polyphase windowed-sinc interpolator ("Digital Audio
//! Resampling Home Page", CCRMA) with a Kaiser window ("Nonrecursive digital
//! filter design using the I0-sinh window function", 1974). The defaults are the documented
//! `aresample` ones: 32 taps at the lower rate, 1024 phases (or exactly `out/gcd` when that is
//! smaller), linear interpolation between phases, cutoff 0.97, Kaiser beta 9.
//!
//! Edges: the first output sample sits on the first input sample, the signal is reflected
//! around its first sample before it starts and around its end when it is drained, so the
//! sample counts are those of FFmpeg (48 kHz to 16 kHz gives ceil((N - 1) / 3)).
//!
//! Mixing: a matrix from the channel layouts (centre and surround at -3 dB, LFE dropped),
//! scaled so that no output row exceeds full scale unless the output format is float.

use crate::ff::filter::Q;
use anyhow::{bail, Result};

// Channel bits (FFmpeg's AV_CH_*).
const FL: u64 = 1;
const FR: u64 = 2;
const FC: u64 = 4;
const LFE: u64 = 8;
const BL: u64 = 0x10;
const BR: u64 = 0x20;
const FLC: u64 = 0x40;
const FRC: u64 = 0x80;
const BC: u64 = 0x100;
const SL: u64 = 0x200;
const SR: u64 = 0x400;
const STEREO: u64 = FL | FR;

/// FFmpeg's default layout for a channel count (`av_channel_layout_default`).
pub fn default_mask(ch: usize) -> u64 {
    match ch {
        1 => FC,
        2 => STEREO,
        3 => STEREO | LFE,
        4 => STEREO | FC | BC,
        5 => STEREO | FC | BL | BR,
        6 => STEREO | FC | LFE | BL | BR,
        7 => STEREO | FC | BL | BR | SL | SR,
        8 => STEREO | FC | LFE | BL | BR | SL | SR,
        n => (1u64 << n.min(63)) - 1,
    }
}

/// A layout name (`mono`, `stereo`, `5.1`, `6c`, `2`) as a channel mask.
pub fn parse_layout(s: &str) -> Result<u64> {
    Ok(match s {
        "mono" => FC,
        "stereo" => STEREO,
        "2.1" => STEREO | LFE,
        "3.0" => STEREO | FC,
        "3.0(back)" => STEREO | BC,
        "4.0" => STEREO | FC | BC,
        "quad" => STEREO | BL | BR,
        "quad(side)" => STEREO | SL | SR,
        "3.1" => STEREO | FC | LFE,
        "5.0" => STEREO | FC | BL | BR,
        "5.0(side)" => STEREO | FC | SL | SR,
        "4.1" => STEREO | FC | LFE | BC,
        "5.1" => STEREO | FC | LFE | BL | BR,
        "5.1(side)" => STEREO | FC | LFE | SL | SR,
        "6.0" => STEREO | FC | BC | SL | SR,
        "6.1" => STEREO | FC | LFE | BC | SL | SR,
        "7.0" => STEREO | FC | BL | BR | SL | SR,
        "7.1" => STEREO | FC | LFE | BL | BR | SL | SR,
        v => {
            let n: usize = v.trim_end_matches('c').trim_end_matches(" channels").parse().map_err(|_| anyhow::anyhow!("unknown channel layout '{v}'"))?;
            if !(1..=64).contains(&n) {
                bail!("unknown channel layout '{v}'");
            }
            default_mask(n)
        }
    })
}

// ------------------------------------------------------------------ resampler

/// Resampler options (the `aresample` names and defaults).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    pub filter_size: usize,
    pub phase_shift: u32,
    pub linear: bool,
    pub exact_rational: bool,
    pub cutoff: f64,
    pub kaiser_beta: f64,
}

impl Default for Tuning {
    fn default() -> Tuning {
        Tuning { filter_size: 32, phase_shift: 10, linear: true, exact_rational: true, cutoff: 0.97, kaiser_beta: 9.0 }
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// Modified Bessel function of the first kind, order 0, by its power series
/// sum_k ((x/2)^k / k!)^2 (Abramowitz and Stegun 9.6.12).
fn kaiser_i0(x: f64) -> f64 {
    let half = x / 2.0;
    let (mut term, mut sum, mut k) = (1.0f64, 1.0f64, 1.0f64);
    loop {
        term *= half / k;
        let t2 = term * term;
        sum += t2;
        if t2 < sum * 1e-17 {
            return sum;
        }
        k += 1.0;
    }
}

/// The polyphase bank: `phases + 1` rows of `taps` float32 coefficients, `stride` apart.
struct Bank {
    taps: usize,
    centre: usize,
    phases: usize,
    stride: usize,
    coef: Vec<f32>,
}

impl Bank {
    fn design(in_rate: u32, out_rate: u32, t: &Tuning) -> Bank {
        let f = (t.cutoff * out_rate as f64 / in_rate as f64).min(1.0);
        let mut taps = ((t.filter_size as f64 / f).ceil() as usize).max(1);
        if taps > 1 && taps % 2 == 1 {
            taps += 1;
        }
        let g = gcd(in_rate as u64, out_rate as u64);
        let mut phases = 1usize << t.phase_shift;
        if t.exact_rational && (out_rate as u64 / g) as usize <= phases {
            phases = (out_rate as u64 / g) as usize;
        }
        let centre = (taps - 1) / 2;
        let stride = (taps + 1).div_ceil(8) * 8;
        let pi = std::f64::consts::PI;
        let row = |phase: usize| -> Vec<f64> {
            (0..taps)
                .map(|i| {
                    let x = pi * ((i as f64 - centre as f64) - phase as f64 / phases as f64) * f;
                    // Without a cutoff, phase 0 sits on the sinc's zeros: exactly 0 there.
                    let on_zero = f == 1.0 && phase == 0 && i != centre;
                    let sinc = if x == 0.0 {
                        1.0
                    } else if on_zero {
                        0.0
                    } else {
                        x.sin() / x
                    };
                    let w = 2.0 * x / (f * taps as f64 * pi);
                    sinc * kaiser_i0(t.kaiser_beta * (1.0 - w * w).max(0.0).sqrt())
                })
                .collect()
        };
        let first = row(0);
        let norm: f64 = first.iter().sum();
        let mut coef = vec![0f32; (phases + 1) * stride];
        let mut put = |phase: usize, v: &[f64]| {
            for (d, s) in coef[phase * stride..phase * stride + taps].iter_mut().zip(v) {
                *d = (s / norm) as f32;
            }
        };
        let direct = if phases % 2 == 0 { phases / 2 } else { phases - 1 };
        put(0, &first);
        for phase in 1..=direct {
            put(phase, &row(phase));
        }
        // Even banks are symmetric: phase p - k is phase k reversed.
        for phase in direct + 1..phases {
            let (src, dst) = (phases - phase, phase);
            for i in 0..taps {
                coef[dst * stride + i] = coef[src * stride + taps - 1 - i];
            }
        }
        // Phase p (read only when interpolating past the last phase): phase 0 one tap later.
        for i in (1..taps).rev() {
            coef[phases * stride + i] = coef[i - 1];
        }
        Bank { taps, centre, phases, stride, coef }
    }

    fn row(&self, phase: usize) -> &[f32] {
        &self.coef[phase * self.stride..phase * self.stride + self.taps]
    }
}

/// Dot product in float32, in order (the channel mix).
#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut s = 0f32;
    for (x, y) in a.iter().zip(b) {
        s += x * y;
    }
    s
}

/// The filter's dot product: eight float32 accumulators (tap i goes to lane i mod 8), each
/// updated with a fused multiply-add, then summed pairwise (lane l with lane l + 4, then
/// l + 2, then l + 1). This reproduces FFmpeg's output on an x86-64 CPU with AVX2 and FMA,
/// measured bit for bit with the `ffmpeg` binary.
#[inline(always)]
fn dot8(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let mut acc = [0f32; 8];
    let mut ca = a.chunks_exact(8);
    let mut cb = b.chunks_exact(8);
    for (x, y) in (&mut ca).zip(&mut cb) {
        for l in 0..8 {
            acc[l] = x[l].mul_add(y[l], acc[l]);
        }
    }
    for (l, (x, y)) in ca.remainder().iter().zip(cb.remainder()).enumerate() {
        acc[l] = x.mul_add(*y, acc[l]);
    }
    let q = [acc[0] + acc[4], acc[1] + acc[5], acc[2] + acc[6], acc[3] + acc[7]];
    (q[0] + q[2]) + (q[1] + q[3])
}

fn has_fma() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// A streaming resampler for interleaved float samples.
pub struct Resampler {
    ch: usize,
    bank: Bank,
    /// Phase increment per output sample: `inc` phases plus `frac_inc / den`.
    inc: usize,
    frac_inc: u64,
    den: u64,
    linear: bool,
    /// The CPU has AVX2 and FMA (the dot products then use them; same results).
    fma: bool,
    /// Per-channel history. Before the start these are the raw input samples; after it the
    /// reflection of the first `taps` samples comes first.
    buf: Vec<Vec<f32>>,
    started: bool,
    /// Start of the next output's window in `buf`, its phase and fractional phase.
    pos: usize,
    phase: usize,
    frac: u64,
    flushed: bool,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32, channels: usize, t: Tuning) -> Result<Resampler> {
        if in_rate == 0 || out_rate == 0 {
            bail!("resampler: invalid sample rate {in_rate} -> {out_rate}");
        }
        let bank = Bank::design(in_rate, out_rate, &t);
        let g = gcd(in_rate as u64, out_rate as u64);
        let (a, b) = (in_rate as u64 / g, out_rate as u64 / g);
        let total = a * bank.phases as u64;
        let (inc, mut frac_inc, mut den) = ((total / b) as usize, total % b, b);
        while frac_inc < (1 << 20) && den < (1 << 20) {
            frac_inc *= 2;
            den *= 2;
        }
        Ok(Resampler {
            ch: channels.max(1),
            bank,
            inc,
            frac_inc,
            den,
            linear: t.linear,
            fma: has_fma(),
            buf: vec![Vec::new(); channels.max(1)],
            started: false,
            pos: 0,
            phase: 0,
            frac: 0,
            flushed: false,
        })
    }

    /// Reflect the first samples in front of the signal and place the first window.
    fn start(&mut self) {
        let taps = self.bank.taps;
        for b in self.buf.iter_mut() {
            let mut v: Vec<f32> = (1..=taps).rev().map(|i| b[i]).collect();
            v.extend_from_slice(b);
            *b = v;
        }
        self.pos = taps - self.bank.centre;
        self.started = true;
    }

    fn produce(&mut self, out: &mut Vec<f32>) {
        #[cfg(target_arch = "x86_64")]
        if self.fma {
            // SAFETY: `fma` is set only when the CPU has AVX2 and FMA.
            unsafe { self.produce_fma(out) };
            self.trim();
            return;
        }
        self.produce_with(out);
        self.trim();
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn produce_fma(&mut self, out: &mut Vec<f32>) {
        self.produce_with(out);
    }

    #[inline(always)]
    fn produce_with(&mut self, out: &mut Vec<f32>) {
        let taps = self.bank.taps;
        let phases = self.bank.phases;
        let (inc_pos, inc_ph) = (self.inc / phases, self.inc % phases);
        let len = self.buf[0].len();
        while self.pos + taps <= len {
            let interp = self.linear && self.frac != 0;
            let w = self.frac as f32 / self.den as f32;
            let row = self.bank.row(self.phase);
            for c in 0..self.ch {
                let x = &self.buf[c][self.pos..self.pos + taps];
                let mut v = dot8(x, row);
                if interp {
                    let v2 = dot8(x, self.bank.row(self.phase + 1));
                    v += (v2 - v) * w;
                }
                out.push(v);
            }
            self.frac += self.frac_inc;
            self.pos += inc_pos;
            self.phase += inc_ph;
            if self.frac >= self.den {
                self.frac -= self.den;
                self.phase += 1;
            }
            while self.phase >= phases {
                self.phase -= phases;
                self.pos += 1;
            }
        }
    }

    fn trim(&mut self) {
        // Drop history no window will read again.
        if self.pos > 8192 {
            let cut = self.pos;
            for b in self.buf.iter_mut() {
                b.drain(..cut);
            }
            self.pos = 0;
        }
    }

    /// Feed interleaved samples; append the output samples they complete to `out`.
    pub fn push(&mut self, x: &[f32], out: &mut Vec<f32>) {
        if self.flushed {
            return;
        }
        let ch = self.ch;
        for f in x.chunks_exact(ch) {
            for (b, v) in self.buf.iter_mut().zip(f) {
                b.push(*v);
            }
        }
        if !self.started {
            if self.buf[0].len() <= self.bank.taps {
                return;
            }
            self.start();
        }
        self.produce(out);
    }

    /// End of input: reflect the end of the signal and drain.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        if self.flushed {
            return;
        }
        self.flushed = true;
        let taps = self.bank.taps;
        let len = self.buf[0].len();
        let remaining = if self.started { len.saturating_sub(self.pos) } else { len };
        let r = remaining.min(taps).div_ceil(2);
        if !self.started && len + r <= taps {
            return;
        }
        for b in self.buf.iter_mut() {
            for i in 0..r {
                let v = b[len - 1 - i];
                b.push(v);
            }
        }
        if !self.started {
            self.start();
        }
        self.produce(out);
    }
}

/// The timestamp (in 1/out_rate) of output sample `produced`, the first output sample being
/// on the first input sample (`first_pts` in `tb`).
pub fn out_pts(first_pts: i64, tb: Q, out_rate: u32, produced: i64) -> i64 {
    crate::ff::filter::rescale(first_pts, tb, Q::new(1, out_rate as i64)) + produced
}

// ------------------------------------------------------------------ channel matrix

/// The down/up-mix matrix from layout `inm` to `outm`, one row per output channel and one
/// column per input channel (each in channel-bit order). `float_out`: the output format is
/// float, so the matrix is not scaled down to full scale.
pub fn matrix(inm: u64, outm: u64, float_out: bool) -> Vec<Vec<f64>> {
    let r2 = std::f64::consts::FRAC_1_SQRT_2;
    let (centre_level, surround_level, lfe_level) = (r2, r2, 0.0);
    let mut m = [[0f64; 64]; 64];
    let has = |mask: u64, bits: u64| mask & bits == bits;
    let bit = |b: u64| b.trailing_zeros() as usize;
    for b in 0..64 {
        if inm & outm & (1u64 << b) != 0 {
            m[b][b] = 1.0;
        }
    }
    let missing = inm & !outm;
    let mut centre_gain = None;
    let mut add = |o: u64, i: u64, v: f64| m[bit(o)][bit(i)] += v;
    if missing & FC != 0 && has(outm, STEREO) {
        let v = if has(inm, STEREO) { centre_level } else { r2 };
        add(FL, FC, v);
        add(FR, FC, v);
    }
    if has(missing, STEREO) && has(outm, FC) {
        add(FC, FL, r2);
        add(FC, FR, r2);
        centre_gain = has(inm, FC).then_some(centre_level * std::f64::consts::SQRT_2);
    }
    if missing & BC != 0 {
        if has(outm, BL | BR) {
            add(BL, BC, r2);
            add(BR, BC, r2);
        } else if has(outm, SL | SR) {
            add(SL, BC, r2);
            add(SR, BC, r2);
        } else if has(outm, STEREO) {
            add(FL, BC, surround_level * r2);
            add(FR, BC, surround_level * r2);
        } else if has(outm, FC) {
            add(FC, BC, surround_level * r2);
        }
    }
    if has(missing, BL | BR) {
        if has(outm, BC) {
            add(BC, BL, r2);
            add(BC, BR, r2);
        } else if has(outm, SL | SR) {
            let v = if has(inm, SL | SR) { r2 } else { 1.0 };
            add(SL, BL, v);
            add(SR, BR, v);
        } else if has(outm, STEREO) {
            add(FL, BL, surround_level);
            add(FR, BR, surround_level);
        } else if has(outm, FC) {
            add(FC, BL, surround_level * r2);
            add(FC, BR, surround_level * r2);
        }
    }
    if has(missing, SL | SR) {
        if has(outm, BL | BR) {
            let v = if has(inm, BL | BR) { r2 } else { 1.0 };
            add(BL, SL, v);
            add(BR, SR, v);
        } else if has(outm, BC) {
            add(BC, SL, r2);
            add(BC, SR, r2);
        } else if has(outm, STEREO) {
            add(FL, SL, surround_level);
            add(FR, SR, surround_level);
        } else if has(outm, FC) {
            add(FC, SL, surround_level * r2);
            add(FC, SR, surround_level * r2);
        }
    }
    if has(missing, FLC | FRC) {
        if has(outm, STEREO) {
            add(FL, FLC, 1.0);
            add(FR, FRC, 1.0);
        } else if has(outm, FC) {
            add(FC, FLC, r2);
            add(FC, FRC, r2);
        }
    }
    if missing & LFE != 0 {
        if has(outm, FC) {
            add(FC, LFE, lfe_level);
        } else if has(outm, STEREO) {
            add(FL, LFE, lfe_level * r2);
            add(FR, LFE, lfe_level * r2);
        }
    }
    if let Some(g) = centre_gain {
        m[bit(FC)][bit(FC)] = g;
    }
    let outs: Vec<usize> = (0..64).filter(|b| outm >> b & 1 == 1).collect();
    let ins: Vec<usize> = (0..64).filter(|b| inm >> b & 1 == 1).collect();
    let mut rows: Vec<Vec<f64>> = outs.iter().map(|&o| ins.iter().map(|&i| m[o][i]).collect()).collect();
    let limit = if float_out { i32::MAX as f64 } else { 1.0 };
    let max = rows.iter().map(|r| r.iter().map(|v| v.abs()).sum::<f64>()).fold(0.0, f64::max);
    if max > limit {
        let k = max / limit;
        for v in rows.iter_mut().flatten() {
            *v /= k;
        }
    }
    rows
}

/// Apply a mixing matrix to interleaved samples with `inch` channels (float32 dot products).
pub fn mix(m: &[Vec<f64>], data: &[f32], inch: usize) -> Vec<f32> {
    let coef: Vec<Vec<f32>> = m.iter().map(|r| r.iter().map(|&v| v as f32).collect()).collect();
    let mut out = Vec::with_capacity(data.len() / inch.max(1) * m.len());
    for f in data.chunks_exact(inch.max(1)) {
        for r in &coef {
            out.push(dot(r, f));
        }
    }
    out
}

/// Round half away from zero without a library call.
#[inline]
fn round_i64(v: f32) -> i64 {
    (v + if v >= 0.0 { 0.5 } else { -0.5 }) as i64
}

/// The same mix for s16 samples without resampling, as FFmpeg does it in fixed point:
/// coefficients rounded to 1/32768, the sum rounded with +16384 and an arithmetic shift by 15.
pub fn mix_s16(m: &[Vec<f64>], data: &[f32], inch: usize) -> Vec<f32> {
    let coef: Vec<Vec<i64>> = m.iter().map(|r| r.iter().map(|&v| (v * 32768.0).round() as i64).collect()).collect();
    let mut out = Vec::with_capacity(data.len() / inch.max(1) * m.len());
    for f in data.chunks_exact(inch.max(1)) {
        for r in &coef {
            let s: i64 = r.iter().zip(f).map(|(c, x)| c * round_i64(x * 32768.0)).sum();
            out.push(((s + 16384) >> 15).clamp(-32768, 32767) as f32 / 32768.0);
        }
    }
    out
}

/// Rate and channel-count conversion of one stream to another's format (for filters with
/// several inputs), with the default resampler and matrix.
pub struct Convert {
    inch: usize,
    mtx: Option<Vec<Vec<f64>>>,
    mix_first: bool,
    rs: Option<Resampler>,
}

impl Convert {
    /// None when the formats already match.
    pub fn new(in_rate: u32, inch: usize, out_rate: u32, outch: usize, float_out: bool) -> Result<Option<Convert>> {
        if in_rate == out_rate && inch == outch {
            return Ok(None);
        }
        let mtx = (inch != outch).then(|| matrix(default_mask(inch), default_mask(outch), float_out));
        // Mix first only when it adds channels (FFmpeg's order, see `Resample` in audio.rs).
        let mix_first = outch > inch;
        let rs = if in_rate != out_rate { Some(Resampler::new(in_rate, out_rate, if mix_first { outch } else { inch }, Tuning::default())?) } else { None };
        Ok(Some(Convert { inch, mtx, mix_first, rs }))
    }

    fn run(&mut self, data: &[f32], flush: bool) -> Vec<f32> {
        let mut cur = match (&self.mtx, self.mix_first) {
            (Some(m), true) => mix(m, data, self.inch),
            _ => data.to_vec(),
        };
        if let Some(rs) = self.rs.as_mut() {
            let mut o = Vec::with_capacity(cur.len());
            rs.push(&cur, &mut o);
            if flush {
                rs.flush(&mut o);
            }
            cur = o;
        }
        if let (Some(m), false) = (&self.mtx, self.mix_first) {
            cur = mix(m, &cur, self.inch);
        }
        cur
    }

    pub fn push(&mut self, data: &[f32]) -> Vec<f32> {
        self.run(data, false)
    }

    pub fn flush(&mut self) -> Vec<f32> {
        self.run(&[], true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_follow_swr() {
        // FFmpeg 8: 96000 -> 32000, 96001 -> 32000, 96002 -> 32001, 1000 -> 333 (48k -> 16k).
        for (n, want) in [(96000usize, 32000usize), (96001, 32000), (96002, 32001), (1000, 333), (12345, 4115)] {
            let mut r = Resampler::new(48000, 16000, 1, Tuning::default()).unwrap();
            let x: Vec<f32> = (0..n).map(|i| ((i * 7919) % 1000) as f32 / 1000.0 - 0.5).collect();
            let mut out = vec![];
            for c in x.chunks(1024) {
                r.push(c, &mut out);
            }
            r.flush(&mut out);
            assert_eq!(out.len(), want, "n={n}");
        }
    }

    #[test]
    fn dc_stays_dc() {
        let mut r = Resampler::new(44100, 48000, 2, Tuning::default()).unwrap();
        let x = vec![0.25f32; 2 * 44100];
        let mut out = vec![];
        r.push(&x, &mut out);
        r.flush(&mut out);
        assert_eq!(out.len(), 2 * 48000);
        assert!(out.iter().all(|v| (v - 0.25).abs() < 1e-5));
    }

    #[test]
    fn stereo_to_mono_matrix() {
        assert_eq!(matrix(STEREO, FC, false), vec![vec![0.5, 0.5]]);
        let m = matrix(STEREO, FC, true);
        assert!((m[0][0] - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-12);
        let up = matrix(FC, STEREO, false);
        assert!((up[0][0] - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-12);
    }
}
