//! volumedetect and silencedetect: level measurements reported in FFmpeg's log lines.
//!
//! Checked the logs and `lavfi.silence_*` metadata against the `ffmpeg` binary.

use super::super::filter::*;
use super::super::graph::Opts;
use super::audio::{aframe, ain};
use super::{amplitude, bool_opt};
use anyhow::Result;
use serde_json::json;

// ------------------------------------------------------------------ volumedetect

/// The level of a power `p` (a squared s16 value) in dB below 2^30, capped at 91 for 0.
fn db_below_full(p: f64) -> f64 {
    if p > 0.0 {
        -10.0 * (p / (1u64 << 30) as f64).log10()
    } else {
        91.0
    }
}

struct VolumeDetect {
    /// Counts of every s16 value, indexed by value + 32768.
    hist: Vec<u64>,
}

impl VolumeDetect {
    fn add(&mut self, data: &[f32]) {
        for &x in data {
            let v = super::rint(x as f64 * 32768.0).clamp(-32768.0, 32767.0) as i32;
            self.hist[(v + 32768) as usize] += 1;
        }
    }

    /// The report lines, without the instance prefix.
    fn report(&self) -> (Vec<String>, Option<serde_json::Value>) {
        let n: u64 = self.hist.iter().sum();
        let mut lines = vec![format!("n_samples: {n}")];
        if n == 0 {
            return (lines, None);
        }
        // Long inputs: scale the counts down so the power sum cannot overflow.
        let big = n >> 33;
        let shift = if big == 0 { 0 } else { 63 - big.leading_zeros() };
        let (mut num, mut den) = (0u128, 0u128);
        for (i, &c) in self.hist.iter().enumerate() {
            let c = (c >> shift) as u128;
            let v = i as i64 - 32768;
            num += (v * v) as u128 * c;
            den += c;
        }
        let power = if den == 0 { 0 } else { (num + den / 2) / den };
        let mean = -db_below_full(power as f64);
        let peak = (0..=32768i64).rev().find(|&v| (v <= 32767 && self.hist[(v + 32768) as usize] > 0) || self.hist[(32768 - v) as usize] > 0).unwrap_or(0);
        let max = -db_below_full((peak * peak) as f64);
        lines.push(format!("mean_volume: {mean:.1} dB"));
        lines.push(format!("max_volume: {max:.1} dB"));
        let mut bins = [0u64; 92];
        for (i, &c) in self.hist.iter().enumerate() {
            if c > 0 {
                let v = i as i64 - 32768;
                bins[db_below_full((v * v) as f64) as usize] += c;
            }
        }
        if let Some(first) = bins.iter().position(|&c| c > 0) {
            let mut shown = 0;
            for (i, &c) in bins.iter().enumerate().skip(first) {
                if shown >= n / 1000 {
                    break;
                }
                lines.push(format!("histogram_{i}db: {c}"));
                shown += c;
            }
        }
        let ev = json!({"filter": "volumedetect", "n_samples": n, "mean_volume_db": mean, "max_volume_db": max});
        (lines, Some(ev))
    }
}

impl Filter for VolumeDetect {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        Ok(vec![PadInfo::A(ain(inputs, "volumedetect")?)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let a = aframe(f, "volumedetect")?;
        self.add(&a.data);
        ctx.emit(0, Frame::A(a));
        Ok(())
    }
    fn finish(&mut self, ctx: &mut Ctx) -> Result<()> {
        let (lines, ev) = self.report();
        for l in lines {
            ctx.info(&l);
        }
        if let Some(e) = ev {
            ctx.event(e);
        }
        Ok(())
    }
}

pub fn make_volumedetect(_: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(VolumeDetect { hist: vec![0; 65536] }))
}

// ------------------------------------------------------------------ silencedetect

