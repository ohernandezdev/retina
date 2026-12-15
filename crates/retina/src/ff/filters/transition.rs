//! `xfade`: a transition from one clip into another.
//!
//! Transition boundaries and timestamps were measured with synthetic clips in
//! `ffmpeg`. The `dissolve` noise is the widely published GLSL hash
//! fract(sin(12.9898·x + 78.233·y)·43758.545). The `fade` filter is in `fade.rs`.

use super::super::args::{parse_time, unsupported};
use super::super::filter::*;
use super::super::graph::Opts;
use super::to_yuv;
use crate::media::frame::Yuv;
use anyhow::{bail, Result};
use std::collections::VecDeque;

fn seconds_to_ticks(s: f64, tb: Q) -> i64 {
    rescale((s * 1e6).round() as i64, Q::new(1, 1_000_000), tb)
}

// ------------------------------------------------------------------ xfade

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tr {
    Fade,
    WipeLeft,
    WipeRight,
    WipeUp,
    WipeDown,
    SlideLeft,
    SlideRight,
    SlideUp,
    SlideDown,
    CircleCrop,
    RectCrop,
    FadeBlack,
    FadeWhite,
    CircleOpen,
    CircleClose,
    Dissolve,
    SmoothLeft,
    SmoothRight,
    SmoothUp,
    SmoothDown,
}

fn transition(s: &str) -> Result<Tr> {
    Ok(match s {
        "fade" | "0" => Tr::Fade,
        "wipeleft" | "1" => Tr::WipeLeft,
        "wiperight" | "2" => Tr::WipeRight,
        "wipeup" | "3" => Tr::WipeUp,
        "wipedown" | "4" => Tr::WipeDown,
        "slideleft" | "5" => Tr::SlideLeft,
        "slideright" | "6" => Tr::SlideRight,
        "slideup" | "7" => Tr::SlideUp,
        "slidedown" | "8" => Tr::SlideDown,
        "circlecrop" | "9" => Tr::CircleCrop,
        "rectcrop" | "10" => Tr::RectCrop,
        "fadeblack" | "12" => Tr::FadeBlack,
        "fadewhite" | "13" => Tr::FadeWhite,
        "circleopen" | "16" => Tr::CircleOpen,
        "circleclose" | "17" => Tr::CircleClose,
        "dissolve" | "24" => Tr::Dissolve,
        "smoothleft" | "28" => Tr::SmoothLeft,
        "smoothright" | "29" => Tr::SmoothRight,
        "smoothup" | "30" => Tr::SmoothUp,
        "smoothdown" | "31" => Tr::SmoothDown,
        v => {
            return Err(unsupported(format!(
                "xfade: transition '{v}' is not supported (fade, fadeblack, fadewhite, wipe*, slide*, smooth*, circleopen, circleclose, circlecrop, rectcrop, dissolve)"
            )))
        }
    })
}

#[inline(always)]
fn mix(a: f32, b: f32, m: f32) -> f32 {
    a * m + b * (1.0 - m)
}

#[inline(always)]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let u = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

#[inline(always)]
fn frand(x: f32, y: f32) -> f32 {
    let r = (x * 12.9898 + y * 78.233).sin() * 43758.545;
    r - r.floor()
}

