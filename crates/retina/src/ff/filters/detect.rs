//! Video detectors with FFmpeg's log lines: blackdetect, scdet, freezedetect, signalstats,
//! metadata (print/select). Each also reports structured events to `-retina_json`.
//!
//! Log and metadata values are checked against the `ffmpeg` binary.

use super::super::filter::*;
use super::super::graph::Opts;
use super::{amplitude, f64_opt, int_opt, to_yuv};
use anyhow::{bail, Result};
use serde_json::json;

fn vin(inputs: &[PadInfo], name: &str) -> Result<VInfo> {
    match inputs.first() {
        Some(PadInfo::V(v)) => Ok(v.clone()),
        _ => bail!("{name} needs a video input"),
    }
}

fn planes(img: &Img, full: bool, m: u32) -> crate::media::frame::Yuv {
    match img {
        Img::Yuv(y) => y.clone(),
        o => to_yuv(o, full, m),
    }
}

// ------------------------------------------------------------------ blackdetect

struct BlackDetect {
    min_dur: f64,
    pic_th: f64,
    pix_th: f64,
    tb: Q,
    full: bool,
    started: bool,
    start: i64,
    last_pts: i64,
    info: Option<VInfo>,
}

impl BlackDetect {
    fn check_end(&self, end: i64, ctx: &mut Ctx) {
        let min = (self.min_dur / self.tb.f()) as i64;
        if end - self.start >= min {
            ctx.info_class(&format!(
                "black_start:{} black_end:{} black_duration:{}",
                ts_str(self.start, self.tb),
                ts_str(end, self.tb),
                ts_str(end - self.start, self.tb)
            ));
            ctx.event(json!({"filter":"blackdetect","black_start":self.start as f64*self.tb.f(),"black_end":end as f64*self.tb.f(),"black_duration":(end-self.start) as f64*self.tb.f()}));
        }
    }
}

impl Filter for BlackDetect {
    fn reads_luma_only(&self) -> bool {
        true
    }
    fn one_to_one(&self) -> bool {
        true
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vin(inputs, "blackdetect")?;
        self.tb = v.tb;
        self.full = v.full_range;
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Frame::V(mut v) = f else { bail!("blackdetect: audio frame") };
        let th: i32 = if self.full { (self.pix_th * 255.0) as i32 } else { (16.0 + self.pix_th * 219.0) as i32 };
        let count = match &v.img {
            Img::Yuv(y) => y.y.iter().filter(|&&p| p as i32 <= th).count(),
            Img::Packed { pix: Pix::Gray, data, .. } => data.iter().filter(|&&p| p as i32 <= th).count(),
            o => {
                let i = self.info.as_ref().unwrap();
                planes(o, i.full_range, i.matrix).y.iter().filter(|&&p| p as i32 <= th).count()
            }
        };
        let ratio = count as f64 / (v.img.w() * v.img.h()).max(1) as f64;
        if ratio >= self.pic_th {
            if !self.started {
                self.started = true;
                self.start = v.pts;
                v.meta.push(("lavfi.black_start".into(), ts_str(v.pts, self.tb)));
            }
        } else if self.started {
            self.started = false;
            self.check_end(v.pts, ctx);
            v.meta.push(("lavfi.black_end".into(), ts_str(v.pts, self.tb)));
        }
        self.last_pts = v.pts;
        ctx.emit(0, Frame::V(v));
        Ok(())
    }
    fn finish(&mut self, ctx: &mut Ctx) -> Result<()> {
        if self.started {
            // FFmpeg ends an open black span at the last frame's start.
            self.check_end(self.last_pts, ctx);
            self.started = false;
        }
        Ok(())
    }
}

fn make_blackdetect(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    super::only(o, &["alpha"], &["0", "false"], "blackdetect: the alpha channel is not looked at")?;
    Ok(Box::new(BlackDetect {
        min_dur: f64_opt(o, &["d", "black_min_duration"], 2.0)?,
        pic_th: f64_opt(o, &["pic_th", "picture_black_ratio_th"], 0.98)?,
        pix_th: f64_opt(o, &["pix_th", "pixel_black_th"], 0.10)?,
        tb: Q::new(1, 1),
        full: false,
        started: false,
        start: 0,
        last_pts: 0,
        info: None,
    }))
}

