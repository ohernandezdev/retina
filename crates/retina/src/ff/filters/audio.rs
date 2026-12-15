//! Audio filters: framing (asetnsamples, atrim, asetpts), format (aresample, aformat) and
//! plumbing (anull, asplit, aselect, ametadata). The measurement filters live in `levels.rs`,
//! `audiostats.rs` and `ebur128.rs`.
//!
//! Behaviour matches FFmpeg's filters of the same names (used as the reference); this
//! implementation is original.

use super::super::expr::Expr;
use super::super::filter::*;
use super::super::graph::Opts;
use super::{f64_opt, int_opt};
use anyhow::{anyhow, bail, Result};

pub(super) fn ain(inputs: &[PadInfo], name: &str) -> Result<AInfo> {
    match inputs.first() {
        Some(PadInfo::A(a)) => Ok(a.clone()),
        _ => bail!("{name} needs an audio input"),
    }
}

pub(super) fn aframe(f: Frame, name: &str) -> Result<AFrame> {
    match f {
        Frame::A(a) => Ok(a),
        Frame::V(_) => bail!("{name}: video frame on an audio pad"),
    }
}

// ------------------------------------------------------------------ asetnsamples

struct ASetNSamples {
    n: usize,
    pad: bool,
    channels: usize,
    buf: Vec<f32>,
    next_pts: Option<i64>,
    tb: Q,
    rate: u32,
}

impl Filter for ASetNSamples {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "asetnsamples")?;
        self.channels = a.channels.max(1);
        // A frame is held whole: half a gigabyte of samples is far past any use.
        const MOST: usize = 1 << 27;
        if self.n.saturating_mul(self.channels) > MOST {
            bail!("asetnsamples: frames of {} samples on {} channels do not fit in memory (at most {} samples)", self.n, self.channels, MOST / self.channels);
        }
        self.tb = a.tb;
        self.rate = a.rate;
        Ok(vec![PadInfo::A(a)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let a = aframe(f, "asetnsamples")?;
        if self.next_pts.is_none() {
            self.next_pts = Some(a.pts);
        }
        self.buf.extend_from_slice(&a.data);
        let k = self.n * self.channels;
        while self.buf.len() >= k {
            let data: Vec<f32> = self.buf.drain(..k).collect();
            let pts = self.next_pts.unwrap();
            self.next_pts = Some(pts + rescale(self.n as i64, Q::new(1, self.rate as i64), self.tb));
            ctx.emit(0, Frame::A(AFrame { pts, data, channels: self.channels, meta: vec![] }));
        }
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        if !self.buf.is_empty() {
            let mut data = std::mem::take(&mut self.buf);
            if self.pad {
                data.resize(self.n * self.channels, 0.0);
            }
            ctx.emit(0, Frame::A(AFrame { pts: self.next_pts.unwrap_or(0), data, channels: self.channels, meta: vec![] }));
        }
        Ok(())
    }
}

fn make_asetnsamples(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(ASetNSamples {
        n: int_opt(o, &["n", "nb_out_samples"], 1024)?.max(1) as usize,
        pad: super::bool_opt(o, &["p", "pad"], true)?,
        channels: 1,
        buf: vec![],
        next_pts: None,
        tb: Q::new(1, 1),
        rate: 48000,
    }))
}

// ------------------------------------------------------------------ atrim (sample exact)

struct ATrim {
    start: Option<f64>,
    end: Option<f64>,
    duration: Option<f64>,
    start_sample: Option<i64>,
    end_sample: Option<i64>,
    rate: u32,
    tb: Q,
    channels: usize,
    /// Samples seen so far (for start_sample/end_sample).
    seen: i64,
    first: Option<i64>,
    finished: bool,
    finished_after: bool,
}