/// One plane of the transition at progress `p` (1: all A, 0: all B). `s` is the plane's
/// subsampling shift, (lw, lh) the luma size, `black`/`white` the plane's levels.
#[allow(clippy::too_many_arguments)]
fn xfade_plane(tr: Tr, a: &[u8], b: &[u8], out: &mut [u8], w: usize, h: usize, s: u32, lw: usize, lh: usize, p: f32, black: u8, white: u8) {
    let (wf, hf) = (lw as f32, lh as f32);
    let store = |v: f32| v as u8;
    match tr {
        Tr::Fade => {
            for ((o, &x), &y) in out.iter_mut().zip(a).zip(b) {
                *o = store(mix(x as f32, y as f32, p));
            }
        }
        Tr::FadeBlack | Tr::FadeWhite => {
            let c = if tr == Tr::FadeBlack { black } else { white } as f32;
            let phase = 0.2f32;
            let s0 = smoothstep(1.0 - phase, 1.0, p);
            let s1 = smoothstep(phase, 1.0, p);
            for ((o, &x), &y) in out.iter_mut().zip(a).zip(b) {
                *o = store(mix(mix(x as f32, c, s0), mix(c, y as f32, s1), p));
            }
        }
        Tr::WipeLeft | Tr::WipeRight | Tr::WipeUp | Tr::WipeDown => {
            let horizontal = matches!(tr, Tr::WipeLeft | Tr::WipeRight);
            let size = if horizontal { wf } else { hf };
            let z = match tr {
                Tr::WipeLeft | Tr::WipeUp => (size * p) as i64,
                _ => (size * (1.0 - p)) as i64,
            };
            let keep_a = |pos: i64| if matches!(tr, Tr::WipeLeft | Tr::WipeUp) { pos <= z } else { pos > z };
            for y in 0..h {
                for x in 0..w {
                    let pos = if horizontal { (x as i64) << s } else { (y as i64) << s };
                    let i = y * w + x;
                    out[i] = if keep_a(pos) { a[i] } else { b[i] };
                }
            }
        }
        Tr::SlideLeft | Tr::SlideRight => {
            let z = if tr == Tr::SlideLeft { (-p * wf) as i64 } else { (p * wf) as i64 };
            let shift = z >> s;
            let wi = w as i64;
            for y in 0..h {
                let row = y * w;
                for x in 0..w {
                    let zx = shift + x as i64;
                    let zz = (zx.rem_euclid(wi)).min(wi - 1) as usize;
                    out[row + x] = if (0..wi).contains(&zx) { b[row + zz] } else { a[row + zz] };
                }
                if s == 0 && shift == -wi {
                    // The first frame of slideleft: the ffmpeg binary takes the first sample
                    // of the next line here (0 after the last line), measured on luma.
                    out[row] = if y + 1 < h { a[row + w] } else { 0 };
                }
            }
        }
        Tr::SlideUp | Tr::SlideDown => {
            let z = if tr == Tr::SlideUp { (-p * hf) as i64 } else { (p * hf) as i64 };
            let shift = z >> s;
            let hi = h as i64;
            for y in 0..h {
                let zy = shift + y as i64;
                let zz = (zy.rem_euclid(hi)).min(hi - 1) as usize;
                let src = if (0..hi).contains(&zy) { b } else { a };
                if s == 0 && zy == -hi {
                    // The first frame of slideup: the ffmpeg binary shows a line past the
                    // picture here (mostly zero), measured on luma.
                    out[y * w..(y + 1) * w].fill(0);
                    continue;
                }
                out[y * w..(y + 1) * w].copy_from_slice(&src[zz * w..(zz + 1) * w]);
            }
        }
        Tr::Dissolve => {
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    let r = frand(((x as i64) << s) as f32, ((y as i64) << s) as f32);
                    let m = r * 2.0 + p * 2.0 - 1.5;
                    out[i] = if m >= 0.5 { a[i] } else { b[i] };
                }
            }
        }
        Tr::CircleOpen | Tr::CircleClose => {
            let (cx, cy) = ((lw / 2) as f32, (lh / 2) as f32);
            let r = cx.hypot(cy);
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    let (xf, yf) = (((x as i64) << s) as f32, ((y as i64) << s) as f32);
                    let d = (xf - cx).hypot(yf - cy) / r;
                    let (av, bv) = (a[i] as f32, b[i] as f32);
                    out[i] = if tr == Tr::CircleOpen {
                        let q = d + (p - 0.5) * 3.0;
                        store(mix(av, bv, smoothstep(0.0, 1.0, q)))
                    } else {
                        let q = d + (0.5 - p) * 3.0;
                        store(mix(bv, av, smoothstep(0.0, 1.0, q)))
                    };
                }
            }
        }
        Tr::CircleCrop => {
            let (cx, cy) = ((lw / 2) as i64, (lh / 2) as i64);
            let e = ((p - 0.5).abs() * 2.0).powi(3);
            let z = e * (cx as f32).hypot(cy as f32);
            let src = if p < 0.5 { b } else { a };
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    let (dx, dy) = ((((x as i64) << s) - cx) as f32, (((y as i64) << s) - cy) as f32);
                    out[i] = if z < dx.hypot(dy) { black } else { src[i] };
                }
            }
        }
        Tr::RectCrop => {
            let (cx, cy) = ((lw / 2) as i64, (lh / 2) as i64);
            let dist = (p - 0.5).abs();
            let zh = (dist * hf) as i64;
            let zw = (dist * wf) as i64;
            let src = if p < 0.5 { b } else { a };
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    let (dx, dy) = ((((x as i64) << s) - cx).abs(), (((y as i64) << s) - cy).abs());
                    out[i] = if dx < zw && dy < zh { src[i] } else { black };
                }
            }
        }
        Tr::SmoothLeft | Tr::SmoothRight | Tr::SmoothUp | Tr::SmoothDown => {
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    let (xf, yf) = (((x as i64) << s) as f32, ((y as i64) << s) as f32);
                    let q = match tr {
                        Tr::SmoothLeft => 1.0 + xf / wf - p * 2.0,
                        Tr::SmoothRight => 1.0 + (wf - 1.0 - xf) / wf - p * 2.0,
                        Tr::SmoothUp => 1.0 + yf / hf - p * 2.0,
                        _ => 1.0 + (hf - 1.0 - yf) / hf - p * 2.0,
                    };
                    out[i] = store(mix(b[i] as f32, a[i] as f32, smoothstep(0.0, 1.0, q)));
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum XState {
    /// Passing A through, before the offset.
    Before,
    /// Blending A and B frame by frame.
    During,
    /// Passing the rest of B through.
    After,
}

struct XFade {
    tr: Tr,
    duration_s: f64,
    offset_s: f64,
    /// In ticks of A's time base.
    start: i64,
    duration: i64,
    tb: Q,
    b_tb: Q,
    infos: Option<(VInfo, VInfo)>,
    state: XState,
    aq: VecDeque<VFrame>,
    bq: VecDeque<VFrame>,
    a_ended: bool,
    b_ended: bool,
    /// B's first timestamp, and where B's timeline starts in A's.
    b_first: Option<i64>,
    b_shift: i64,
    last_a: Option<i64>,
}

impl XFade {
    fn b_out(&mut self, mut f: VFrame) -> VFrame {
        let first = *self.b_first.get_or_insert(f.pts);
        f.pts = rescale(f.pts - first, self.b_tb, self.tb) + self.b_shift;
        f.dur = rescale(f.dur, self.b_tb, self.tb);
        f
    }

    fn blend(&self, mut a: VFrame, b: &VFrame) -> VFrame {
        let (ia, ib) = self.infos.as_ref().unwrap();
        let ya = match std::mem::replace(&mut a.img, Img::Packed { pix: Pix::Gray, w: 0, h: 0, data: vec![] }) {
            Img::Yuv(y) => y,
            o => to_yuv(&o, ia.full_range, ia.matrix),
        };
        let conv;
        let yb = match &b.img {
            Img::Yuv(y) => y,
            o => {
                conv = to_yuv(o, ib.full_range, ib.matrix);
                &conv
            }
        };
        let p = (1.0f32 - (a.pts - self.start) as f32 / self.duration.max(1) as f32).clamp(0.0, 1.0);
        let (w, h) = (ya.w, ya.h);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut out = Yuv { w, h, y: vec![0; w * h], u: vec![0; cw * ch], v: vec![0; cw * ch] };
        let (luma_black, luma_white) = (0u8, 255u8);
        xfade_plane(self.tr, &ya.y, &yb.y, &mut out.y, w, h, 0, w, h, p, luma_black, luma_white);
        xfade_plane(self.tr, &ya.u, &yb.u, &mut out.u, cw, ch, 1, w, h, p, 128, 128);
        xfade_plane(self.tr, &ya.v, &yb.v, &mut out.v, cw, ch, 1, w, h, p, 128, 128);
        a.img = Img::Yuv(out);
        a
    }

    fn run(&mut self, ctx: &mut Ctx) {
        loop {
            match self.state {
                XState::Before => {
                    let Some(a) = self.aq.pop_front() else {
                        if self.a_ended {
                            // A ended before the offset: B follows right after it.
                            self.b_shift = self.last_a.map_or(0, |t| t + 1);
                            self.state = XState::After;
                            continue;
                        }
                        return;
                    };
                    if a.pts < self.start {
                        self.last_a = Some(a.pts);
                        ctx.emit(0, Frame::V(a));
                    } else {
                        self.aq.push_front(a);
                        self.state = XState::During;
                    }
                }
                XState::During => {
                    if self.aq.is_empty() {
                        if self.a_ended {
                            self.state = XState::After;
                            continue;
                        }
                        return;
                    }
                    if self.bq.is_empty() {
                        if self.b_ended {
                            // B ended inside the transition: the output ends.
                            self.aq.clear();
                            self.a_ended = true;
                            self.state = XState::After;
                            continue;
                        }
                        return;
                    }
                    let a = self.aq.pop_front().unwrap();
                    let b = self.bq.pop_front().unwrap();
                    self.b_first.get_or_insert(b.pts);
                    let over = a.pts - self.start > self.duration;
                    let out = self.blend(a, &b);
                    ctx.emit(0, Frame::V(out));
                    if over {
                        self.state = XState::After;
                    }
                }
                XState::After => {
                    self.aq.clear();
                    while let Some(b) = self.bq.pop_front() {
                        let f = self.b_out(b);
                        ctx.emit(0, Frame::V(f));
                    }
                    return;
                }
            }
        }
    }
}

impl Filter for XFade {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video, Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let (Some(PadInfo::V(a)), Some(PadInfo::V(b))) = (inputs.first(), inputs.get(1)) else { bail!("xfade needs two video inputs") };
        if (a.w, a.h) != (b.w, b.h) {
            bail!("xfade: the inputs differ in size ({}x{} and {}x{})", a.w, a.h, b.w, b.h);
        }
        self.tb = a.tb;
        self.b_tb = b.tb;
        self.start = seconds_to_ticks(self.offset_s, a.tb);
        self.duration = seconds_to_ticks(self.duration_s, a.tb);
        self.b_shift = self.start;
        self.infos = Some((a.clone(), b.clone()));
        let mut v = a.clone();
        v.pix = Pix::Yuv420p;
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Frame::V(f) = f else { bail!("xfade: audio frame on a video pad") };
        if pad == 0 {
            if self.state != XState::After {
                self.aq.push_back(f);
            }
        } else {
            self.b_first.get_or_insert(f.pts);
            self.bq.push_back(f);
        }
        self.run(ctx);
        Ok(())
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        if pad == 0 {
            self.a_ended = true;
        } else {
            self.b_ended = true;
        }
        self.run(ctx);
        Ok(())
    }
    /// B's end, on A's timeline.
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        let (t, tb) = ends[1]?;
        Some((rescale(t, tb, self.b_tb) - self.b_first?, self.b_tb)).map(|(t, tb)| (rescale(t, tb, self.tb) + self.b_shift, self.tb))
    }
    fn done(&self) -> bool {
        self.state == XState::After && self.b_ended && self.bq.is_empty()
    }
    fn closed(&self, pad: usize) -> bool {
        pad == 0 && self.state == XState::After
    }
    fn wants(&self, pad: usize) -> bool {
        match pad {
            0 => self.state != XState::After,
            _ => self.state != XState::Before || self.a_ended || !self.aq.is_empty(),
        }
    }
    fn input_frames_for(&self, pad: usize, out_frames: u64) -> Option<u64> {
        if pad == 0 {
            Some(out_frames + 1)
        } else {
            None
        }
    }
}