// ------------------------------------------------------------------ cropdetect

/// `cropdetect` (mode=black), written from FFmpeg's user documentation, black-box runs of the
/// `ffmpeg` binary: the bounding box of the lines whose mean
/// level is above the limit, widened over the frames since the last reset, then rounded.
struct CropDetect {
    limit: f64,
    round: i64,
    reset: i64,
    max_outliers: i64,
    /// Frames seen, starting at −skip.
    counter: i64,
    /// (x1, y1, x2, y2).
    bbox: [i64; 4],
    tb: Q,
    info: Option<VInfo>,
}

/// One picture's first plane as cropdetect reads it: `bpp` bytes per pixel, of which the first
/// `used` count (1 for luma or gray, 3 for the colour bytes of RGB/RGBA).
struct Lines<'a> {
    data: &'a [u8],
    w: usize,
    h: usize,
    stride: usize,
    bpp: usize,
    used: usize,
}

impl Lines<'_> {
    fn row(&self, y: usize) -> u64 {
        let line = &self.data[y * self.stride..y * self.stride + self.w * self.bpp];
        let sum: u64 = if self.bpp == 1 {
            line.iter().map(|&b| b as u64).sum()
        } else {
            line.chunks_exact(self.bpp).map(|p| p[..self.used].iter().map(|&b| b as u64).sum::<u64>()).sum()
        };
        sum / (self.w * self.used) as u64
    }
    fn col(&self, x: usize) -> u64 {
        let mut sum = 0u64;
        for y in 0..self.h {
            let p = y * self.stride + x * self.bpp;
            sum += self.data[p..p + self.used].iter().map(|&b| b as u64).sum::<u64>();
        }
        sum / (self.h * self.used) as u64
    }
}

/// Walk lines from `start` by `step` while `go` holds; the edge is the line after the last
/// line at or under the limit once more than `max_out` lines above it were met. None when the
/// walk ends first.
fn crop_edge(value: impl Fn(i64) -> u64, start: i64, step: i64, go: impl Fn(i64) -> bool, limit: u64, max_out: i64) -> Option<i64> {
    let (mut line, mut edge, mut over) = (start, start, 0i64);
    while go(line) {
        if value(line) > limit {
            over += 1;
            if over > max_out {
                return Some(edge);
            }
        } else {
            edge = line + step;
        }
        line += step;
    }
    None
}