impl Filter for ATrim {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "atrim")?;
        self.rate = a.rate;
        self.tb = a.tb;
        self.channels = a.channels.max(1);
        Ok(vec![PadInfo::A(a)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let a = aframe(f, "atrim")?;
        if self.finished {
            return Ok(());
        }
        let n = a.samples() as i64;
        let r = self.rate as f64;
        // Sample positions in the stream's time, from the frame's pts.
        let s0 = (a.pts as f64 * self.tb.f() * r).round() as i64;
        // Several starts or ends: what any of them keeps is kept (the filter's documentation).
        let starts = [self.start.map(|st| (st * r).round() as i64 - s0), self.start_sample.map(|ss| ss - self.seen)];
        let lo = starts.into_iter().flatten().min().unwrap_or(0).clamp(0, n);
        let ends = [self.end.map(|e| (e * r).round() as i64 - s0), self.end_sample.map(|es| es - self.seen)];
        let given = ends.into_iter().flatten().max();
        let mut hi = given.map_or(n, |e| e.clamp(0, n));
        if let Some(d) = self.duration {
            // The duration counts from the first sample kept, not from a frame before start.
            if self.first.is_none() && lo < hi {
                self.first = Some(s0 + lo);
            }
            match self.first {
                Some(first) => {
                    let end = (first + (d * r).round() as i64 - s0).max(given.unwrap_or(i64::MIN));
                    if end <= n {
                        self.finished_after = true;
                    }
                    hi = end.clamp(0, n);
                }
                None => hi = lo,
            }
        }
        self.seen += n;
        if self.duration.is_none() && given.is_some_and(|e| e <= n) && hi < n || self.finished_after {
            self.finished = true;
        }
        if hi > lo {
            let c = self.channels;
            let data = a.data[lo as usize * c..hi as usize * c].to_vec();
            let pts = a.pts + rescale(lo, Q::new(1, self.rate as i64), self.tb);
            ctx.emit(0, Frame::A(AFrame { pts, data, channels: c, meta: a.meta }));
        }
        Ok(())
    }
    fn done(&self) -> bool {
        self.finished
    }
}

fn make_atrim(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let t = |k: &[&str]| -> Result<Option<f64>> { o.any(k).map(super::super::args::parse_time).transpose() };
    Ok(Box::new(ATrim {
        start: t(&["start", "starti"])?,
        end: t(&["end", "endi"])?,
        duration: t(&["duration", "durationi"])?,
        start_sample: o.get("start_sample").map(|v| v.parse()).transpose()?,
        end_sample: o.get("end_sample").map(|v| v.parse()).transpose()?,
        rate: 48000,
        tb: Q::new(1, 48000),
        channels: 1,
        seen: 0,
        first: None,
        finished: false,
        finished_after: false,
    }))
}

// ------------------------------------------------------------------ aresample / aformat

/// libswresample's conversion (see `swr.rs`): resample and mix, streaming, one output frame
/// per input frame. `float_out`: the sample format after it is float (no mix normalisation).
struct Resample {
    /// The output sample format, when one is asked for (osf, aformat sample_fmts).
    osf: Option<SampleFmt>,
    rate: Option<u32>,
    layout: Option<u64>,
    float_out: bool,
    tuning: super::swr::Tuning,
    info: Option<AInfo>,
    out: Option<AInfo>,
    rs: Option<super::swr::Resampler>,
    mtx: Option<Vec<Vec<f64>>>,
    first_pts: Option<i64>,
    produced: i64,
    /// aformat's lists: rates, layouts, formats. The input's own is kept when it is in them.
    any: Option<(Vec<u32>, Vec<u64>, Vec<SampleFmt>)>,
    /// `async`, `first_pts`: the samples follow their timestamps.
    comp: Option<Comp>,
}

/// `aresample=async=1`: a gap in the timestamps is filled with silence and an overlap is cut.
struct Comp {
    /// How far apart samples and timestamps may be, seconds.
    hard: f64,
    /// A start nearer than this to its timestamp is only relabelled, seconds.
    near: f64,
    /// `async` above 1: smaller differences are stretched away.
    gentle: bool,
    gaps: bool,
    /// Where the output starts, in samples.
    first: Option<i64>,
    /// The sample the next frame should start at.
    next: Option<i64>,
}

impl Resample {
    fn plain() -> Resample {
        Resample {
            osf: None,
            rate: None,
            layout: None,
            float_out: true,
            tuning: super::swr::Tuning::default(),
            info: None,
            out: None,
            rs: None,
            mtx: None,
            first_pts: None,
            produced: 0,
            any: None,
            comp: None,
        }
    }