struct SilenceDetect {
    noise: f64,
    /// Integer formats compare the integer sample with trunc(noise * full scale), where full
    /// scale is 32767 (or 2^31 - 1); this is (scale of the frames' -1..1 samples, threshold).
    integer: Option<(f64, f64)>,
    dur_us: i64,
    mono: bool,
    rate: u32,
    ch: usize,
    tb: Q,
    /// Consecutive silent samples per bucket (one bucket, or one per channel with mono).
    run: Vec<i64>,
    /// The open silence's start per bucket, in the time base.
    open: Vec<Option<i64>>,
    /// The end of the last frame, in the time base.
    end_ts: Option<i64>,
}

impl SilenceDetect {
    fn prefix(&self, b: usize) -> String {
        if self.mono {
            format!("channel: {b} | ")
        } else {
            String::new()
        }
    }

    fn key(&self, name: &str, b: usize) -> String {
        if self.mono {
            format!("lavfi.{name}.{}", b + 1)
        } else {
            format!("lavfi.{name}")
        }
    }

    fn close(&mut self, b: usize, at: i64, meta: &mut Vec<(String, String)>, ctx: &mut Ctx) {
        let Some(start) = self.open[b].take() else { return };
        let (end, dur) = (ts_str(at, self.tb), ts_str(at - start, self.tb));
        ctx.info_class(&format!("{}silence_end: {end} | silence_duration: {dur}", self.prefix(b)));
        super::meta_set(meta, self.key("silence_end", b), end);
        super::meta_set(meta, self.key("silence_duration", b), dur);
        let t = self.tb.f();
        let mut ev = json!({"filter": "silencedetect", "silence_end": at as f64 * t, "silence_duration": (at - start) as f64 * t});
        if self.mono {
            ev["channel"] = json!(b);
        }
        ctx.event(ev);
    }
}

impl Filter for SilenceDetect {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "silencedetect")?;
        self.rate = a.rate;
        self.ch = a.channels.max(1);
        self.tb = a.tb;
        self.integer = match a.fmt {
            SampleFmt::U8 | SampleFmt::S16 => Some((32768.0, (self.noise * 32767.0).trunc())),
            SampleFmt::S32 => Some((2147483648.0, (self.noise * 2147483647.0).trunc())),
            SampleFmt::Flt | SampleFmt::Dbl => None,
        };
        let buckets = if self.mono { self.ch } else { 1 };
        self.run = vec![0; buckets];
        self.open = vec![None; buckets];
        Ok(vec![PadInfo::A(a)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut a = aframe(f, "silencedetect")?;
        let ch = a.channels.max(1);
        if ch != self.ch {
            self.ch = ch;
            let buckets = if self.mono { ch } else { 1 };
            self.run.resize(buckets, 0);
            self.open.resize(buckets, None);
        }
        let buckets = self.run.len();
        let per_bucket = rescale(self.dur_us, Q::new(1, 1_000_000), Q::new(1, self.rate as i64));
        let need = if self.mono { per_bucket } else { per_bucket * ch as i64 };
        let (rate_q, tb) = (Q::new(1, self.rate as i64), self.tb);
        let to_tb = |samples: i64| rescale(samples, rate_q, tb);
        let mut meta = std::mem::take(&mut a.meta);
        let (scale, limit, round) = match self.integer {
            Some((scale, thr)) => (scale, thr, true),
            None => (1.0, self.noise, false),
        };
        let mut b = buckets - 1;
        for (i, &x) in a.data.iter().enumerate() {
            b += 1;
            if b == buckets {
                b = 0;
            }
            let v = x as f64 * scale;
            let v = if round { super::rint(v) } else { v };
            if -limit < v && v < limit {
                self.run[b] += 1;
                if self.run[b] >= need && self.open[b].is_none() {
                    let off = (i / ch) as i64 + 1 - need * buckets as i64 / ch as i64;
                    let start = a.pts + to_tb(off);
                    self.open[b] = Some(start);
                    let s = ts_str(start, self.tb);
                    ctx.info_class(&format!("{}silence_start: {s}", self.prefix(b)));
                    super::meta_set(&mut meta, self.key("silence_start", b), s);
                    let mut ev = json!({"filter": "silencedetect", "silence_start": start as f64 * self.tb.f()});
                    if self.mono {
                        ev["channel"] = json!(b);
                    }
                    ctx.event(ev);
                }
            } else {
                if self.open[b].is_some() {
                    let at = a.pts + to_tb((i / ch) as i64);
                    self.close(b, at, &mut meta, ctx);
                }
                self.run[b] = 0;
            }
        }
        self.end_ts = Some(a.pts + to_tb(a.samples() as i64));
        a.meta = meta;
        ctx.emit(0, Frame::A(a));
        Ok(())
    }
    fn finish(&mut self, ctx: &mut Ctx) -> Result<()> {
        if let Some(end) = self.end_ts {
            let mut meta = vec![];
            for b in 0..self.open.len() {
                self.close(b, end, &mut meta, ctx);
            }
        }
        Ok(())
    }
}