impl Filter for CropDetect {
    fn reads_luma_only(&self) -> bool {
        true
    }
    fn one_to_one(&self) -> bool {
        true
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vin(inputs, "cropdetect")?;
        self.tb = v.tb;
        self.bbox = [v.w as i64 - 1, v.h as i64 - 1, 0, 0];
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Frame::V(mut v) = f else { bail!("cropdetect: audio frame") };
        self.counter += 1;
        if self.counter <= 0 {
            ctx.emit(0, Frame::V(v));
            return Ok(());
        }
        let (w, h) = (v.img.w(), v.img.h());
        if self.reset > 0 && self.counter > self.reset {
            self.bbox = [w as i64 - 1, h as i64 - 1, 0, 0];
            self.counter = 1;
        }
        let lim = if self.limit < 1.0 { self.limit * 255.0 } else { self.limit }.round_ties_even();
        let lim = lim.max(0.0) as u64;
        let converted;
        let lines = match &v.img {
            Img::Yuv(y) => Lines { data: &y.y, w, h, stride: w, bpp: 1, used: 1 },
            Img::Packed { pix: Pix::Gray, data, .. } => Lines { data, w, h, stride: w, bpp: 1, used: 1 },
            Img::Packed { pix: Pix::Rgb24, data, .. } => Lines { data, w, h, stride: w * 3, bpp: 3, used: 3 },
            Img::Packed { pix: Pix::Rgba, data, .. } => Lines { data, w, h, stride: w * 4, bpp: 4, used: 3 },
            o => {
                let i = self.info.as_ref().unwrap();
                converted = planes(o, i.full_range, i.matrix);
                Lines { data: &converted.y, w, h, stride: w, bpp: 1, used: 1 }
            }
        };
        let (wi, hi, mo) = (w as i64, h as i64, self.max_outliers);
        let [mut x1, mut y1, mut x2, mut y2] = self.bbox;
        if let Some(e) = crop_edge(|l| lines.row(l as usize), 0, 1, |l| l < y1, lim, mo) {
            y1 = e;
        }
        if let Some(e) = crop_edge(|l| lines.row(l as usize), hi - 1, -1, |l| l > y2.max(y1), lim, mo) {
            y2 = e;
        }
        if let Some(e) = crop_edge(|l| lines.col(l as usize), 0, 1, |l| l < x1, lim, mo) {
            x1 = e;
        }
        if let Some(e) = crop_edge(|l| lines.col(l as usize), wi - 1, -1, |l| l > x2.max(x1), lim, mo) {
            x2 = e;
        }
        self.bbox = [x1, y1, x2, y2];
        if self.round <= 1 {
            self.round = 16;
        }
        if self.round % 2 != 0 {
            self.round *= 2;
        }
        let r = self.round;
        let mut x = (x1 + 1) & !1;
        let mut y = (y1 + 1) & !1;
        let mut cw = x2 - x + 1;
        let mut ch = y2 - y + 1;
        let s = cw % r;
        cw -= s;
        x += (s / 2 + 1) & !1;
        let s = ch % r;
        ch -= s;
        y += (s / 2 + 1) & !1;
        let limit = format!("{:.6}", self.limit);
        for (k, val) in [("x1", x1), ("x2", x2), ("y1", y1), ("y2", y2), ("w", cw), ("h", ch), ("x", x), ("y", y)] {
            v.meta.push((format!("lavfi.cropdetect.{k}"), val.to_string()));
        }
        v.meta.push(("lavfi.cropdetect.limit".into(), limit.clone()));
        let t = v.pts as f64 * self.tb.f();
        ctx.info(&format!("x1:{x1} x2:{x2} y1:{y1} y2:{y2} w:{cw} h:{ch} x:{x} y:{y} pts:{} t:{t:.6} limit:{limit} crop={cw}:{ch}:{x}:{y}", v.pts));
        ctx.event(json!({"filter":"cropdetect","pts_time":t,"w":cw,"h":ch,"x":x,"y":y}));
        ctx.emit(0, Frame::V(v));
        Ok(())
    }
}

fn make_cropdetect(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    match o.any(&["mode"]) {
        None | Some("black" | "0") => {}
        Some("mvedges" | "1") => return Err(super::super::args::unsupported("cropdetect: mode=mvedges (motion vectors) is not supported")),
        Some(m) => bail!("cropdetect: invalid mode '{m}'"),
    }
    Ok(Box::new(CropDetect {
        limit: f64_opt(o, &["limit"], 24.0 / 255.0)?,
        round: int_opt(o, &["round"], 16)?,
        reset: int_opt(o, &["reset", "reset_count"], 0)?,
        max_outliers: int_opt(o, &["max_outliers"], 0)?,
        counter: -int_opt(o, &["skip"], 2)?,
        bbox: [0; 4],
        tb: Q::new(1, 1),
        info: None,
    }))
}

// ------------------------------------------------------------------ scdet

struct ScDet {
    threshold: f64,
    pass: bool,
    tb: Q,
    prev: Option<(usize, usize, Vec<u8>)>,
    prev_mafd: f64,
    info: Option<VInfo>,
}