    /// `a` with silence before it or samples cut from it, so that it starts where its timestamp
    /// says ([`Comp`]). None: nothing of it is left.
    fn compensate(&mut self, mut a: AFrame) -> Result<Option<AFrame>> {
        let i = self.info.as_ref().unwrap();
        let Some(c) = self.comp.as_mut() else { return Ok(Some(a)) };
        let (rate, ch) = (i.rate as f64, i.channels.max(1));
        let at = (a.pts as f64 * i.tb.f() * rate).round() as i64;
        let want = match (c.next, c.first) {
            (Some(n), _) => n,
            // first_pts counts samples at the output's rate.
            (None, Some(f)) => (f as f64 * rate / self.out.as_ref().unwrap().rate as f64).round() as i64,
            (None, None) => at,
        };
        let diff = at - want;
        let start = c.next.is_none();
        if (start && diff.abs() as f64 > c.near * rate) || (c.gaps && diff.abs() as f64 > c.hard * rate) {
            if diff > 0 {
                crate::media::reserve_check(diff as u64 * ch as u64 * 4, "the silence of a gap in the sound")?;
                a.data.splice(0..0, std::iter::repeat_n(0.0, diff as usize * ch));
            } else {
                let cut = (diff.unsigned_abs() as usize * ch).min(a.data.len());
                a.data.drain(..cut);
                if a.data.is_empty() {
                    return Ok(None);
                }
            }
        } else if !start && c.gentle && diff.abs() as f64 > 0.001 * rate {
            return Err(super::super::args::unsupported(format!(
                "aresample=async above 1: the sound is {:.1} ms from its timestamps at {:.2} s, which FFmpeg stretches away; use async=1 (gaps and overlaps only)",
                diff as f64 / rate * 1e3,
                at as f64 / rate
            )));
        } else if diff == 0 {
            c.next = Some(want + a.samples() as i64);
            return Ok(Some(a));
        }
        a.pts = rescale(want, Q::new(1, i.rate as i64), i.tb);
        c.next = Some(want + a.samples() as i64);
        Ok(Some(a))
    }

    /// Samples in the integer format asked for (`osf`, `sample_fmts`): later filters read them
    /// rounded, as FFmpeg's do.
    fn round(&self, data: &mut [f32]) {
        let s = match (self.osf, self.info.as_ref().map(|i| i.fmt)) {
            (Some(SampleFmt::S16), Some(f)) if f != SampleFmt::U8 || self.rs.is_some() || self.mtx.is_some() => 32768.0,
            (Some(SampleFmt::U8), _) => 128.0,
            _ => return,
        };
        // Between integer formats the low bits are cut, not rounded.
        let cut = self.rs.is_none() && self.mtx.is_none() && self.info.as_ref().is_some_and(|i| !i.fmt.is_float());
        for x in data {
            let v = *x as f64 * s;
            *x = ((if cut { v.floor() } else { super::rint(v) }).clamp(-s, s - 1.0) / s) as f32;
        }
    }

    fn convert(&mut self, data: &[f32], flush: bool) -> Vec<f32> {
        let mut out = self.mixed(data, flush);
        self.round(&mut out);
        out
    }

    fn mixed(&mut self, data: &[f32], flush: bool) -> Vec<f32> {
        let i = self.info.as_ref().unwrap();
        let inch = i.channels.max(1);
        let outch = self.out.as_ref().unwrap().channels;
        // FFmpeg mixes before resampling when the mix adds channels and after it when the mix
        // removes channels (measured on the ffmpeg binary: both orders are bit-exact so).
        let mix_first = outch > inch;
        if self.rs.is_none() && i.fmt == SampleFmt::S16 && self.out.as_ref().unwrap().fmt == SampleFmt::S16 {
            // s16 to s16 without resampling: FFmpeg mixes in 15-bit fixed point.
            if let Some(m) = &self.mtx {
                return super::swr::mix_s16(m, data, inch);
            }
        }
        let mut cur: Vec<f32> = match (&self.mtx, mix_first) {
            (Some(m), true) => super::swr::mix(m, data, inch),
            _ => data.to_vec(),
        };
        if let Some(rs) = self.rs.as_mut() {
            let mut o = Vec::with_capacity(cur.len());
            if !cur.is_empty() {
                rs.push(&cur, &mut o);
            }
            if flush {
                rs.flush(&mut o);
            }
            cur = o;
        }
        if let (Some(m), false) = (&self.mtx, mix_first) {
            cur = super::swr::mix(m, &cur, inch);
        }
        cur
    }
    fn emit(&mut self, data: Vec<f32>, ctx: &mut Ctx) {
        let o = self.out.clone().unwrap();
        if data.is_empty() {
            return;
        }
        let i = self.info.as_ref().unwrap();
        let pts = super::swr::out_pts(self.first_pts.unwrap_or(0), i.tb, o.rate, self.produced);
        let n = data.len() / o.channels.max(1);
        self.produced += n as i64;
        let pts = rescale(pts, Q::new(1, o.rate as i64), o.tb);
        ctx.emit(0, Frame::A(AFrame { pts, data, channels: o.channels, meta: vec![] }));
    }
}