pub fn make_xfade(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    if o.get("expr").is_some() {
        return Err(unsupported("xfade: custom expressions (expr) are not supported"));
    }
    let tr = transition(o.get("transition").unwrap_or("fade"))?;
    let duration_s = o.get("duration").map(parse_time).transpose()?.unwrap_or(1.0);
    let offset_s = o.get("offset").map(parse_time).transpose()?.unwrap_or(0.0);
    if !(0.0..=60.0).contains(&duration_s) {
        bail!("xfade: duration {duration_s} is out of range (0 to 60 s)");
    }
    Ok(Box::new(XFade {
        tr,
        duration_s,
        offset_s,
        start: 0,
        duration: 0,
        tb: Q::new(1, 1),
        b_tb: Q::new(1, 1),
        infos: None,
        state: XState::Before,
        aq: VecDeque::new(),
        bq: VecDeque::new(),
        a_ended: false,
        b_ended: false,
        b_first: None,
        b_shift: 0,
        last_a: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glsl_hash_is_in_unit_interval() {
        for (x, y) in [(0.0, 0.0), (1.0, 2.0), (319.0, 239.0)] {
            let r = frand(x, y);
            assert!((0.0..1.0).contains(&r));
        }
    }

    #[test]
    fn smoothstep_ends() {
        assert_eq!(smoothstep(0.0, 1.0, -1.0), 0.0);
        assert_eq!(smoothstep(0.0, 1.0, 2.0), 1.0);
        assert_eq!(smoothstep(0.0, 1.0, 0.5), 0.5);
    }
}