impl Filter for ScDet {
    fn reads_luma_only(&self) -> bool {
        true
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vin(inputs, "scdet")?;
        self.tb = v.tb;
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Frame::V(mut v) = f else { bail!("scdet: audio frame") };
        let cur = match &v.img {
            Img::Yuv(y) => y.y.clone(),
            Img::Packed { pix: Pix::Gray, data, .. } => data.clone(),
            o => {
                let i = self.info.as_ref().unwrap();
                planes(o, i.full_range, i.matrix).y
            }
        };
        let dims = (v.img.w(), v.img.h());
        let mut score = 0.0;
        if let Some((w, h, prev)) = &self.prev {
            if (*w, *h) == dims {
                // Same measure as select's scene score, on a 0-100 scale.
                let mafd = super::video::scene_mafd(prev, &cur) * 100.0 / 256.0;
                let diff = (mafd - self.prev_mafd).abs();
                score = mafd.min(diff).clamp(0.0, 100.0);
                self.prev_mafd = mafd;
            }
        }
        self.prev = Some((dims.0, dims.1, cur));
        v.meta.push(("lavfi.scd.mafd".into(), format!("{:.3}", self.prev_mafd)));
        v.meta.push(("lavfi.scd.score".into(), format!("{score:.3}")));
        if score >= self.threshold {
            let t = ts_str(v.pts, self.tb);
            ctx.info_class(&format!("lavfi.scd.score: {score:.3}, lavfi.scd.time: {t}"));
            ctx.event(json!({"filter":"scdet","score":score,"time":v.pts as f64*self.tb.f()}));
            v.meta.push(("lavfi.scd.time".into(), t));
            ctx.emit(0, Frame::V(v));
        } else if !self.pass {
            ctx.emit(0, Frame::V(v));
        }
        Ok(())
    }
}

fn make_scdet(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(ScDet {
        threshold: f64_opt(o, &["threshold", "t"], 10.0)?,
        pass: super::bool_opt(o, &["sc_pass", "s"], false)?,
        tb: Q::new(1, 1),
        prev: None,
        prev_mafd: 0.0,
        info: None,
    }))
}

// ------------------------------------------------------------------ freezedetect

struct FreezeDetect {
    noise: f64,
    duration: f64,
    tb: Q,
    reference: Option<VFrame>,
    frozen: bool,
    info: Option<VInfo>,
}

fn frozen_against(a: &crate::media::frame::Yuv, b: &crate::media::frame::Yuv, noise: f64) -> bool {
    if (a.w, a.h) != (b.w, b.h) {
        return false;
    }
    let sad = |x: &[u8], y: &[u8]| -> u64 { x.iter().zip(y).map(|(p, q)| (*p as i32 - *q as i32).unsigned_abs() as u64).sum() };
    let s = sad(&a.y, &b.y) + sad(&a.u, &b.u) + sad(&a.v, &b.v);
    let count = (a.y.len() + a.u.len() + a.v.len()) as f64;
    s as f64 / count / 256.0 <= noise
}

impl Filter for FreezeDetect {
    fn one_to_one(&self) -> bool {
        true
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vin(inputs, "freezedetect")?;
        self.tb = v.tb;
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Frame::V(mut v) = f else { bail!("freezedetect: audio frame") };
        let i = self.info.clone().unwrap();
        let cur = planes(&v.img, i.full_range, i.matrix);
        let mut frozen = false;
        if let Some(r) = &self.reference {
            let rp = planes(&r.img, i.full_range, i.matrix);
            frozen = frozen_against(&rp, &cur, self.noise);
            let dur = (v.pts - r.pts) as f64 * self.tb.f();
            if dur >= self.duration - 1e-9 {
                let mut set = |k: &str, val: String, ctx: &mut Ctx| {
                    ctx.info_class(&format!("{k}: {val}"));
                    v.meta.push((k.to_string(), val));
                };
                if !self.frozen {
                    set("lavfi.freezedetect.freeze_start", ts_str(r.pts, self.tb), ctx);
                    ctx.event(json!({"filter":"freezedetect","freeze_start":r.pts as f64*self.tb.f()}));
                }
                if !frozen {
                    set("lavfi.freezedetect.freeze_duration", ts_str(v.pts - r.pts, self.tb), ctx);
                    set("lavfi.freezedetect.freeze_end", ts_str(v.pts, self.tb), ctx);
                    ctx.event(json!({"filter":"freezedetect","freeze_end":v.pts as f64*self.tb.f(),"freeze_duration":(v.pts-r.pts) as f64*self.tb.f()}));
                }
                self.frozen = frozen;
            }
        }
        if !frozen {
            self.reference = Some(VFrame { pts: v.pts, dur: v.dur, img: Img::Yuv(cur), key: v.key, meta: vec![], sei: vec![], mafd: None });
        }
        ctx.emit(0, Frame::V(v));
        Ok(())
    }
}