impl Filter for Resample {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "aresample")?;
        if let Some((rates, layouts, fmts)) = &self.any {
            let many = |what: &str| super::super::args::unsupported(format!("aformat: none of the {what} is the input's; give the one to convert to"));
            if rates.len() > 1 && !rates.contains(&a.rate) {
                return Err(many("sample rates"));
            }
            if layouts.len() > 1 && !layouts.contains(&super::swr::default_mask(a.channels.max(1))) {
                return Err(many("channel layouts"));
            }
            if fmts.len() > 1 && !fmts.contains(&a.fmt) {
                return Err(many("sample formats"));
            }
        }
        let rate = self.rate.unwrap_or(a.rate);
        let inm = super::swr::default_mask(a.channels.max(1));
        let outm = self.layout.unwrap_or(inm);
        let ch = outm.count_ones() as usize;
        if outm != inm {
            self.mtx = Some(super::swr::matrix(inm, outm, self.float_out));
        }
        if rate != a.rate {
            self.rs = Some(super::swr::Resampler::new(a.rate, rate, ch.max(a.channels.max(1)), self.tuning)?);
        }
        let tb = if rate == a.rate { a.tb } else { Q::new(1, rate as i64) };
        let o = AInfo { rate, channels: ch, tb, fmt: self.osf.unwrap_or(a.fmt) };
        self.info = Some(a);
        self.out = Some(o.clone());
        Ok(vec![PadInfo::A(o)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Some(a) = self.compensate(aframe(f, "aresample")?)? else { return Ok(()) };
        if self.rs.is_none() && self.mtx.is_none() {
            let mut a = a;
            self.round(&mut a.data);
            ctx.emit(0, Frame::A(a));
            return Ok(());
        }
        if self.rs.is_none() {
            let ch = self.out.as_ref().unwrap().channels;
            let data = self.convert(&a.data, false);
            ctx.emit(0, Frame::A(AFrame { pts: a.pts, data, channels: ch, meta: a.meta }));
            return Ok(());
        }
        if self.first_pts.is_none() {
            self.first_pts = Some(a.pts);
        }
        let d = self.convert(&a.data, false);
        self.emit(d, ctx);
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        if self.rs.is_some() {
            let d = self.convert(&[], true);
            self.emit(d, ctx);
        }
        Ok(())
    }
}

/// Whether a sample format name is float (`flt`, `fltp`, `dbl`, `dblp`).
pub fn float_fmt(s: &str) -> bool {
    matches!(s, "flt" | "fltp" | "dbl" | "dblp")
}