pub fn make_silencedetect(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let noise = match o.any(&["noise", "n"]) {
        Some(v) => amplitude(v)?,
        None => 0.001,
    };
    let dur_us = match o.any(&["duration", "d"]) {
        Some(v) => (super::super::args::parse_time(v)? * 1e6).round() as i64,
        None => 2_000_000,
    };
    Ok(Box::new(SilenceDetect {
        noise,
        integer: None,
        dur_us,
        mono: bool_opt(o, &["mono", "m"], false)?,
        rate: 0,
        ch: 1,
        tb: Q::new(1, 1),
        run: vec![],
        open: vec![],
        end_ts: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_scale_is_zero_db() {
        assert_eq!(db_below_full((32768u64 * 32768) as f64), 0.0);
        assert_eq!(db_below_full(0.0), 91.0);
    }

    #[test]
    fn report_of_a_square_wave() {
        let mut v = VolumeDetect { hist: vec![0; 65536] };
        // Half-scale square wave: 16384 = -6.02 dB.
        let data: Vec<f32> = (0..4800).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }).collect();
        v.add(&data);
        let (lines, _) = v.report();
        assert_eq!(lines[0], "n_samples: 4800");
        assert_eq!(lines[1], "mean_volume: -6.0 dB");
        assert_eq!(lines[2], "max_volume: -6.0 dB");
        assert_eq!(lines[3], "histogram_6db: 4800");
    }

    /// Long inputs lose the low bits of their counts. Measured on FFmpeg 8.0.1's binary (black
    /// box): `reps` samples of each of the 65,536 s16 values, then zeros up to `n` samples in a
    /// sparse s16le file, `ffmpeg -f s16le -ar 192000 -ac 8 -i v.raw -af volumedetect -f null -`.
    /// The mean falls to the -91 dB of silence exactly where the values' counts become 0:
    /// one bit is dropped from 2^34 samples on, two from 2^35, three from 2^36.
    #[test]
    fn count_shift_at_the_measured_boundaries() {
        for (n, reps, mean) in [
            (1u64 << 30, 1u64, "-46.9"),
            ((1 << 33) - 8, 1, "-55.9"),
            (1 << 33, 1, "-55.9"),
            ((1 << 33) + 8, 1, "-55.9"),
            ((1 << 34) - 8, 1, "-59.0"),
            (1 << 34, 1, "-91.0"),
            (1 << 34, 2, "-55.9"),
            (1 << 34, 3, "-55.9"),
            ((1 << 35) - 8, 3, "-59.0"),
            (1 << 35, 3, "-91.0"),
            (1 << 35, 4, "-55.9"),
            (1 << 35, 5, "-55.9"),
            ((1 << 36) - 8, 7, "-59.0"),
            (1 << 36, 7, "-91.0"),
            (1 << 36, 8, "-55.9"),
        ] {
            let mut v = VolumeDetect { hist: vec![reps; 65536] };
            v.hist[32768] += n - 65536 * reps;
            let (lines, _) = v.report();
            assert_eq!(lines[0], format!("n_samples: {n}"));
            assert_eq!(lines[1], format!("mean_volume: {mean} dB"), "{n} samples, {reps} of each value");
            assert_eq!(lines[2], "max_volume: 0.0 dB");
        }
    }
}