fn make_freezedetect(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let noise = match o.any(&["n", "noise"]) {
        Some(v) => amplitude(v)?,
        None => 0.001,
    };
    Ok(Box::new(FreezeDetect { noise, duration: f64_opt(o, &["d", "duration"], 2.0)?, tb: Q::new(1, 1), reference: None, frozen: false, info: None }))
}

// ------------------------------------------------------------------ signalstats

struct SignalStats {
    prev_y: Option<Vec<u8>>,
    info: Option<VInfo>,
}

fn stats_of(p: &[u8]) -> (u32, u32, f64, u32, u32) {
    let mut hist = [0u64; 256];
    for &v in p {
        hist[v as usize] += 1;
    }
    let n = p.len().max(1) as u64;
    let min = hist.iter().position(|&c| c > 0).unwrap_or(0) as u32;
    let max = 255 - hist.iter().rev().position(|&c| c > 0).unwrap_or(0) as u32;
    let sum: u64 = hist.iter().enumerate().map(|(i, &c)| i as u64 * c).sum();
    // FFmpeg's low/high: the values below which 10% / 90% of the pixels are.
    let lo_t = (n * 10).div_ceil(100);
    let hi_t = (n * 90).div_ceil(100);
    let (mut acc, mut low, mut high) = (0u64, None, None);
    for (i, &c) in hist.iter().enumerate() {
        acc += c;
        if low.is_none() && acc >= lo_t {
            low = Some(i as u32);
        }
        if high.is_none() && acc >= hi_t {
            high = Some(i as u32);
        }
    }
    (min, low.unwrap_or(0), sum as f64 / n as f64, high.unwrap_or(255), max)
}

impl Filter for SignalStats {
    fn one_to_one(&self) -> bool {
        true
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vin(inputs, "signalstats")?;
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Frame::V(mut v) = f else { bail!("signalstats: audio frame") };
        let i = self.info.clone().unwrap();
        let y = planes(&v.img, i.full_range, i.matrix);
        let mut put = |k: &str, val: String| v.meta.push((format!("lavfi.signalstats.{k}"), val));
        // A 10-bit stream in FFmpeg gives 10-bit values: the 8-bit samples scaled to that depth.
        let k = (1u32 << i.depth.clamp(8, 16).saturating_sub(8)) as f64;
        let ki = k as u32;
        for (name, p) in [("Y", &y.y), ("U", &y.u), ("V", &y.v)] {
            let (mn, lo, avg, hi, mx) = stats_of(p);
            put(&format!("{name}MIN"), (mn * ki).to_string());
            put(&format!("{name}LOW"), (lo * ki).to_string());
            put(&format!("{name}AVG"), g6(avg * k));
            put(&format!("{name}HIGH"), (hi * ki).to_string());
            put(&format!("{name}MAX"), (mx * ki).to_string());
        }
        // Saturation: distance of chroma from neutral.
        let sat: Vec<u8> = y.u.iter().zip(&y.v).map(|(&u, &w)| (((u as f64 - 128.0).powi(2) + (w as f64 - 128.0).powi(2)).sqrt()).min(255.0) as u8).collect();
        let (smn, slo, savg, shi, smx) = stats_of(&sat);
        put("SATMIN", (smn * ki).to_string());
        put("SATLOW", (slo * ki).to_string());
        put("SATAVG", g6(savg * k));
        put("SATHIGH", (shi * ki).to_string());
        put("SATMAX", (smx * ki).to_string());
        let ydif = match &self.prev_y {
            Some(p) if p.len() == y.y.len() => {
                p.iter().zip(&y.y).map(|(a, b)| (*a as i32 - *b as i32).unsigned_abs() as u64).sum::<u64>() as f64 / y.y.len().max(1) as f64
            }
            _ => 0.0,
        };
        put("YDIF", g6(ydif * k));
        self.prev_y = Some(y.y);
        let _ = ctx;
        ctx.emit(0, Frame::V(v));
        Ok(())
    }
}