fn make_aresample(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    // 0: the rate of the input.
    // The filter's own sample_rate wins over the resampler's.
    let osr = super::ranged_opt(o, &["osr", "out_sample_rate"], 0, 0, i32::MAX as i64)?;
    let rate = match super::ranged_opt(o, &["sample_rate"], osr, 0, i32::MAX as i64)? {
        0 => None,
        r => Some(r as u32),
    };
    let layout = match o.any(&["ochl", "out_chlayout", "out_channel_layout", "ocl"]) {
        Some(v) => Some(super::swr::parse_layout(v)?),
        None => o.any(&["och", "out_channel_count"]).map(|v| v.parse::<usize>().map(super::swr::default_mask)).transpose()?,
    };
    let t = super::swr::Tuning {
        filter_size: int_opt(o, &["filter_size"], 32)?.clamp(1, 1024) as usize,
        phase_shift: int_opt(o, &["phase_shift"], 10)?.clamp(0, 24) as u32,
        linear: super::bool_opt(o, &["linear_interp"], true)?,
        exact_rational: super::bool_opt(o, &["exact_rational"], true)?,
        cutoff: f64_opt(o, &["cutoff"], 0.97)?,
        kaiser_beta: f64_opt(o, &["kaiser_beta"], 9.0)?,
    };
    // The output format decides whether swr normalises its mix (float formats do not).
    let osf = o.any(&["osf", "out_sample_fmt"]).filter(|v| *v != "none").map(sample_fmt).transpose()?;
    let float_out = osf.is_none_or(|f| f.is_float());
    let swr = "Retina resamples as libswresample's own resampler does";
    super::only(o, &["resampler"], &["swr", "0"], swr)?;
    super::only(o, &["filter_type"], &["kaiser", "2"], "only the Kaiser window is implemented")?;
    super::only(o, &["dither_method"], &["none", "0"], "dither of the samples is not implemented")?;
    super::only(o, &["matrix_encoding"], &["none", "0"], "surround-encoded mixes are not implemented")?;
    // Only soxr reads these two.
    let _ = (o.get("precision"), o.get("cheby"));
    let sync = f64_opt(o, &["async"], 0.0)?;
    let comp = if sync != 0.0 || o.get("first_pts").is_some() {
        let hard = f64_opt(o, &["min_hard_comp"], 0.1)?;
        Some(Comp {
            hard,
            near: f64_opt(o, &["min_comp"], 0.001)?,
            gentle: sync.abs() > 1.0,
            gaps: sync != 0.0,
            first: o.get("first_pts").map(Expr::constant).transpose()?.map(|v| v as i64),
            next: None,
        })
    } else {
        // They tune -async, which is off.
        let _ = o.get("min_hard_comp");
        None
    };
    if comp.as_ref().is_some_and(|c| c.gentle) {
        // Stretching between gaps: the two that set how much.
        super::only(o, &["comp_duration"], &["1"], "how fast the sound is stretched cannot be chosen")?;
    } else {
        let _ = (o.get("comp_duration"), o.get("max_soft_comp"), o.get("min_comp"));
    }
    Ok(Box::new(Resample { osf, rate, layout, float_out, tuning: t, comp, ..Resample::plain() }))
}

pub fn layout_channels(s: &str) -> Result<usize> {
    Ok(super::swr::parse_layout(s)?.count_ones() as usize)
}

/// The values of a `a|b|c` list.
fn choices<T>(o: &Opts, keys: &[&str], parse: impl Fn(&str) -> Result<T>) -> Result<Vec<T>> {
    o.any(keys).map_or(Ok(vec![]), |v| v.split(['|', ',']).filter(|s| !s.is_empty()).map(parse).collect())
}

fn make_aformat(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let rates = choices(o, &["sample_rates", "r"], |v| v.parse::<u32>().map_err(|_| anyhow!("invalid sample rate '{v}'")))?;
    let layouts = choices(o, &["channel_layouts", "cl"], super::swr::parse_layout)?;
    let fmts = choices(o, &["sample_fmts", "f"], sample_fmt)?;
    let one = |v: &[u32]| if let [r] = v { Some(*r) } else { None };
    let osf = if let [f] = fmts[..] { Some(f) } else { None };
    Ok(Box::new(Resample {
        osf,
        rate: one(&rates),
        layout: if let [l] = layouts[..] { Some(l) } else { None },
        float_out: osf.is_none_or(|f| f.is_float()),
        any: Some((rates, layouts, fmts)),
        ..Resample::plain()
    }))
}

/// A sample format Retina holds as it is (s64 is read as 32-bit integers).
fn sample_fmt(v: &str) -> Result<SampleFmt> {
    match (v, SampleFmt::parse(v)) {
        ("s64" | "s64p", _) => Err(super::super::args::unsupported("sample format s64 is not supported (s32, flt and dbl are)")),
        (_, Some(f)) => Ok(f),
        _ => bail!("unknown sample format '{v}'"),
    }
}

fn make_ametadata(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    super::detect::make_metadata_media(o, Media::Audio)
}