fn make_signalstats(_: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(SignalStats { prev_y: None, info: None }))
}

// ------------------------------------------------------------------ metadata / ametadata

type Test = Box<dyn Fn(&str) -> bool + Send>;

pub struct Metadata {
    mode: String,
    key: Option<String>,
    value: Option<String>,
    /// Whether a tag's value passes `function` with `value`.
    same: Option<Test>,
    file: Option<Box<dyn std::io::Write + Send>>,
    media: Media,
    tb: Q,
    n: u64,
}

impl Filter for Metadata {
    fn inputs(&self) -> Vec<Media> {
        vec![self.media]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![self.media]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let i = inputs[0].clone();
        self.tb = match &i {
            PadInfo::V(v) => v.tb,
            PadInfo::A(a) => a.tb,
        };
        Ok(vec![i])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let (pts, meta) = match &f {
            Frame::V(v) => (v.pts, v.meta.clone()),
            Frame::A(a) => (a.pts, a.meta.clone()),
        };
        let n = self.n;
        self.n += 1;
        let passes = |v: &str| self.key.is_none() || self.same.as_ref().is_none_or(|s| s(v));
        let matching: Vec<&(String, String)> = meta.iter().filter(|(k, v)| self.key.as_ref().is_none_or(|key| k == key) && passes(v)).collect();
        match self.mode.as_str() {
            "print" => {
                if !matching.is_empty() {
                    let mut lines = vec![format!("frame:{n:<4} pts:{:<7} pts_time:{}", pts, ts_str(pts, self.tb))];
                    for (k, v) in matching {
                        lines.push(format!("{k}={v}"));
                    }
                    match &mut self.file {
                        Some(fh) => {
                            use std::io::Write;
                            for l in lines {
                                writeln!(fh, "{l}")?;
                            }
                            fh.flush()?;
                        }
                        None => {
                            for l in lines {
                                ctx.info(&l);
                            }
                        }
                    }
                }
                ctx.emit(0, f);
            }
            "select" => {
                let keep = self.key.is_none() || !matching.is_empty();
                if keep {
                    ctx.emit(0, f);
                }
            }
            mode => {
                let mut f = f;
                let meta = match &mut f {
                    Frame::V(v) => &mut v.meta,
                    Frame::A(a) => &mut a.meta,
                };
                match (mode, &self.key) {
                    ("delete", None) => meta.clear(),
                    ("delete", Some(k)) => {
                        let same = self.same.as_ref();
                        meta.retain(|(n, v)| n != k || !same.is_none_or(|s| s(v)));
                    }
                    (m, Some(k)) => {
                        let new = self.value.clone().unwrap_or_default();
                        match meta.iter_mut().find(|t| t.0 == *k) {
                            Some(t) if m == "modify" => t.1 = new,
                            None if m == "add" => super::meta_set(meta, k.clone(), new),
                            _ => {}
                        }
                    }
                    _ => {}
                }
                ctx.emit(0, f);
            }
        }
        Ok(())
    }
}

/// `function=`: how a tag's value is compared with `value` (FFmpeg's documentation).
fn compare(o: &Opts) -> Result<Option<Test>> {
    let by_expr = matches!(o.get("function"), Some("expr" | "5"));
    if by_expr && o.get("expr").is_none() {
        bail!("metadata: function=expr needs expr=");
    }
    let Some(v) = o.get("value").map(String::from) else {
        // Without a value there is nothing to compare with: the key alone selects.
        let _ = o.get("expr");
        return Ok(None);
    };
    if !by_expr {
        let _ = o.get("expr");
    }
    let n = v.parse::<f64>().unwrap_or(f64::NAN);
    let num = |t: &str| t.trim().parse::<f64>().unwrap_or(f64::NAN);
    // The numeric tests allow for the rounding of a printed float.
    const EPS: f64 = 1.1920929e-7;
    Ok(Some(match o.get("function").unwrap_or("same_str") {
        "same_str" | "0" => Box::new(move |t| t == v),
        "starts_with" | "1" => Box::new(move |t| t.starts_with(&v)),
        "less" | "2" => Box::new(move |t| num(t) < n - EPS),
        "equal" | "3" => Box::new(move |t| (num(t) - n).abs() < EPS),
        "greater" | "4" => Box::new(move |t| num(t) > n + EPS),
        "expr" | "5" => {
            let e = crate::ff::expr::Expr::parse(o.get("expr").ok_or_else(|| anyhow::anyhow!("metadata: function=expr needs expr="))?)?;
            Box::new(move |t| {
                let r = super::eval_with(&e, &[("VALUE1", num(t)), ("FRAMEVAL", num(t)), ("VALUE2", n), ("USERVAL", n)], &mut Default::default());
                r.is_ok_and(|r| r != 0.0 && !r.is_nan())
            })
        }
        "ends_with" | "6" => Box::new(move |t| t.ends_with(&v)),
        f => bail!("metadata: invalid function '{f}'"),
    }))
}

pub fn make_metadata_media(o: &Opts, media: Media) -> Result<Box<dyn Filter>> {
    let mode = o.any(&["mode"]).unwrap_or("select").to_string();
    if !matches!(mode.as_str(), "select" | "print" | "add" | "modify" | "delete") {
        bail!("metadata: invalid mode '{mode}'");
    }
    if matches!(mode.as_str(), "add" | "modify") && (o.get("key").is_none() || o.get("value").is_none()) {
        bail!("metadata: mode={mode} needs key= and value=");
    }
    // `direct` only says how the file is buffered.
    let _ = o.get("direct");
    // file=- is standard output, as in FFmpeg (avio's "-"); no file: the log, at info level.
    let file = o.get("file").map(|p| crate::ff::stage::side_file(p).map_err(|e| anyhow::anyhow!("metadata: {e}"))).transpose()?;
    Ok(Box::new(Metadata {
        mode,
        key: o.get("key").map(String::from),
        value: o.get("value").map(String::from),
        same: compare(o)?,
        file,
        media,
        tb: Q::new(1, 1),
        n: 0,
    }))
}

fn make_metadata(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_metadata_media(o, Media::Video)
}

pub static FILTERS: &[FilterDef] = &[
    FilterDef {
        name: "blackdetect",
        help: "log black intervals (d, pix_th, pic_th)",
        shorthand: &[],
        options: &["d", "black_min_duration", "pic_th", "picture_black_ratio_th", "pix_th", "pixel_black_th", "alpha"],
        pads: "V->V",
        make: make_blackdetect,
    },
    FilterDef {
        name: "cropdetect",
        help: "log the crop that removes black borders (limit, round, skip, reset_count)",
        shorthand: &["limit", "round", "reset"],
        options: &["limit", "round", "reset", "reset_count", "skip", "max_outliers", "mode", "high", "low", "mv_threshold"],
        pads: "V->V",
        make: make_cropdetect,
    },
    FilterDef {
        name: "scdet",
        help: "log scene changes with their score (threshold, sc_pass)",
        shorthand: &[],
        options: &["threshold", "t", "sc_pass", "s"],
        pads: "V->V",
        make: make_scdet,
    },
    FilterDef {
        name: "freezedetect",
        help: "log frozen intervals (n noise, d duration)",
        shorthand: &[],
        options: &["n", "noise", "d", "duration"],
        pads: "V->V",
        make: make_freezedetect,
    },
    FilterDef {
        name: "signalstats",
        help: "per-frame Y/U/V min, low, avg, high, max, SAT*, YDIF as metadata",
        shorthand: &[],
        options: &[],
        pads: "V->V",
        make: make_signalstats,
    },
    FilterDef {
        name: "metadata",
        help: "print or select frame metadata (mode=print:key=...:file=...)",
        shorthand: &["mode", "key", "value", "function", "expr", "file", "direct"],
        options: &["mode", "key", "value", "function", "expr", "file", "direct"],
        pads: "V->V",
        make: make_metadata,
    },
];