pub static FILTERS: &[FilterDef] = &[
    FilterDef {
        name: "volumedetect",
        help: "log mean and max volume and a histogram",
        shorthand: &[],
        options: &[],
        pads: "A->A",
        make: super::levels::make_volumedetect,
    },
    FilterDef {
        name: "silencedetect",
        help: "log silences (n=-50dB:d=0.3, mono)",
        shorthand: &[],
        options: &["n", "noise", "d", "duration", "m", "mono"],
        pads: "A->A",
        make: super::levels::make_silencedetect,
    },
    FilterDef {
        name: "astats",
        help: "audio statistics (FFmpeg's full set); metadata=1:reset=N for per-frame lavfi.astats.* values",
        shorthand: &[],
        options: &["length", "metadata", "reset", "measure_perchannel", "measure_overall"],
        pads: "A->A",
        make: super::audiostats::make_astats,
    },
    FilterDef {
        name: "asetnsamples",
        help: "re-frame audio to n samples per frame (p=0: no padding)",
        shorthand: &[],
        options: &["n", "nb_out_samples", "p", "pad"],
        pads: "A->A",
        make: make_asetnsamples,
    },
    FilterDef {
        name: "ametadata",
        help: "print or select frame metadata (mode=print:key=...:file=...)",
        shorthand: &["mode", "key", "value", "function", "expr", "file", "direct"],
        options: &["mode", "key", "value", "function", "expr", "file", "direct"],
        pads: "A->A",
        make: make_ametadata,
    },
    FilterDef {
        name: "atrim",
        help: "keep a time or sample range, to the sample",
        shorthand: &["start", "end"],
        options: &["start", "end", "starti", "endi", "duration", "durationi", "start_sample", "end_sample"],
        pads: "A->A",
        make: make_atrim,
    },
    FilterDef {
        name: "asetpts",
        help: "rewrite timestamps (PTS-STARTPTS)",
        shorthand: &["expr"],
        options: &["expr"],
        pads: "A->A",
        make: super::video::make_asetpts,
    },
    FilterDef {
        name: "aselect",
        help: "keep audio frames where the expression is non-zero",
        shorthand: &["expr", "outputs"],
        options: &["expr", "e", "outputs", "n"],
        pads: "A->A",
        make: super::video::make_select_a,
    },
    FilterDef {
        name: "aresample",
        help: "resample and mix as swr does (sample_rate, ochl, osf, filter_size, cutoff)",
        shorthand: &["sample_rate"],
        options: &[
            "sample_rate",
            "osr",
            "out_sample_rate",
            "ochl",
            "out_chlayout",
            "out_channel_layout",
            "resampler",
            "async",
            "first_pts",
            "osf",
            "out_sample_fmt",
            "dither_method",
            "ocl",
            "och",
            "out_channel_count",
            "filter_size",
            "phase_shift",
            "linear_interp",
            "exact_rational",
            "cutoff",
            "kaiser_beta",
            "filter_type",
            "precision",
            "cheby",
            "matrix_encoding",
            "min_comp",
            "min_hard_comp",
            "comp_duration",
            "max_soft_comp",
        ],
        pads: "A->A",
        make: make_aresample,
    },
    FilterDef {
        name: "aformat",
        help: "set sample rate and channel layout (sample_rates, channel_layouts)",
        shorthand: &["sample_fmts", "sample_rates", "channel_layouts"],
        options: &["sample_fmts", "f", "sample_rates", "r", "channel_layouts", "cl"],
        pads: "A->A",
        make: make_aformat,
    },
    FilterDef { name: "anull", help: "pass audio through", shorthand: &[], options: &[], pads: "A->A", make: super::video::make_anull },
    FilterDef { name: "acopy", help: "pass audio through", shorthand: &[], options: &[], pads: "A->A", make: super::video::make_anull },
    FilterDef {
        name: "asplit",
        help: "copy the stream to several outputs",
        shorthand: &["outputs"],
        options: &["outputs"],
        pads: "A->AA",
        make: super::video::make_asplit,
    },
];

/// Whether FFmpeg would hand an output's audio encoder float samples (which decides whether
/// swr normalises a channel mix): the codec asked for, else the format's default codec.
pub fn output_sample_float(o: &crate::ff::args::Output) -> bool {
    let codec = o.codecs.iter().rev().find(|(s, _)| s.is_empty() || s.starts_with('a')).map(|(_, c)| c.as_str());
    if let Some(c) = codec {
        if c.starts_with("pcm_") {
            return c.starts_with("pcm_f");
        }
        return !matches!(c, "flac" | "alac" | "copy");
    }
    let ext = o.path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let fmt = o.format.as_deref().unwrap_or(ext.as_str());
    !matches!(fmt, "wav" | "null" | "flac" | "s16le" | "aiff" | "-" | "pipe")
}
