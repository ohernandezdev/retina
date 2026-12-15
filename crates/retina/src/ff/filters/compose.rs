//! Family D: compositing. overlay, hstack, vstack, xstack (on the frame synchroniser of
//! `framesync.rs`), concat, reverse, loop, tpad, subtitles/ass, and the `color`/`anullsrc`
//! sources inside a filtergraph. fade, xfade and rotate are in `fade.rs`, `transition.rs` and
//! `rotate.rs`.
//!
//! Behaviour matches FFmpeg's filters of the same names (used as the reference); this
//! implementation is original. The subtitle layout reproduces libass's metrics and line
//! wrapping (libass, ISC licence; see THIRD_PARTY_LICENSES.txt); no libass code is included.

use super::super::args::unsupported;
use super::super::expr::{Expr, Regs};
use super::super::filter::*;
use super::super::graph::Opts;
use super::framesync::{blend, Ext, FrameSync};
use super::rotate::make_rotate;
use super::transition::make_xfade;
use super::{bool_opt, color, eval_with, int_opt, to_rgb, to_yuv, Cs};
use crate::media::frame::Yuv;
use anyhow::{anyhow, bail, Result};
use std::collections::VecDeque;

// ------------------------------------------------------------------ helpers

fn vframe(f: Frame, name: &str) -> Result<VFrame> {
    match f {
        Frame::V(v) => Ok(v),
        Frame::A(_) => bail!("{name}: audio frame on a video pad"),
    }
}

fn vinfo(p: &PadInfo, name: &str) -> Result<VInfo> {
    match p {
        PadInfo::V(v) => Ok(v.clone()),
        PadInfo::A(_) => bail!("{name} needs video inputs"),
    }
}

/// A frame's picture as owned 4:2:0.
fn into_yuv(img: Img, i: &VInfo) -> Yuv {
    match img {
        Img::Yuv(y) => y,
        other => to_yuv(&other, i.full_range, i.matrix),
    }
}

/// FFmpeg's av_image_check_size: a picture size it accepts.
fn check_size(_name: &str, w: usize, h: usize) -> Result<()> {
    check_picture_size(w, h)
}

fn time_opt(o: &Opts, k: &[&str]) -> Result<Option<f64>> {
    o.any(k).map(super::super::args::parse_time).transpose()
}

/// Copy `src` into `dst` at luma `(x, y)` with chroma at `(cx, cy)` (clipped).
fn paste_at(dst: &mut Yuv, src: &Yuv, x: usize, y: usize, cx: usize, cy: usize) {
    for r in 0..src.h.min(dst.h.saturating_sub(y)) {
        let n = src.w.min(dst.w.saturating_sub(x));
        let d = (y + r) * dst.w + x;
        dst.y[d..d + n].copy_from_slice(&src.y[r * src.w..r * src.w + n]);
    }
    let (scw, sch, dcw, dch) = (src.w.div_ceil(2), src.h.div_ceil(2), dst.w.div_ceil(2), dst.h.div_ceil(2));
    for r in 0..sch.min(dch.saturating_sub(cy)) {
        let n = scw.min(dcw.saturating_sub(cx));
        let d = (cy + r) * dcw + cx;
        dst.u[d..d + n].copy_from_slice(&src.u[r * scw..r * scw + n]);
        dst.v[d..d + n].copy_from_slice(&src.v[r * scw..r * scw + n]);
    }
}

fn solid(w: usize, h: usize, c: (u8, u8, u8)) -> Yuv {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    Yuv { w, h, y: vec![c.0; w * h], u: vec![c.1; cw * ch], v: vec![c.2; cw * ch] }
}

/// FFmpeg's timeline `enable` expression, evaluated per frame (t, n, w, h, pos).
struct Timeline {
    e: Expr,
    regs: Regs,
}

impl Timeline {
    fn parse(o: &Opts) -> Result<Option<Timeline>> {
        Ok(o.get("enable").map(Expr::parse).transpose()?.map(|e| Timeline { e, regs: Regs::default() }))
    }
    fn on(&mut self, t: f64, n: u64, w: usize, h: usize) -> Result<bool> {
        let vars =
            [("t", t), ("T", t), ("n", n as f64), ("N", n as f64), ("w", w as f64), ("W", w as f64), ("h", h as f64), ("H", h as f64), ("pos", f64::NAN)];
        Ok(eval_with(&self.e, &vars, &mut self.regs)? != 0.0)
    }
}

// ------------------------------------------------------------------ overlay

struct Overlay {
    x: Expr,
    y: Expr,
    eval_frame: bool,
    enable: Option<Timeline>,
    fs: FrameSync,
    main: Option<VInfo>,
    ovl: Option<VInfo>,
    out_tb: Q,
    xy: (i64, i64),
    regs: Regs,
    /// Converted secondary of the last frame index blended (it repeats after its end).
    cache: Option<(u64, Yuv, Option<Vec<u8>>)>,
    /// What `format` asks for, then whether the pictures are blended as RGB or RGBA: the first
    /// input has an alpha channel to keep, or the format says so.
    format: BlendIn,
    packed: Option<Pix>,
}

/// overlay's `format`: 4:2:0 as FFmpeg's default, RGB, or what fits the inputs.
#[derive(Clone, Copy, PartialEq)]
enum BlendIn {
    Yuv420,
    Rgb,
    Auto,
}

/// `s` (RGBA) over `d` (RGB, or RGBA whose own transparency is kept) at `x`, `y`.
fn blend_packed(d: &mut Img, s: &Img, x: i64, y: i64) {
    let (Img::Packed { pix, w: dw, h: dh, data }, Img::Packed { w: sw, data: src, .. }) = (d, s) else { return };
    let n = if *pix == Pix::Rgba { 4 } else { 3 };
    for (r, row) in src.chunks_exact(*sw * 4).enumerate() {
        let ty = y + r as i64;
        if ty < 0 || ty >= *dh as i64 {
            continue;
        }
        for (c, p) in row.chunks_exact(4).enumerate() {
            let tx = x + c as i64;
            if tx < 0 || tx >= *dw as i64 || p[3] == 0 {
                continue;
            }
            let o = &mut data[(ty as usize * *dw + tx as usize) * n..][..n];
            let a = p[3] as u32;
            // Straight alpha: each colour counts by how much of it is seen.
            let under = if n == 4 { o[3] as u32 } else { 255 };
            let all = a * 255 + under * (255 - a);
            for k in 0..3 {
                o[k] = ((p[k] as u32 * a * 255 + o[k] as u32 * under * (255 - a) + all / 2) / all) as u8;
            }
            if n == 4 {
                o[3] = ((all + 127) / 255) as u8;
            }
        }
    }
}

fn overlay_xy(d: f64) -> i64 {
    if d.is_nan() {
        i32::MAX as i64
    } else {
        ((d as i64) as i32 & !1) as i64
    }
}

impl Overlay {
    fn eval(&mut self, mw: usize, mh: usize, ow: usize, oh: usize, n: f64, t: f64) -> Result<()> {
        let mut vars = [
            ("main_w", mw as f64),
            ("W", mw as f64),
            ("main_h", mh as f64),
            ("H", mh as f64),
            ("overlay_w", ow as f64),
            ("w", ow as f64),
            ("overlay_h", oh as f64),
            ("h", oh as f64),
            ("hsub", 2.0),
            ("vsub", 2.0),
            ("x", f64::NAN),
            ("y", f64::NAN),
            ("n", n),
            ("t", t),
            ("pos", f64::NAN),
        ];
        let x = eval_with(&self.x, &vars, &mut self.regs)?;
        vars[10].1 = x;
        let y = eval_with(&self.y, &vars, &mut self.regs)?;
        vars[11].1 = y;
        let x = eval_with(&self.x, &vars, &mut self.regs)?;
        self.xy = (overlay_xy(x), overlay_xy(y));
        Ok(())
    }
    fn run(&mut self, ctx: &mut Ctx) -> Result<()> {
        while self.fs.advance() {
            let main_i = self.main.clone().unwrap();
            let ovl_i = self.ovl.clone().unwrap();
            let n = self.fs.ins[0].count.saturating_sub(1);
            let Some(mut mainf) = self.fs.take(0) else { continue };
            let t = mainf.pts as f64 * main_i.tb.f();
            let disabled = match &mut self.enable {
                Some(tl) => !tl.on(t, n, main_i.w, main_i.h)?,
                None => false,
            };
            mainf.pts = rescale(self.fs.pts, self.fs.tb, self.out_tb);
            let second = if disabled { None } else { self.fs.cur(1).map(|f| (self.fs.ins[1].count, f.img.clone())) };
            if let Some(pix) = self.packed {
                super::convert(&mut mainf, pix, main_i.full_range, main_i.matrix);
                if let Some((_, img)) = second {
                    let (ow, oh) = (img.w(), img.h());
                    if self.eval_frame {
                        self.eval(mainf.img.w(), mainf.img.h(), ow, oh, (n + 1) as f64, t)?;
                    }
                    let mut o = VFrame {
                        img,
                        ..VFrame {
                            pts: 0,
                            dur: 0,
                            img: Img::Packed { pix: Pix::Gray, w: 0, h: 0, data: vec![] },
                            key: false,
                            meta: vec![],
                            sei: vec![],
                            mafd: None,
                        }
                    };
                    super::convert(&mut o, Pix::Rgba, ovl_i.full_range, ovl_i.matrix);
                    blend_packed(&mut mainf.img, &o.img, self.xy.0, self.xy.1);
                }
                ctx.emit(0, Frame::V(mainf));
                continue;
            }
            let mut dst = into_yuv(std::mem::replace(&mut mainf.img, Img::Packed { pix: Pix::Gray, w: 0, h: 0, data: vec![] }), &main_i);
            if let Some((idx, img)) = second {
                let (ow, oh) = (img.w(), img.h());
                if self.eval_frame {
                    // FFmpeg's overlay counts the main frame already consumed: n starts at 1.
                    self.eval(dst.w, dst.h, ow, oh, (n + 1) as f64, t)?;
                }
                let (x, y) = self.xy;
                if x < dst.w as i64 && x + ow as i64 >= 0 && y < dst.h as i64 && y + oh as i64 >= 0 {
                    if self.cache.as_ref().is_none_or(|c| c.0 != idx) {
                        let alpha = match &img {
                            Img::Packed { pix: Pix::Rgba, data, .. } => Some(data.iter().skip(3).step_by(4).copied().collect::<Vec<u8>>()),
                            _ => None,
                        };
                        let y = into_yuv(img, &ovl_i);
                        // Fully opaque alpha blends as a copy.
                        let alpha = alpha.filter(|a| a.iter().any(|&v| v != 255));
                        self.cache = Some((idx, y, alpha));
                    }
                    let (_, s, a) = self.cache.as_ref().unwrap();
                    blend(&mut dst, s, a.as_deref(), x, y);
                }
            }
            mainf.img = Img::Yuv(dst);
            ctx.emit(0, Frame::V(mainf));
        }
        Ok(())
    }
}

impl Filter for Overlay {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video, Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let (m, o) = (vinfo(&inputs[0], "overlay")?, vinfo(&inputs[1], "overlay")?);
        self.fs.configure(&[m.tb, o.tb]);
        self.out_tb = m.tb;
        if !self.eval_frame {
            self.eval(m.w, m.h, o.w, o.h, f64::NAN, f64::NAN)?;
        }
        self.packed = match (m.pix, self.format) {
            (Pix::Rgba, _) => Some(Pix::Rgba),
            (_, BlendIn::Rgb) => Some(Pix::Rgb24),
            // FFmpeg's choice for a picture with transparency.
            (_, BlendIn::Auto) if o.pix == Pix::Rgba => Some(Pix::Rgb24),
            _ => None,
        };
        self.main = Some(m.clone());
        self.ovl = Some(o);
        let mut v = m;
        v.pix = self.packed.unwrap_or(Pix::Yuv420p);
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        self.fs.ins[pad].q.push_back(vframe(f, "overlay")?);
        self.run(ctx)
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        self.fs.ins[pad].ended = true;
        self.run(ctx)
    }
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        self.fs.end_time(ends)
    }
    fn done(&self) -> bool {
        self.fs.eof
    }
    fn closed(&self, _pad: usize) -> bool {
        self.fs.eof
    }
    /// Outputs follow the main input's frames: N outputs read at most N + 1 of them (the
    /// secondary only makes events once the main input ended).
    fn input_frames_for(&self, pad: usize, out_frames: u64) -> Option<u64> {
        (pad == 0).then_some(out_frames + 2)
    }
}

fn make_overlay(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let format = match o.get("format").unwrap_or("yuv420") {
        "yuv420" | "0" => BlendIn::Yuv420,
        "rgb" | "gbrp" => BlendIn::Rgb,
        "auto" => BlendIn::Auto,
        v @ ("yuv420p10" | "yuv422" | "yuv422p10" | "yuv444" | "yuv444p10") => {
            return Err(unsupported(format!("overlay: format={v} is not supported (yuv420, rgb, gbrp and auto are)")))
        }
        v => bail!("overlay: invalid format '{v}'"),
    };
    super::only(o, &["ts_sync_mode"], &["default", "0"], "overlay: frames are paired by time, the last one at or before")?;
    let eval_frame = match o.get("eval").unwrap_or("frame") {
        "frame" | "1" => true,
        "init" | "0" => false,
        v => bail!("overlay: invalid eval '{v}'"),
    };
    if matches!(o.get("alpha"), Some("premultiplied") | Some("1")) {
        return Err(unsupported("overlay: alpha=premultiplied is not supported (straight alpha is)"));
    }
    Ok(Box::new(Overlay {
        x: Expr::parse(o.get("x").unwrap_or("0"))?,
        y: Expr::parse(o.get("y").unwrap_or("0"))?,
        eval_frame,
        enable: Timeline::parse(o)?,
        fs: super::framesync::main_and_second(o, "overlay")?,
        main: None,
        ovl: None,
        out_tb: Q::new(1, 1),
        xy: (0, 0),
        regs: Regs::default(),
        cache: None,
        format,
        packed: None,
    }))
}

// ------------------------------------------------------------------ hstack, vstack, xstack

#[derive(Clone, Copy, PartialEq)]
enum StackKind {
    H,
    V,
    X,
}

/// One coordinate of an xstack layout: a sum of `wN`, `hN` and numbers.
fn layout_coord(s: &str, sizes: &[(usize, usize)]) -> Result<usize> {
    let mut sum = 0u64;
    for term in s.split('+') {
        let term = term.trim();
        if term.is_empty() {
            continue;
        }
        let size_of = |rest: &str| -> Result<(usize, usize)> {
            let i: usize = rest.parse().map_err(|_| anyhow!("xstack: invalid layout term '{term}'"))?;
            sizes.get(i).copied().ok_or_else(|| anyhow!("xstack: layout refers to input {i}, which does not exist"))
        };
        let v = if let Some(rest) = term.strip_prefix('w') {
            size_of(rest)?.0 as u64
        } else if let Some(rest) = term.strip_prefix('h') {
            size_of(rest)?.1 as u64
        } else {
            term.parse::<u64>().map_err(|_| anyhow!("xstack: invalid layout term '{term}'"))?
        };
        sum = sum.checked_add(v).filter(|x| *x <= 1 << 20).ok_or_else(|| anyhow!("xstack: layout position too large"))?;
    }
    Ok(sum as usize)
}

struct Stack {
    kind: StackKind,
    n: usize,
    layout: Option<String>,
    grid: Option<(usize, usize)>,
    fill: Option<[u8; 4]>,
    fs: FrameSync,
    infos: Vec<VInfo>,
    pos: Vec<(usize, usize)>,
    out: Option<VInfo>,
    packed: Option<(Pix, usize)>,
}

impl Stack {
    fn run(&mut self, ctx: &mut Ctx) -> Result<()> {
        while self.fs.advance() {
            let o = self.out.clone().unwrap();
            let pts = rescale(self.fs.pts, self.fs.tb, o.tb);
            let img = if let Some((pix, bpp)) = self.packed {
                let mut data = vec![0u8; o.w * o.h * bpp];
                for i in 0..self.n {
                    let Some(f) = self.fs.cur(i) else { continue };
                    let conv;
                    let img = if f.img.pix() == pix {
                        &f.img
                    } else {
                        let mut c = f.clone();
                        super::convert(&mut c, pix, self.infos[i].full_range, self.infos[i].matrix);
                        conv = c;
                        &conv.img
                    };
                    let Img::Packed { w, h, data: src, .. } = img else { continue };
                    let (x, y) = self.pos[i];
                    for r in 0..(*h).min(o.h.saturating_sub(y)) {
                        let nb = (*w).min(o.w.saturating_sub(x)) * bpp;
                        let d = ((y + r) * o.w + x) * bpp;
                        data[d..d + nb].copy_from_slice(&src[r * w * bpp..r * w * bpp + nb]);
                    }
                }
                Img::Packed { pix, w: o.w, h: o.h, data }
            } else {
                // Without fill FFmpeg leaves the uncovered area as a zeroed buffer (luma 0).
                let c = match self.fill {
                    Some(c) => Cs::of(&o).yuv(c),
                    None => (0, 128, 128),
                };
                let mut dst = solid(o.w, o.h, c);
                for i in 0..self.n {
                    let Some(f) = self.fs.cur(i) else { continue };
                    let (x, y) = self.pos[i];
                    let src = match &f.img {
                        Img::Yuv(y) => std::borrow::Cow::Borrowed(y),
                        other => std::borrow::Cow::Owned(to_yuv(other, self.infos[i].full_range, self.infos[i].matrix)),
                    };
                    paste_at(&mut dst, &src, x, y, x.div_ceil(2), y.div_ceil(2));
                }
                Img::Yuv(dst)
            };
            // Frame properties (duration included) come from the first input, as FFmpeg's
            // av_frame_copy_props.
            let first = (0..self.n).find_map(|i| self.fs.cur(i).map(|f| (i, f)));
            let (key, meta, dur) = first.map(|(i, f)| (f.key, f.meta.clone(), rescale(f.dur, self.infos[i].tb, o.tb))).unwrap_or((true, vec![], 0));
            ctx.emit(0, Frame::V(VFrame { pts, dur, img, key, meta, sei: vec![], mafd: None }));
        }
        Ok(())
    }
}

impl Filter for Stack {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video; self.n]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let infos: Vec<VInfo> = inputs.iter().map(|p| vinfo(p, "stack")).collect::<Result<_>>()?;
        let sizes: Vec<(usize, usize)> = infos.iter().map(|v| (v.w, v.h)).collect();
        let name = match self.kind {
            StackKind::H => "hstack",
            StackKind::V => "vstack",
            StackKind::X => "xstack",
        };
        let mut pos = vec![];
        let (mut w, mut h) = (0usize, 0usize);
        match self.kind {
            StackKind::H => {
                for (i, s) in sizes.iter().enumerate() {
                    if s.1 != sizes[0].1 {
                        bail!("{name}: Input {i} height {} does not match input 0 height {}.", s.1, sizes[0].1);
                    }
                    pos.push((w, 0));
                    w += s.0;
                }
                h = sizes[0].1;
            }
            StackKind::V => {
                for (i, s) in sizes.iter().enumerate() {
                    if s.0 != sizes[0].0 {
                        bail!("{name}: Input {i} width {} does not match input 0 width {}.", s.0, sizes[0].0);
                    }
                    pos.push((0, h));
                    h += s.1;
                }
                w = sizes[0].0;
            }
            StackKind::X => {
                if let Some(l) = &self.layout {
                    let items: Vec<&str> = l.split('|').collect();
                    if items.len() != self.n {
                        bail!("{name}: the layout has {} items for {} inputs", items.len(), self.n);
                    }
                    for it in items {
                        let (a, b) = it.split_once('_').ok_or_else(|| anyhow!("{name}: invalid layout item '{it}' (X_Y)"))?;
                        pos.push((layout_coord(a, &sizes)?, layout_coord(b, &sizes)?));
                    }
                } else {
                    let (cols, rows) = self.grid.unwrap_or((self.n, 1));
                    if cols * rows != self.n {
                        bail!("{name}: grid {cols}x{rows} does not match {} inputs", self.n);
                    }
                    let mut yy = 0;
                    for r in 0..rows {
                        let mut xx = 0;
                        for c in 0..cols {
                            let i = r * cols + c;
                            pos.push((xx, yy));
                            xx += sizes[i].0;
                        }
                        yy += sizes[r * cols].1;
                    }
                }
                for (i, &(x, y)) in pos.iter().enumerate() {
                    w = w.max(x + sizes[i].0);
                    h = h.max(y + sizes[i].1);
                }
            }
        }
        check_size(name, w, h)?;
        let p0 = infos[0].pix;
        self.packed = match p0 {
            Pix::Yuv420p => None,
            Pix::Rgb24 => Some((Pix::Rgb24, 3)),
            Pix::Rgba => Some((Pix::Rgba, 4)),
            Pix::Gray => Some((Pix::Gray, 1)),
        }
        .filter(|_| infos.iter().all(|v| v.pix == p0) && self.fill.is_none());
        self.fs.configure(&infos.iter().map(|v| v.tb).collect::<Vec<_>>());
        let mut o = infos[0].clone();
        o.w = w;
        o.h = h;
        o.tb = self.fs.tb;
        if infos.iter().any(|v| v.fps != infos[0].fps) {
            o.fps = Q::new(0, 1);
        }
        if self.packed.is_none() {
            o.pix = Pix::Yuv420p;
        }
        self.infos = infos;
        self.pos = pos;
        self.out = Some(o.clone());
        Ok(vec![PadInfo::V(o)])
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        self.fs.ins[pad].q.push_back(vframe(f, "stack")?);
        self.run(ctx)
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        self.fs.ins[pad].ended = true;
        self.run(ctx)
    }
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        self.fs.end_time(ends)
    }
    fn done(&self) -> bool {
        self.fs.eof
    }
    /// Every output frame is an event where some input moved on: N outputs read at most N
    /// frames of each input, plus the next one the synchroniser looks ahead at.
    fn input_frames_for(&self, _pad: usize, out_frames: u64) -> Option<u64> {
        Some(out_frames + 2)
    }
}

fn make_stack(o: &Opts, env: &Env, kind: StackKind) -> Result<Box<dyn Filter>> {
    let def = if env.linked_inputs >= 2 { env.linked_inputs as i64 } else { 2 };
    let n = super::pads_opt(o, &["inputs"], def)?;
    if !(2..=64).contains(&n) {
        bail!("invalid number of inputs {n}");
    }
    let n = n as usize;
    let shortest = bool_opt(o, &["shortest"], false)?;
    let after = if shortest { Ext::Stop } else { Ext::Inf };
    let grid = match o.get("grid") {
        Some(g) => Some(super::video::size(g)?),
        None => None,
    };
    let fill = match o.get("fill") {
        None | Some("none") => None,
        Some(c) => Some(color(c)?),
    };
    Ok(Box::new(Stack {
        kind,
        n,
        layout: o.get("layout").map(|s| s.to_string()),
        grid,
        fill,
        fs: FrameSync::new(&vec![(1, Ext::Stop, after); n]),
        infos: vec![],
        pos: vec![],
        out: None,
        packed: None,
    }))
}

fn make_hstack(o: &Opts, env: &Env) -> Result<Box<dyn Filter>> {
    make_stack(o, env, StackKind::H)
}
fn make_vstack(o: &Opts, env: &Env) -> Result<Box<dyn Filter>> {
    make_stack(o, env, StackKind::V)
}
fn make_xstack(o: &Opts, env: &Env) -> Result<Box<dyn Filter>> {
    make_stack(o, env, StackKind::X)
}

// ------------------------------------------------------------------ concat

struct Concat {
    n: usize,
    nv: usize,
    na: usize,
    cur: usize,
    queues: Vec<VecDeque<Frame>>,
    ended: Vec<bool>,
    /// End time of each input so far, in its output's time base (FFmpeg's `in->pts`).
    end: Vec<i64>,
    frames: Vec<u64>,
    /// Sum of the finished segments' lengths, in microseconds.
    delta_us: i64,
    /// The same without the last finished segment.
    before_last_us: i64,
    /// Silence still owed at the end of the segment: (output, next sample, end sample). An hour
    /// of it would not fit in memory at once.
    gaps: VecDeque<(usize, i64, i64)>,
    /// Whether the current segment's gaps were worked out.
    padded: bool,
    in_info: Vec<PadInfo>,
    out_info: Vec<PadInfo>,
}

impl Concat {
    /// Silent frames emitted per call.
    const GAP_CHUNKS: usize = 16;
    fn per(&self) -> usize {
        self.nv + self.na
    }
    fn out_tb(&self, o: usize) -> Q {
        match &self.out_info[o] {
            PadInfo::V(v) => v.tb,
            PadInfo::A(a) => a.tb,
        }
    }
    fn send(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) {
        let o = pad % self.per();
        let otb = self.out_tb(o);
        let delta = rescale(self.delta_us, Q::new(1, 1_000_000), otb);
        self.frames[pad] += 1;
        match f {
            Frame::V(mut v) => {
                let itb = match &self.in_info[pad] {
                    PadInfo::V(i) => i.tb,
                    _ => otb,
                };
                v.pts = rescale(v.pts, itb, otb);
                v.dur = rescale(v.dur, itb, otb);
                let n = self.frames[pad] as i64;
                // The mean frame duration so far (FFmpeg's concat ignores frame durations).
                self.end[pad] = if n >= 2 { ((v.pts as i128 * n as i128 + (n as i128 - 1) / 2) / (n as i128 - 1)) as i64 } else { v.pts };
                v.pts += delta;
                ctx.emit(o, Frame::V(v));
            }
            Frame::A(mut a) => {
                let itb = match &self.in_info[pad] {
                    PadInfo::A(i) => i.tb,
                    _ => otb,
                };
                a.pts = rescale(a.pts, itb, otb);
                self.end[pad] = a.pts + a.samples() as i64;
                a.pts += delta;
                ctx.emit(o, Frame::A(a));
            }
        }
    }
    /// The current segment ended on every pad: pad its audio with silence to the segment's
    /// end, move on and replay what the next segment queued.
    fn advance(&mut self, ctx: &mut Ctx) {
        while self.cur < self.n {
            let base = self.cur * self.per();
            if !(base..base + self.per()).all(|p| self.ended[p] && self.queues[p].is_empty()) {
                return;
            }
            let seg_us = (base..base + self.per()).map(|p| rescale(self.end[p], self.out_tb(p - base), Q::new(1, 1_000_000))).max().unwrap_or(0);
            if self.cur + 1 < self.n && !self.padded {
                for p in base + self.nv..base + self.per() {
                    let seg = rescale(seg_us, Q::new(1, 1_000_000), self.out_tb(p - base));
                    if self.end[p] < seg {
                        self.gaps.push_back((p - base, self.end[p], seg));
                    }
                }
                self.padded = true;
            }
            for _ in 0..Self::GAP_CHUNKS {
                let Some((o, have, seg)) = self.gaps.front_mut() else { break };
                let (o, at, k) = (*o, *have, (*seg - *have).min(4096));
                *have += k;
                if *have >= *seg {
                    self.gaps.pop_front();
                }
                let PadInfo::A(ai) = &self.out_info[o] else { continue };
                let delta = rescale(self.delta_us, Q::new(1, 1_000_000), ai.tb);
                ctx.emit(o, Frame::A(AFrame { pts: at + delta, data: vec![0.0; k as usize * ai.channels], channels: ai.channels, meta: vec![] }));
            }
            if !self.gaps.is_empty() {
                // The rest once these went downstream (`resume`).
                return;
            }
            self.padded = false;
            self.before_last_us = self.delta_us;
            self.delta_us += seg_us;
            self.cur += 1;
            if self.cur < self.n {
                let base = self.cur * self.per();
                for p in base..base + self.per() {
                    while let Some(f) = self.queues[p].pop_front() {
                        self.send(p, f, ctx);
                    }
                }
            }
        }
    }
}

impl Filter for Concat {
    fn inputs(&self) -> Vec<Media> {
        let seg: Vec<Media> = std::iter::repeat_n(Media::Video, self.nv).chain(std::iter::repeat_n(Media::Audio, self.na)).collect();
        seg.iter().cycle().take(self.n * seg.len()).copied().collect()
    }
    fn outputs(&self) -> Vec<Media> {
        std::iter::repeat_n(Media::Video, self.nv).chain(std::iter::repeat_n(Media::Audio, self.na)).collect()
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let per = self.per();
        let mut outs = vec![];
        for o in 0..per {
            let first = inputs[o].clone();
            for seg in 1..self.n {
                let p = seg * per + o;
                match (&first, &inputs[p]) {
                    (PadInfo::V(a), PadInfo::V(b)) => {
                        let (sa, sb) = (if a.sar.num > 0 { a.sar } else { Q::new(1, 1) }, if b.sar.num > 0 { b.sar } else { Q::new(1, 1) });
                        if (a.w, a.h) != (b.w, b.h) || sa.reduce() != sb.reduce() {
                            bail!(
                                "Input link in{p}:v{o} parameters (size {}x{}, SAR {}:{}) do not match the corresponding output link in0:v{o} parameters ({}x{}, SAR {}:{})",
                                b.w,
                                b.h,
                                sb.num,
                                sb.den,
                                a.w,
                                a.h,
                                sa.num,
                                sa.den
                            );
                        }
                    }
                    (PadInfo::A(a), PadInfo::A(b)) => {
                        if (a.rate, a.channels) != (b.rate, b.channels) {
                            return Err(unsupported(format!(
                                "concat: segment {seg} has {} Hz {} ch audio, the first {} Hz {} ch: add aresample={}{} to it first",
                                b.rate,
                                b.channels,
                                a.rate,
                                a.channels,
                                a.rate,
                                if a.channels != b.channels {
                                    format!(",aformat=channel_layouts={}", super::super::run::layout(a.channels))
                                } else {
                                    String::new()
                                }
                            )));
                        }
                    }
                    _ => bail!("concat: input {p} has the wrong media type"),
                }
            }
            // FFmpeg negotiates one format for all segments; a generator (`color`) adapts to
            // the real stream, so the output takes its range, matrix and depth.
            let real = (0..self.n).map(|s| &inputs[s * per + o]).find(|p| matches!(p, PadInfo::V(v) if !v.negotiable)).cloned();
            outs.push(match first {
                PadInfo::V(mut v) => {
                    if let Some(PadInfo::V(r)) = &real {
                        v.full_range = r.full_range;
                        v.matrix = r.matrix;
                        v.depth = r.depth;
                        v.chroma = r.chroma;
                        v.chroma_left = r.chroma_left;
                        v.negotiable = false;
                    }
                    v.tb = Q::new(1, 1_000_000);
                    v.pix = Pix::Yuv420p;
                    if (1..self.n).any(|s| inputs[s * per + o] != inputs[o] && matches!(&inputs[s * per + o], PadInfo::V(b) if b.fps != v.fps)) {
                        v.fps = Q::new(0, 1);
                    }
                    PadInfo::V(v)
                }
                a => a,
            });
        }
        self.in_info = inputs.to_vec();
        self.out_info = outs.clone();
        Ok(outs)
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let seg = pad / self.per();
        let f = match f {
            Frame::V(mut v) => {
                let PadInfo::V(i) = &self.in_info[pad] else { unreachable!() };
                let o = &self.out_info[pad % self.per()];
                let (full, matrix) = match o {
                    PadInfo::V(o) => (o.full_range, o.matrix),
                    _ => (i.full_range, i.matrix),
                };
                if (i.full_range, i.matrix) != (full, matrix) {
                    // A segment in another range or matrix (a generator's) is converted to the
                    // output's, as FFmpeg's auto-inserted scaler does.
                    let rgb = to_rgb(&v.img, i.full_range, i.matrix);
                    let (w, h) = (v.img.w(), v.img.h());
                    v.img = Img::Yuv(to_yuv(&Img::Packed { pix: Pix::Rgb24, w, h, data: rgb }, full, matrix));
                } else if !matches!(v.img, Img::Yuv(_)) {
                    v.img = Img::Yuv(to_yuv(&v.img, i.full_range, i.matrix));
                }
                Frame::V(v)
            }
            f => f,
        };
        if seg == self.cur {
            self.send(pad, f, ctx);
        } else if seg > self.cur {
            self.queues[pad].push_back(f);
        }
        Ok(())
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        self.ended[pad] = true;
        self.advance(ctx);
        Ok(())
    }
    fn closed(&self, pad: usize) -> bool {
        pad / self.per() < self.cur
    }
    fn wants(&self, pad: usize) -> bool {
        pad / self.per() <= self.cur
    }
    fn backlog(&self) -> bool {
        !self.gaps.is_empty()
    }
    /// The last segment's end, after the segments before it.
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        let last = &ends[(self.n - 1) * self.per()..];
        let us = last.iter().filter_map(|e| e.map(|(t, tb)| rescale(t, tb, Q::new(1, 1_000_000)))).max()?;
        Some((self.before_last_us + us, Q::new(1, 1_000_000)))
    }
    fn resume(&mut self, ctx: &mut Ctx) -> Result<()> {
        self.advance(ctx);
        Ok(())
    }
}

fn make_concat(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let n = super::pads_opt(o, &["n"], 2)?;
    let nv = super::pads_opt(o, &["v"], 1)?;
    let na = super::pads_opt(o, &["a"], 0)?;
    if n < 1 || nv < 0 || na < 0 || nv + na == 0 || n * (nv + na) > 1024 {
        bail!("concat: invalid n={n} v={nv} a={na}");
    }
    let (n, nv, na) = (n as usize, nv as usize, na as usize);
    let k = n * (nv + na);
    Ok(Box::new(Concat {
        n,
        nv,
        na,
        cur: 0,
        queues: (0..k).map(|_| VecDeque::new()).collect(),
        ended: vec![false; k],
        end: vec![0; k],
        frames: vec![0; k],
        delta_us: 0,
        before_last_us: 0,
        gaps: VecDeque::new(),
        padded: false,
        in_info: vec![],
        out_info: vec![],
    }))
}

// ------------------------------------------------------------------ reverse

/// Largest picture memory reverse holds (FFmpeg has no limit; past this, trim first).
const REVERSE_MAX_BYTES: usize = 8 << 30;

struct Reverse {
    frames: Vec<VFrame>,
    bytes: usize,
}

impl Filter for Reverse {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        Ok(vec![PadInfo::V(vinfo(&inputs[0], "reverse")?)])
    }
    fn push(&mut self, _pad: usize, f: Frame, _ctx: &mut Ctx) -> Result<()> {
        let f = vframe(f, "reverse")?;
        self.bytes += f.img.w() * f.img.h() * 3 / 2;
        if self.bytes > REVERSE_MAX_BYTES {
            bail!("reverse holds every frame in memory: over {} GiB; trim the clip first (trim=start=A:end=B,reverse)", REVERSE_MAX_BYTES >> 30);
        }
        self.frames.push(f);
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        let pts: Vec<(i64, i64)> = self.frames.iter().map(|f| (f.pts, f.dur)).collect();
        for (k, mut f) in std::mem::take(&mut self.frames).into_iter().rev().enumerate() {
            (f.pts, f.dur) = pts[k];
            ctx.emit(0, Frame::V(f));
        }
        Ok(())
    }
}

fn make_reverse(_: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(Reverse { frames: vec![], bytes: 0 }))
}

// ------------------------------------------------------------------ loop

struct Loop {
    loops: i64,
    size: usize,
    start: i64,
    time: Option<f64>,
    frames: Vec<VFrame>,
    cur: usize,
    /// Sum of the held frames' durations (one cycle), and what the repeats added so far.
    cycle: i64,
    shift: i64,
    count: i64,
    queue: VecDeque<VFrame>,
    info: Option<VInfo>,
}

impl Loop {
    fn frame_dur(&self, f: &VFrame) -> i64 {
        if f.dur > 0 {
            return f.dur;
        }
        let i = self.info.as_ref().unwrap();
        if i.fps.num > 0 {
            rescale(1, i.fps.inv(), i.tb).max(1)
        } else {
            1
        }
    }
    fn repeating(&self) -> bool {
        self.loops != 0 && self.size > 0 && self.frames.len() == self.size
    }
    fn take(&mut self, mut f: VFrame, ctx: &mut Ctx) {
        self.count += 1;
        let i = self.info.clone().unwrap();
        let by_start = self.start >= 0 && self.count >= self.start;
        let by_time = self.time.is_some_and(|t| f.pts as f64 * i.tb.f() >= t);
        if (by_start || by_time) && self.size > 0 && self.loops != 0 && self.frames.len() < self.size {
            self.cycle += self.frame_dur(&f);
            self.frames.push(f.clone());
        } else {
            f.pts += self.shift;
        }
        ctx.emit(0, Frame::V(f));
    }
}

impl Filter for Loop {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vinfo(&inputs[0], "loop")?;
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let f = vframe(f, "loop")?;
        if self.repeating() {
            self.queue.push_back(f);
        } else {
            self.take(f, ctx);
        }
        Ok(())
    }
    fn eof(&mut self, _pad: usize, _ctx: &mut Ctx) -> Result<()> {
        self.size = self.frames.len();
        Ok(())
    }
    fn endless(&self) -> bool {
        self.loops < 0
    }
    fn pending(&self) -> Option<f64> {
        if !self.repeating() {
            return None;
        }
        let i = self.info.as_ref().unwrap();
        let next = if self.cur == 0 { self.shift + self.cycle } else { self.shift };
        Some((self.frames[self.cur].pts + next) as f64 * i.tb.f())
    }
    fn pull(&mut self, ctx: &mut Ctx) -> Result<bool> {
        if !self.repeating() {
            return Ok(self.pending().is_some());
        }
        if self.cur == 0 {
            self.shift += self.cycle;
        }
        let mut out = self.frames[self.cur].clone();
        out.pts += self.shift;
        ctx.emit(0, Frame::V(out));
        self.cur += 1;
        if self.cur >= self.frames.len() {
            self.cur = 0;
            if self.loops > 0 {
                self.loops -= 1;
            }
        }
        if self.loops == 0 {
            self.frames.clear();
            while let Some(f) = self.queue.pop_front() {
                self.take(f, ctx);
            }
        }
        Ok(self.pending().is_some())
    }
    fn closed(&self, _pad: usize) -> bool {
        self.loops < 0 && self.repeating()
    }
    /// Later by every time the loop was played, the first included (measured).
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        let (t, tb) = ends[0]?;
        let i = self.info.as_ref()?;
        let played = if self.shift > 0 { self.shift + self.cycle } else { 0 };
        Some((rescale(t, tb, i.tb) + played, i.tb))
    }
    /// FFmpeg reads no input while it repeats.
    fn wants(&self, _pad: usize) -> bool {
        !self.repeating()
    }
}

fn make_loop(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let size = int_opt(o, &["size"], 0)?;
    if !(0..=32767).contains(&size) {
        bail!("loop: size {size} out of range (0-32767)");
    }
    Ok(Box::new(Loop {
        loops: int_opt(o, &["loop"], 0)?.max(-1),
        size: size as usize,
        start: int_opt(o, &["start"], 0)?,
        time: time_opt(o, &["time"])?,
        frames: vec![],
        cur: 0,
        cycle: 0,
        shift: 0,
        count: 0,
        queue: VecDeque::new(),
        info: None,
    }))
}

// ------------------------------------------------------------------ tpad

struct Tpad {
    start: i64,
    stop: i64,
    start_clone: bool,
    stop_clone: bool,
    color: [u8; 4],
    info: Option<VInfo>,
    fd: i64,
    started: bool,
    last: Option<VFrame>,
    next_pts: i64,
    left: i64,
    eof: bool,
    /// When the input ends, once it did.
    end: Option<End>,
    /// The start padding still to emit: frames done so far. `None`: all of it went out.
    lead: Option<i64>,
    /// The input's frames that arrived before the start padding was all out (the first one is
    /// what it clones).
    held: std::collections::VecDeque<VFrame>,
}

impl Tpad {
    /// Emit a few frames of the start padding, then the frames held behind it: ten seconds of
    /// 4K frames at once took 3.8 GB.
    fn lead_in(&mut self, ctx: &mut Ctx) {
        const CHUNK: i64 = 4;
        if let (Some(k), false) = (self.lead, self.held.is_empty()) {
            let end = (k + CHUNK).min(self.start);
            for k in k..end {
                // From zero, whatever the first frame's time (measured).
                let pts = k.saturating_mul(self.fd);
                let p = if self.start_clone {
                    let mut c = self.held[0].clone();
                    c.pts = pts;
                    c
                } else {
                    self.blank(pts)
                };
                ctx.emit(0, Frame::V(p));
            }
            self.lead = (end < self.start).then_some(end);
            if self.lead.is_some() {
                return;
            }
        }
        for _ in 0..CHUNK {
            let Some(mut f) = self.held.pop_front() else { return };
            f.pts = f.pts.saturating_add(self.start.saturating_mul(self.fd));
            if self.end.is_none() {
                self.next_pts = f.pts.saturating_add(self.fd);
            }
            self.last = Some(f.clone());
            ctx.emit(0, Frame::V(f));
        }
    }

    /// A padding frame of the colour, in the stream's pixel format.
    fn blank(&self, pts: i64) -> VFrame {
        let i = self.info.as_ref().unwrap();
        let mut f = VFrame { pts, dur: self.fd, img: Img::Yuv(solid(i.w, i.h, Cs::of(i).yuv(self.color))), key: false, meta: vec![], sei: vec![], mafd: None };
        super::convert(&mut f, i.pix, i.full_range, i.matrix);
        if i.pix == Pix::Rgba {
            if let Img::Packed { data, .. } = &mut f.img {
                data.chunks_exact_mut(4).for_each(|p| p[3] = self.color[3]);
            }
        }
        f
    }
}

impl Filter for Tpad {
    fn commutes_with_maps(&self) -> bool {
        // Clones only: padding with a colour makes pictures at the pad's declared size.
        (self.start == 0 || self.start_clone) && (self.stop == 0 || self.stop_clone)
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vinfo(&inputs[0], "tpad")?;
        if v.fps.num <= 0 {
            bail!("tpad: the input frame rate is unknown; add fps=N first");
        }
        self.fd = rescale(1, v.fps.inv(), v.tb).max(1);
        // Durations become frame counts at the input frame rate.
        let fr = v.fps.f();
        if self.start < 0 {
            self.start = (-(self.start + 1) as f64 / 1e6 * fr).round() as i64;
        }
        if self.stop < -1 {
            self.stop = (-(self.stop + 2) as f64 / 1e6 * fr).round() as i64;
        }
        // Frames keep their pixel format (RGBA keeps its alpha); only colour padding is made.
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let f = vframe(f, "tpad")?;
        if !self.started {
            self.started = true;
            self.lead = (self.start > 0).then_some(0);
        }
        self.held.push_back(f);
        if self.held.len() == 1 || self.lead.is_none() {
            self.lead_in(ctx);
        }
        Ok(())
    }
    fn backlog(&self) -> bool {
        !self.held.is_empty()
    }
    fn resume(&mut self, ctx: &mut Ctx) -> Result<()> {
        self.lead_in(ctx);
        Ok(())
    }
    fn eof(&mut self, _pad: usize, _ctx: &mut Ctx) -> Result<()> {
        self.eof = true;
        self.left = self.stop;
        // The end padding starts where the stream ends, not after its last frame.
        if let (Some((t, tb)), Some(i)) = (self.end, self.info.as_ref()) {
            self.next_pts = rescale(t, tb, i.tb).saturating_add(self.start.saturating_mul(self.fd));
        }
        Ok(())
    }
    fn ends_at(&mut self, _pad: usize, t: Option<End>) {
        self.end = t;
    }
    fn end_time(&mut self, _ends: &[Option<End>]) -> Option<End> {
        // Without end padding FFmpeg passes the input's end on, not moved by the start padding
        // (measured: tpad=start=5,fps=25 on 50 frames gives 54).
        let end = self.end?;
        Some(if self.stop == 0 { end } else { (self.next_pts, self.info.as_ref()?.tb) })
    }
    fn endless(&self) -> bool {
        self.left < 0
    }
    fn pending(&self) -> Option<f64> {
        if !self.eof || self.left == 0 || (self.stop_clone && self.last.is_none()) {
            return None;
        }
        Some(self.next_pts as f64 * self.info.as_ref().unwrap().tb.f())
    }
    fn pull(&mut self, ctx: &mut Ctx) -> Result<bool> {
        let f = if self.stop_clone {
            let mut c = self.last.clone().unwrap();
            c.pts = self.next_pts;
            c
        } else {
            self.blank(self.next_pts)
        };
        self.next_pts += self.fd;
        if self.left > 0 {
            self.left -= 1;
        }
        ctx.emit(0, Frame::V(f));
        Ok(self.pending().is_some())
    }
}

fn make_tpad(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let mode = |k: &str| -> Result<bool> {
        match o.get(k).unwrap_or("add") {
            "add" | "0" => Ok(false),
            "clone" | "1" => Ok(true),
            v => bail!("tpad: invalid {k} '{v}' (add, clone)"),
        }
    };
    // Durations are kept as negative microseconds until the frame rate is known.
    let start = match time_opt(o, &["start_duration"])? {
        Some(d) if d > 0.0 => {
            // The duration wins over a number of frames.
            let _ = o.get("start");
            -((d * 1e6).round() as i64) - 1
        }
        _ => int_opt(o, &["start"], 0)?.max(0),
    };
    let stop = match time_opt(o, &["stop_duration"])? {
        Some(d) if d > 0.0 => {
            let _ = o.get("stop");
            -((d * 1e6).round() as i64) - 2
        }
        _ => int_opt(o, &["stop"], 0)?.max(-1),
    };
    Ok(Box::new(Tpad {
        start,
        stop,
        start_clone: mode("start_mode")?,
        stop_clone: mode("stop_mode")?,
        color: color(o.get("color").unwrap_or("black"))?,
        info: None,
        fd: 1,
        started: false,
        last: None,
        next_pts: 0,
        left: 0,
        eof: false,
        end: None,
        lead: None,
        held: Default::default(),
    }))
}

// ------------------------------------------------------------------ sources in a graph

struct ColorSrc {
    info: VInfo,
    frames: i64,
    k: i64,
    pic: Option<Yuv>,
    c: [u8; 4],
}

impl Filter for ColorSrc {
    fn inputs(&self) -> Vec<Media> {
        vec![]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, _inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        Ok(vec![PadInfo::V(self.info.clone())])
    }
    fn push(&mut self, _pad: usize, _f: Frame, _ctx: &mut Ctx) -> Result<()> {
        Ok(())
    }
    fn endless(&self) -> bool {
        self.frames == i64::MAX
    }
    fn pending(&self) -> Option<f64> {
        (self.k < self.frames).then(|| self.k as f64 * self.info.tb.f())
    }
    fn pull(&mut self, ctx: &mut Ctx) -> Result<bool> {
        let i = &self.info;
        let pic = self.pic.get_or_insert_with(|| solid(i.w, i.h, Cs::of(i).yuv(self.c))).clone();
        ctx.emit(0, Frame::V(VFrame { pts: self.k, dur: 1, img: Img::Yuv(pic), key: true, meta: vec![], sei: vec![], mafd: None }));
        self.k += 1;
        Ok(self.pending().is_some())
    }
}

fn make_color(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let (w, h) = super::video::size(o.any(&["size", "s"]).unwrap_or("320x240"))?;
    let rate = super::super::args::parse_rate(o.any(&["rate", "r"]).unwrap_or("25"))?;
    if rate.num <= 0 || rate.den <= 0 {
        bail!("color: invalid rate");
    }
    check_size("color", w, h)?;
    let d = time_opt(o, &["duration", "d"])?.unwrap_or(-1.0);
    let frames = if d < 0.0 { i64::MAX } else { (d * rate.f()).ceil() as i64 };
    let sar = match o.get("sar") {
        Some(s) => super::super::args::parse_rate(s)?,
        None => Q::new(1, 1),
    };
    Ok(Box::new(ColorSrc {
        info: VInfo {
            w,
            h,
            pix: Pix::Yuv420p,
            tb: rate.inv(),
            fps: rate,
            sar,
            full_range: false,
            matrix: 6,
            chroma_left: false,
            yuva: false,
            named: None,
            depth: 8,
            chroma: 1,
            negotiable: true,
            prim_trc: (None, None),
        },
        frames,
        k: 0,
        pic: None,
        c: color(o.any(&["color", "c"]).unwrap_or("black"))?,
    }))
}

struct NullSrc {
    info: AInfo,
    nb: i64,
    total: i64,
    k: i64,
}

impl Filter for NullSrc {
    fn inputs(&self) -> Vec<Media> {
        vec![]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn configure(&mut self, _inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        Ok(vec![PadInfo::A(self.info.clone())])
    }
    fn push(&mut self, _pad: usize, _f: Frame, _ctx: &mut Ctx) -> Result<()> {
        Ok(())
    }
    fn endless(&self) -> bool {
        self.total == i64::MAX
    }
    fn pending(&self) -> Option<f64> {
        (self.k < self.total).then(|| self.k as f64 / self.info.rate as f64)
    }
    fn pull(&mut self, ctx: &mut Ctx) -> Result<bool> {
        let n = self.nb.min(self.total - self.k).max(0) as usize;
        let ch = self.info.channels;
        ctx.emit(0, Frame::A(AFrame { pts: self.k, data: vec![0.0; n * ch], channels: ch, meta: vec![] }));
        self.k += n as i64;
        Ok(self.pending().is_some())
    }
}

fn make_anullsrc(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let rate = int_opt(o, &["sample_rate", "r"], 44100)?;
    if !(1..=768_000).contains(&rate) {
        bail!("anullsrc: invalid sample rate {rate}");
    }
    let ch = super::audio::layout_channels(o.any(&["channel_layout", "cl"]).unwrap_or("stereo"))?;
    let nb = super::ranged_opt(o, &["nb_samples", "n"], 1024, 1, 65535)?;
    let d = time_opt(o, &["duration", "d"])?.unwrap_or(-1.0);
    let total = if d < 0.0 { i64::MAX } else { (d * rate as f64).round() as i64 };
    Ok(Box::new(NullSrc { info: AInfo { rate: rate as u32, channels: ch, tb: Q::new(1, rate), fmt: SampleFmt::Flt }, nb, total, k: 0 }))
}

// ------------------------------------------------------------------ subtitles, ass

/// What a subtitle style needs here (ASS units, scaled by the video height / PlayResY).
#[derive(Clone)]
struct SubStyle {
    size: f64,
    primary: [u8; 4],
    outline_c: [u8; 4],
    outline: f64,
    margin_v: f64,
    margin_l: f64,
    margin_r: f64,
    align: i32,
    italic: bool,
    bold: bool,
    family: String,
    /// The shadow's distance and colour (`Shadow`, `BackColour`).
    shadow: f64,
    back: [u8; 4],
    /// `BorderStyle=3`: a box of the outline's colour behind the text.
    boxed: bool,
    /// Extra room between letters (`Spacing`).
    spacing: f64,
    /// `\\pos`: where the text's anchor is, in script pixels.
    pos: Option<(f64, f64)>,
    /// The border is in script pixels (scaled with the video), else in video pixels.
    scaled_border: bool,
}

impl Default for SubStyle {
    /// FFmpeg's style for SRT: Arial 16 at PlayResY 288, white, black outline 1, bottom
    /// centre, MarginV 10.
    fn default() -> SubStyle {
        SubStyle {
            size: 16.0,
            primary: [255, 255, 255, 255],
            outline_c: [0, 0, 0, 255],
            outline: 1.0,
            margin_v: 10.0,
            margin_l: 10.0,
            margin_r: 10.0,
            align: 2,
            italic: false,
            bold: false,
            family: "Arial".into(),
            shadow: 0.0,
            back: [0, 0, 0, 255],
            boxed: false,
            spacing: 0.0,
            pos: None,
            scaled_border: true,
        }
    }
}

/// `&HAABBGGRR` (alpha 0 = opaque).
fn ass_color(s: &str) -> Option<[u8; 4]> {
    let h = s.trim().trim_start_matches("&H").trim_start_matches("&h").trim_end_matches('&');
    let v = u32::from_str_radix(h, 16).ok()?;
    Some([(v & 0xff) as u8, (v >> 8 & 0xff) as u8, (v >> 16 & 0xff) as u8, 255 - (v >> 24 & 0xff) as u8])
}

impl SubStyle {
    /// One field of a style. An error names a field whose value is not drawn as libass draws it.
    fn set(&mut self, k: &str, v: &str) -> Result<()> {
        let v = v.trim();
        let num = || v.parse::<f64>().map_err(|_| anyhow!("invalid {k}={v} in a subtitle style"));
        let colour = || ass_color(v).ok_or_else(|| anyhow!("invalid {k}={v} in a subtitle style (&HAABBGGRR)"));
        let plain = |ok: bool| if ok { Ok(()) } else { Err(unsupported(format!("subtitle style {k}={v} is not supported"))) };
        match k.trim().to_ascii_lowercase().as_str() {
            "fontsize" => self.size = num()?,
            "fontname" => self.family = v.trim_start_matches('@').to_string(),
            "primarycolour" | "primarycolor" => self.primary = colour()?,
            "outlinecolour" | "outlinecolor" | "tertiarycolour" => self.outline_c = colour()?,
            "backcolour" | "backcolor" => self.back = colour()?,
            "outline" => self.outline = num()?,
            "shadow" => self.shadow = num()?.max(0.0),
            "marginv" => self.margin_v = num()?,
            "marginl" => self.margin_l = num()?,
            "marginr" => self.margin_r = num()?,
            "italic" => self.italic = num()? != 0.0,
            "bold" => self.bold = num()? != 0.0,
            "spacing" => self.spacing = num()?,
            "borderstyle" => match v {
                "0" | "1" => self.boxed = false,
                "3" => self.boxed = true,
                _ => return plain(false),
            },
            "alignment" => self.align = num()? as i32,
            "underline" | "strikeout" | "angle" => return plain(num()? == 0.0),
            "scalex" | "scaley" => return plain(num()? == 100.0),
            "blur" => return plain(num()? == 0.0),
            // Karaoke's second colour, the names and the encodings draw nothing.
            "secondarycolour" | "secondarycolor" | "name" | "encoding" | "alphalevel" | "relativeto" => {}
            _ => return Err(unsupported(format!("subtitle style {k} is not supported"))),
        }
        Ok(())
    }

    /// The four faces this style draws with: regular, italic, bold, bold italic. Only those that
    /// are used are looked for.
    fn faces(&self, lines: &[String], dirs: &[std::path::PathBuf]) -> Result<Faces> {
        let mut out: Faces = [sub_font(); 4];
        for (k, f) in out.iter_mut().enumerate() {
            let (italic, bold) = (k & ITALIC as usize != 0, k & BOLD as usize != 0);
            if runs(lines, self.start()).any(|(_, l)| l as usize == k) {
                *f = super::fonts::find(&self.family, bold, italic, dirs)?;
            }
        }
        // The line metrics are the regular face's.
        if !runs(lines, self.start()).any(|(_, l)| l == 0) {
            out[0] = out[self.start() as usize];
        }
        Ok(out)
    }

    /// The look a cue starts with.
    fn start(&self) -> u8 {
        (self.bold as u8 * BOLD) | (self.italic as u8 * ITALIC)
    }
}

/// How a run of text looks: a sum of these.
const ITALIC: u8 = 1;
const BOLD: u8 = 2;

/// A font for each look.
type Faces = [super::fonts::Face; 4];

/// The drawn characters of a cue's lines, each with its look.
fn runs(lines: &[String], start: u8) -> impl Iterator<Item = (char, u8)> + '_ {
    let mut look = start;
    lines.iter().flat_map(|l| l.chars()).filter_map(move |c| match look_of(c) {
        Some(l) => {
            look = l;
            None
        }
        None => Some((c, look)),
    })
}

/// Text with override blocks (`{\\i1}`) as the characters to draw, its looks marked in it
/// ([`look_of`]). The tags that come before any text and hold for the whole cue go to `st`; one
/// that is not drawn here is an error that names it.
fn overrides(t: &str, st: &mut SubStyle) -> Result<String> {
    let mut out = String::new();
    let mut look = st.start();
    let mut drawn = false;
    // Tags wait for the text they change: after the last character they do nothing.
    let mut waiting: Vec<String> = vec![];
    let mut rest = t;
    let base = st.clone();
    while let Some(c) = rest.chars().next() {
        if c == '{' {
            if let Some(end) = rest.find('}') {
                waiting.extend(rest[1..end].split('\\').skip(1).map(|p| p.trim().to_string()).filter(|p| !p.is_empty()));
                rest = &rest[end + 1..];
                continue;
            }
        }
        for tag in waiting.drain(..) {
            let name_end = tag
                .char_indices()
                .skip(tag.starts_with(|c: char| c.is_ascii_digit()) as usize)
                .find(|(_, c)| !c.is_ascii_alphabetic())
                .map_or(tag.len(), |x| x.0);
            let (name, v) = tag.split_at(name_end);
            let v = v.trim();
            let on = |d: bool| if v.is_empty() { d } else { v != "0" };
            let no = || {
                Err(unsupported(format!("subtitle override tag \\{tag} is not supported (italic, bold, alignment, position and, for a whole cue, size, colours, font, border and shadow are)")))
            };
            let before = look;
            match name {
                "i" => look = (look & !ITALIC) | (on(base.italic) as u8 * ITALIC),
                "b" => look = (look & !BOLD) | (on(base.bold) as u8 * BOLD),
                "r" if v.is_empty() => look = base.start(),
                "an" => st.align = v.parse().ok().filter(|a| (1..=9).contains(a)).ok_or_else(|| anyhow!("invalid subtitle tag \\{tag}"))?,
                // The old numbering: 1-3 below, 5-7 above, 9-11 in the middle.
                "a" => {
                    st.align = match v.parse::<i32>().unwrap_or(0) {
                        n @ 1..=3 => n,
                        n @ 5..=7 => n + 2,
                        n @ 9..=11 => n - 5,
                        _ => return no(),
                    }
                }
                "pos" => {
                    let p: Vec<f64> = v.trim_matches(['(', ')']).split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    let [x, y] = p[..] else { return no() };
                    st.pos = Some((x, y));
                }
                "u" | "s" | "be" | "blur" | "q" | "frz" | "fr" | "frx" | "fry" | "fax" | "fay" if matches!(v, "" | "0") => {}
                "fscx" | "fscy" if v == "100" => {}
                _ => {
                    let field = match name {
                        "fs" => "FontSize",
                        "fn" => "FontName",
                        "c" | "1c" => "PrimaryColour",
                        "3c" => "OutlineColour",
                        "4c" => "BackColour",
                        "2c" => "SecondaryColour",
                        "bord" => "Outline",
                        "shad" => "Shadow",
                        "fsp" => "Spacing",
                        _ => return no(),
                    };
                    let mut new = st.clone();
                    new.set(field, v)?;
                    // A colour without alpha keeps the style's.
                    if name.ends_with('c') {
                        for (n, o) in [(&mut new.primary, st.primary), (&mut new.outline_c, st.outline_c), (&mut new.back, st.back)] {
                            n[3] = o[3];
                        }
                    }
                    let same = (new.size, new.primary, new.outline_c, new.back, new.outline, new.shadow, new.spacing)
                        == (st.size, st.primary, st.outline_c, st.back, st.outline, st.shadow, st.spacing)
                        && new.family == st.family;
                    if drawn && !same {
                        return no();
                    }
                    *st = new;
                }
            }
            if look != before {
                out.push(LOOKS[look as usize]);
            }
        }
        if let Some(r) = rest.strip_prefix("\\N").or(rest.strip_prefix("\\n")) {
            out.push('\n');
            rest = r;
        } else if let Some(r) = rest.strip_prefix("\\h") {
            out.push('\u{a0}');
            rest = r;
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
        drawn |= !c.is_whitespace();
    }
    // The look at the start is the style's: said once, in front.
    Ok(if base.start() != 0 { format!("{}{out}", LOOKS[base.start() as usize]) } else { out })
}

/// SubRip's tags as override blocks, as FFmpeg's reader turns them into ASS.
fn srt_overrides(raw: &str) -> Result<String> {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        if let (true, Some(end)) = (c == '<', rest.find('>').filter(|&e| !rest[..e].contains('\n'))) {
            let tag = rest[1..end].trim().to_ascii_lowercase();
            let (name, attrs) = tag.split_once(' ').unwrap_or((&tag, ""));
            let on = match name {
                "i" | "b" | "u" | "s" => format!("{{\\{name}1}}"),
                "/i" | "/b" | "/u" | "/s" => format!("{{\\{}0}}", &name[1..]),
                "font" => {
                    let mut s = String::new();
                    for a in attrs.split(' ').filter(|a| !a.is_empty()) {
                        let (k, v) = a.split_once('=').unwrap_or((a, ""));
                        let v = v.trim_matches(['"', '\'']);
                        match k {
                            "color" => {
                                let c = color(v)?;
                                s += &format!("{{\\c&H{:02X}{:02X}{:02X}&}}", c[2], c[1], c[0]);
                            }
                            "face" => s += &format!("{{\\fn{v}}}"),
                            "size" => s += &format!("{{\\fs{v}}}"),
                            _ => {}
                        }
                    }
                    s
                }
                "/font" => "{\\r}".into(),
                // Not a tag: text such as "a < b > c".
                _ => {
                    out.push('<');
                    rest = &rest[1..];
                    continue;
                }
            };
            out += &on;
            rest = &rest[end + 1..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    Ok(out)
}

fn ass_time(s: &str) -> Option<f64> {
    let p: Vec<&str> = s.trim().split(':').collect();
    if p.len() != 3 {
        return None;
    }
    Some(p[0].parse::<f64>().ok()? * 3600.0 + p[1].parse::<f64>().ok()? * 60.0 + p[2].parse::<f64>().ok()?)
}

/// Dialogue lines of an ASS/SSA script: (start, end, lines), the style and PlayResY.
/// Dialogue lines of an ASS/SSA script with the style each one names (Default when it names
/// none that exists), and PlayResY.
fn parse_ass(text: &str) -> Result<(Vec<Cue>, f64, f64)> {
    let mut play_y = 288.0;
    let mut play_x: Option<f64> = None;
    let mut style = SubStyle { scaled_border: false, ..SubStyle::default() };
    let mut styles: Vec<(String, SubStyle)> = vec![];
    let mut section = String::new();
    let mut style_fmt: Vec<String> = vec![];
    let mut ev_fmt: Vec<String> = vec![];
    let mut cues = vec![];
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim_end();
        if line.starts_with('[') {
            section = line.to_ascii_lowercase();
            continue;
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim_start();
        match (section.as_str(), k.trim()) {
            ("[script info]", "PlayResX") => play_x = v.trim().parse::<f64>().ok().filter(|x| x.is_finite() && *x > 0.0),
            ("[script info]", "PlayResY") => play_y = v.trim().parse::<f64>().ok().filter(|y| y.is_finite() && *y > 0.0).unwrap_or(288.0),
            ("[script info]", "ScaledBorderAndShadow") => style.scaled_border = v.trim().eq_ignore_ascii_case("yes"),
            (s, "Format") if s.contains("styles") => style_fmt = v.split(',').map(|x| x.trim().to_string()).collect(),
            (s, "Style") if s.contains("styles") => {
                let f: Vec<&str> = v.split(',').collect();
                let mut st = style.clone();
                let mut name = String::new();
                for (k, val) in style_fmt.iter().zip(&f) {
                    if k.eq_ignore_ascii_case("name") {
                        name = val.trim().to_ascii_lowercase();
                    }
                    st.set(k, val)?;
                }
                styles.push((name, st));
            }
            ("[events]", "Format") => ev_fmt = v.split(',').map(|x| x.trim().to_ascii_lowercase()).collect(),
            ("[events]", "Dialogue") => {
                let n = if ev_fmt.is_empty() { 10 } else { ev_fmt.len() };
                let f: Vec<&str> = v.splitn(n, ',').collect();
                let idx = |name: &str, d: usize| ev_fmt.iter().position(|x| x == name).unwrap_or(d);
                let (Some(a), Some(b), Some(t)) = (f.get(idx("start", 1)), f.get(idx("end", 2)), f.get(idx("text", n - 1))) else { continue };
                let (Some(a), Some(b)) = (ass_time(a), ass_time(b)) else { continue };
                let want = f.get(idx("style", 3)).map(|n| n.trim().to_ascii_lowercase()).unwrap_or_default();
                let st = styles
                    .iter()
                    .find(|x| x.0 == want)
                    .or_else(|| styles.iter().find(|x| x.0 == "default"))
                    .map(|x| x.1.clone())
                    .unwrap_or_else(|| style.clone());
                let mut st = st;
                let s = overrides(t, &mut st)?;
                cues.push((a, b, s.lines().map(|l| l.to_string()).collect(), st));
            }
            _ => {}
        }
    }
    // libass: without PlayResX, 4:3 of PlayResY.
    Ok((cues, play_y, play_x.unwrap_or(play_y * 4.0 / 3.0)))
}

/// What the text looks like from here on: private-use characters inside a cue line, never
/// drawn.
const LOOKS: [char; 4] = ['\u{e000}', '\u{e001}', '\u{e002}', '\u{e003}'];

fn look_of(c: char) -> Option<u8> {
    LOOKS.iter().position(|&l| l == c).map(|i| i as u8)
}

/// A subtitle: start, end (seconds), its lines and its style.
type Cue = (f64, f64, Vec<String>, SubStyle);

/// The ink mask grown by `r` pixels (a disc), for the outline.
fn dilate(mask: &[u8], w: usize, h: usize, rx: f64, ry: f64) -> (Vec<u8>, usize, usize, usize) {
    // An ellipse (libass strokes x and y with their own widths): distances measured in units of
    // the vertical radius.
    let (rx, ry) = (rx.max(0.0), ry.max(0.0));
    let ri = rx.max(ry).ceil() as usize;
    let k = if rx > 0.0 { ry / rx } else { 1.0 };
    let (ow, oh) = (w + 2 * ri, h + 2 * ri);
    let mut out = vec![0u8; ow * oh];
    let offs: Vec<(i64, i64, f64)> = (-(ri as i64)..=ri as i64)
        .flat_map(|dy| (-(ri as i64)..=ri as i64).map(move |dx| (dx, dy)))
        .filter_map(|(dx, dy)| {
            let d = ((dx as f64 * k).powi(2) + (dy * dy) as f64).sqrt();
            let cover = (ry + 0.5 - d).clamp(0.0, 1.0);
            (cover > 0.0).then_some((dx, dy, cover))
        })
        .collect();
    for y in 0..h {
        for x in 0..w {
            let a = mask[y * w + x];
            if a == 0 {
                continue;
            }
            for &(dx, dy, c) in &offs {
                let (ox, oy) = ((x + ri) as i64 + dx, (y + ri) as i64 + dy);
                let o = &mut out[oy as usize * ow + ox as usize];
                *o = (*o).max((a as f64 * c) as u8);
            }
        }
    }
    (out, ow, oh, ri)
}

struct Subtitles {
    cues: Vec<Cue>,
    /// Each cue's fonts.
    faces: Vec<Faces>,
    play_y: f64,
    play_x: f64,
    info: Option<VInfo>,
    /// Rendered layers of the cue shown last: (cue, [(mask, w, h, x, y, colour)]).
    cache: Option<(usize, Vec<(Vec<u8>, usize, usize, i64, i64, [u8; 4])>)>,
}

/// The Arial that ASS styles name: Liberation Sans (metric-compatible).
pub(crate) fn sub_font() -> &'static fontdue::Font {
    static F: std::sync::OnceLock<fontdue::Font> = std::sync::OnceLock::new();
    F.get_or_init(|| {
        fontdue::Font::from_bytes(&include_bytes!("../../../assets/LiberationSans-Regular.ttf")[..], fontdue::FontSettings::default()).expect("bundled font")
    })
}

/// The italic face fontconfig gives libass for Arial italic: Liberation Sans Italic.
pub(crate) fn sub_font_italic() -> &'static fontdue::Font {
    static F: std::sync::OnceLock<fontdue::Font> = std::sync::OnceLock::new();
    F.get_or_init(|| {
        fontdue::Font::from_bytes(&include_bytes!("../../../assets/LiberationSans-Italic.ttf")[..], fontdue::FontSettings::default()).expect("bundled font")
    })
}

/// The pen advance of each drawn character of `text` at `em` pixels per em (kerning and
/// `spacing` included; the marks take no room), with libass's widening of the last italic glyph
/// before upright text: its advance reaches the right edge of its slanted ink. `look`: the
/// state at the start of `text`.
fn advances(text: &str, em: f32, mut look: u8, fonts: &Faces, spacing: f32) -> Vec<(char, f32, u8)> {
    let mut out: Vec<(char, f32, u8)> = vec![];
    let mut prev: Option<(char, u8)> = None;
    for c in text.chars() {
        if let Some(new) = look_of(c) {
            // An italic run that ends (the mark sits where upright text follows, also when the
            // line was broken there): its last glyph is as wide as its ink.
            if look & ITALIC != 0 && new & ITALIC == 0 {
                if let Some(g) = out.last_mut().filter(|g| g.2 & ITALIC != 0) {
                    let m = fonts[g.2 as usize].metrics(g.0, em);
                    if m.width > 0 {
                        g.1 = g.1.max(m.xmin as f32 + m.width as f32);
                    }
                }
            }
            look = new;
            continue;
        }
        let f = fonts[look as usize];
        if let (Some((p, pl)), Some(last)) = (prev, out.last_mut()) {
            if pl == look {
                last.1 += f.horizontal_kern(p, c, em).unwrap_or(0.0);
            }
        }
        out.push((c, f.metrics(c, em).advance_width + spacing, look));
        prev = Some((c, look));
    }
    out
}

/// The advance width of a line at `em` pixels per em.
fn line_width(text: &str, em: f32, look: u8, fonts: &Faces, spacing: f32) -> f32 {
    advances(text, em, look, fonts, spacing).iter().map(|g| g.1).sum()
}

/// The look after `text`.
fn look_after(text: &str, look: u8) -> u8 {
    text.chars().rev().find_map(look_of).unwrap_or(look)
}

/// libass's line breaking for WrapStyle 0, on the line laid out in one row (pen positions
/// from the advances): break at the last space before the ink reaches `max`, then move a
/// line's last word down while that brings the two lines' ink widths closer. Italic markers
/// stay in place.
fn wrap_line(text: &str, em: f32, max: f32, look: u8, fonts: &Faces, spacing: f32) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    // Drawn glyphs: (char index, ink left, ink right, is space).
    let mut g: Vec<(usize, f32, f32, bool)> = vec![];
    let mut it = look;
    let adv = advances(text, em, look, fonts, spacing);
    let mut k = 0;
    let mut pen = 0f32;
    for (ci, &c) in chars.iter().enumerate() {
        if let Some(l) = look_of(c) {
            it = l;
            continue;
        }
        let m = fonts[it as usize].metrics(c, em);
        let (l, r) = if m.width > 0 { (pen + m.xmin as f32, pen + m.xmin as f32 + m.width as f32) } else { (pen, pen) };
        g.push((ci, l, r, c == ' '));
        pen += adv[k].1;
        k += 1;
    }
    if g.is_empty() {
        return vec![text.to_string()];
    }
    // Naive pass: line starts (glyph indices).
    let mut starts = vec![0usize];
    let mut last_space: Option<usize> = None;
    for i in 0..g.len() {
        let s1 = *starts.last().unwrap();
        let len = g[i].2 - g[s1].1;
        if len >= max && !g[i].3 {
            if let Some(b) = last_space.filter(|&b| b + 1 < g.len()) {
                starts.push(b + 1);
                last_space = None;
                if g[i].3 {
                    last_space = Some(i);
                }
                continue;
            }
        }
        if g[i].3 {
            last_space = Some(i);
        }
    }
    // The last non-space glyph before index `end` (exclusive), not before `start`.
    let last_ink = |start: usize, end: usize| -> usize {
        let mut e = end - 1;
        while e > start && g[e].3 {
            e -= 1;
        }
        e
    };
    // Rebalance soft breaks.
    let mut changed = true;
    let mut guard = 0;
    while changed && guard < 1000 {
        changed = false;
        guard += 1;
        for li in 1..starts.len() {
            let (s1, s2) = (starts[li - 1], starts[li]);
            let s3 = if li + 1 < starts.len() { starts[li + 1] } else { g.len() };
            let e1_old = last_ink(s1, s2);
            let mut w = e1_old;
            while w > s1 && !g[w].3 {
                w -= 1;
            }
            let mut e1 = w;
            while e1 > s1 && g[e1].3 {
                e1 -= 1;
            }
            if g[w].3 {
                w += 1;
            }
            if w == s1 {
                continue;
            }
            let e2 = last_ink(s2, s3);
            let l1 = g[e1_old].2 - g[s1].1;
            let l2 = g[e2].2 - g[s2].1;
            let l1n = g[e1].2 - g[s1].1;
            let l2n = g[e2].2 - g[w].1;
            if (l1n - l2n).abs() < (l1 - l2).abs() {
                starts[li] = w;
                changed = true;
            }
        }
    }
    // Lines as text: from a line's first glyph (with the markers just before it) to the next
    // line's, trailing spaces trimmed.
    let mut out = vec![];
    let mut from_char = 0usize;
    for li in 0..starts.len() {
        let to_char = if li + 1 < starts.len() { g[starts[li + 1]].0 } else { chars.len() };
        let mut v: Vec<char> = chars[from_char..to_char].to_vec();
        // Trailing spaces go, also those before an end mark ("ASS<off> " keeps the mark).
        while let Some(p) = v.iter().rposition(|&c| look_of(c).is_none()).filter(|&p| v[p] == ' ') {
            v.remove(p);
        }
        out.push(v.into_iter().collect());
        from_char = to_char;
    }
    out
}

/// One line of text at `em` pixels per em: its coverage mask (advance width x line height,
/// one pixel of margin), drawn with its pen starting `fx` (0..1) pixels right of the mask's
/// margin and its baseline `fy` (0..1) pixels below row `ceil(ascent) + 1`. `look`: the state at
/// the start of the line. Returns the mask, its size and the baseline row (ceil(ascent) + 1).
fn line_mask(text: &str, em: f32, look: u8, fonts: &Faces, spacing: f32, fx: f32, fy: f32) -> (Vec<u8>, usize, usize, f32) {
    let lm = fonts[0].horizontal_line_metrics(em).unwrap();
    let (asc, desc) = (lm.ascent.ceil(), (-lm.descent).ceil());
    let glyphs = advances(text, em, look, fonts, spacing);
    let pen_end: f32 = glyphs.iter().map(|g| g.1).sum();
    let w = (pen_end + fx).ceil().max(1.0) as usize + 3 + (asc as usize) / 4;
    let h = (asc + desc) as usize + 3;
    let base = asc + 1.0;
    let mut mask = vec![0u8; w * h];
    let mut pen = fx + 1.0;
    for &(c, adv, it) in &glyphs {
        let (m, bmp) = fonts[it as usize].rasterize(c, em);
        let gx = (pen + m.xmin as f32).round() as i64;
        let gy = (base + fy - (m.ymin as f32 + m.height as f32)).round() as i64;
        for j in 0..m.height {
            for i in 0..m.width {
                let v = bmp[j * m.width + i];
                let (x, y) = (gx + i as i64, gy + j as i64);
                if v > 0 && x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                    let a = &mut mask[y as usize * w + x as usize];
                    *a = a.saturating_add(v);
                }
            }
        }
        pen += adv;
    }
    (mask, w, h, base)
}

impl Subtitles {
    fn render(&self, k: usize, w: usize, h: usize) -> Vec<(Vec<u8>, usize, usize, i64, i64, [u8; 4])> {
        let scale = h as f64 / self.play_y;
        let st = &self.cues[k].3;
        // libass: the font size is the height from the OS/2 win ascent to the win descent.
        let fonts = &self.faces[k];
        let f = fonts[0];
        let lm = f.horizontal_line_metrics(f.units_per_em()).unwrap();
        // libass limits the size; here at twice the picture height (and the largest text
        // Retina draws).
        let size = (st.size * scale).clamp(1.0, (2.0 * h as f64).min(super::MAX_TEXT_PX as f64));
        let size = if size.is_finite() { size } else { 1.0 };
        let em = (size * f.units_per_em() as f64 / (lm.ascent - lm.descent) as f64) as f32;
        let lm2 = f.horizontal_line_metrics(em).unwrap();
        // libass: every line is ascender + descender high (the font size, unrounded).
        let (asc, line_h) = (lm2.ascent as f64, (lm2.ascent - lm2.descent) as f64);
        // Measured against libass (portrait 720x1280, 1280x720, 1920x1080; SRT, force_style,
        // ASS): its stroked border covers about 1.1x the width of a dilated coverage mask.
        let rk = 1.1;
        // Capped: a huge border costs ink x radius^2 and covers the picture anyway.
        // libass strokes the border with its own width per axis: Outline x (frame / PlayRes)
        // when the script scales borders, else in video pixels.
        let (bx, by) = if st.scaled_border { (w as f64 / self.play_x, scale) } else { (1.0, 1.0) };
        let outline = (st.outline * by * rk).clamp(0.0, 64.0);
        let outline_x = (st.outline * bx * rk).clamp(0.0, 64.0);
        // Lines longer than the space between the margins wrap as libass wraps them.
        let sx = w as f64 / self.play_x;
        let max_w = (self.play_x - st.margin_l - st.margin_r).max(1.0) * sx;
        let mut lines: Vec<String> = vec![];
        let spacing = (st.spacing * sx) as f32;
        let mut look = 0;
        for l in &self.cues[k].2 {
            lines.extend(wrap_line(l, em, max_w as f32, look, fonts, spacing));
            look = look_after(l, look);
        }
        let n = lines.len() as f64;
        let margin = st.margin_v * scale;
        // The first baseline, as libass places it.
        let first = match (st.align, st.pos) {
            (7..=9, Some((_, y))) => y * scale + asc,
            (4..=6, Some((_, y))) => y * scale - n * line_h / 2.0 + asc,
            (_, Some((_, y))) => y * scale - n * line_h + asc,
            (7..=9, _) => margin + asc,
            (4..=6, _) => (h as f64 - n * line_h) / 2.0 + asc,
            _ => h as f64 - margin - n * line_h + asc,
        };
        let mut layers = vec![];
        let mut fills = vec![];
        let mut shadows = vec![];
        let (shx, shy) = ((st.shadow * bx).round() as i64, (st.shadow * by).round() as i64);
        let mut look = 0;
        for (i, l) in lines.iter().enumerate() {
            let lw = line_width(l, em, look, fonts, spacing) as f64;
            let x0 = match (st.align, st.pos) {
                (1 | 4 | 7, Some((x, _))) => x * sx,
                (3 | 6 | 9, Some((x, _))) => x * sx - lw,
                (_, Some((x, _))) => x * sx - lw / 2.0,
                (1 | 4 | 7, _) => st.margin_l * sx,
                (3 | 6 | 9, _) => w as f64 - st.margin_r * sx - lw,
                _ => st.margin_l * sx + (max_w - lw) / 2.0,
            };
            let baseline = first + i as f64 * line_h;
            let (ix, iy) = (x0.floor(), baseline.floor());
            let (m, mw, mh, base) = line_mask(l, em, look, fonts, spacing, (x0 - ix) as f32, (baseline - iy) as f32);
            look = look_after(l, look);
            let x = ix as i64 - 1;
            let y = iy as i64 - base as i64;
            if st.boxed {
                // libass: one box per line, the outline's width around its advance box.
                let (ox, oy) = (st.outline * bx, st.outline * by);
                let (l, r) = ((x0 - ox).round() as i64, (x0 + lw + ox).round() as i64);
                let (t, b) = ((baseline - asc - oy).round() as i64, (baseline - asc + line_h + oy).round() as i64);
                let (bw, bh) = ((r - l).clamp(0, 4 * w as i64) as usize, (b - t).clamp(0, 4 * h as i64) as usize);
                if shx != 0 || shy != 0 {
                    shadows.push((vec![255; bw * bh], bw, bh, l + shx, t + shy, st.back));
                }
                layers.push((vec![255; bw * bh], bw, bh, l, t, st.outline_c));
            } else if outline > 0.0 || outline_x > 0.0 {
                let (d, dw, dh, r) = dilate(&m, mw, mh, outline_x, outline);
                if shx != 0 || shy != 0 {
                    shadows.push((d.clone(), dw, dh, x - r as i64 + shx, y - r as i64 + shy, st.back));
                }
                layers.push((d, dw, dh, x - r as i64, y - r as i64, st.outline_c));
            } else if shx != 0 || shy != 0 {
                shadows.push((m.clone(), mw, mh, x + shx, y + shy, st.back));
            }
            fills.push((m, mw, mh, x, y, st.primary));
        }
        shadows.extend(layers);
        shadows.extend(fills);
        shadows
    }
}

impl Filter for Subtitles {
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
        let mut v = vinfo(&inputs[0], "subtitles")?;
        self.info = Some(v.clone());
        v.pix = Pix::Yuv420p;
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut f = vframe(f, "subtitles")?;
        let i = self.info.clone().unwrap();
        let t = f.pts as f64 * i.tb.f();
        let tm = (t * 1000.0).round() / 1000.0;
        let shown = self.cues.iter().position(|c| c.0 <= tm && tm < c.1);
        if shown.is_none() && !matches!(f.img, Img::Yuv(_)) {
            f.img = Img::Yuv(to_yuv(&f.img, i.full_range, i.matrix));
        }
        if let Some(k) = shown {
            let mut y = into_yuv(std::mem::replace(&mut f.img, Img::Packed { pix: Pix::Gray, w: 0, h: 0, data: vec![] }), &i);
            if self.cache.as_ref().is_none_or(|c| c.0 != k) {
                self.cache = Some((k, self.render(k, y.w, y.h)));
            }
            let cs = Cs::of(&i);
            for (m, mw, mh, x, yy, c) in &self.cache.as_ref().unwrap().1 {
                super::blend_mask(&mut y, m, *mw, *mh, *x, *yy, *c, cs);
            }
            f.img = Img::Yuv(y);
        }
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
}

fn make_subs(o: &Opts, ass: bool) -> Result<Box<dyn Filter>> {
    let path = o.any(&["filename", "f"]).ok_or_else(|| anyhow!("{}: give the subtitle file (subtitles=sub.srt)", if ass { "ass" } else { "subtitles" }))?;
    if o.get("stream_index").or(o.get("si")).is_some_and(|v| v != "0") {
        return Err(unsupported("subtitles: stream_index other than 0 is not supported"));
    }
    crate::ff::stage::auxiliary(std::path::Path::new(path))?;
    let bytes = crate::media::read_limited(std::path::Path::new(path), 64 << 20).map_err(|e| anyhow!("Unable to open {path}: {e}"))?;
    if bytes.len() > 16 << 20 {
        bail!("{path}: subtitle files over 16 MiB are not read");
    }
    let name = if ass { "ass" } else { "subtitles" };
    let text = super::fonts::text_of(&bytes, if ass { None } else { o.get("charenc") }).map_err(|e| {
        if e.is::<super::super::args::Unsupported>() {
            e
        } else {
            anyhow!("{name}: {path}: {e}")
        }
    })?;
    // Line ends stay: they are whitespace.
    let text = super::fonts::visible(&text);
    super::only(o, &["alpha"], &["0", "false"], "subtitles: drawing on an alpha channel is not supported")?;
    super::only(o, &["shaping"], &["auto", "-1"], "ass: text is drawn without shaping")?;
    super::only(o, &["wrap_unicode"], &["auto", "-1"], "subtitles: lines break at spaces only")?;
    super::only(o, &["original_size"], &[""], "subtitles: the script's size cannot be changed")?;
    let dirs = super::fonts::dirs(o)?;
    let is_ass = ass || text.contains("[Events]") || text.contains("[Script Info]");
    let (mut cues, play_y, play_x) = if is_ass {
        parse_ass(&text)?
    } else {
        let cues = crate::edit::parse_srt(&text).map_err(|e| anyhow!("{path}: {e}"))?;
        let one = |c: crate::edit::Cue| -> Result<Cue> {
            let mut st = SubStyle::default();
            let s = overrides(&srt_overrides(c.raw.trim())?, &mut st)?;
            Ok((c.start, c.end, s.lines().map(|l| l.to_string()).collect(), st))
        };
        (cues.into_iter().map(one).collect::<Result<Vec<_>>>()?, 288.0, 384.0)
    };
    let mut forced = None;
    if let Some(fs) = o.get("force_style") {
        for kv in fs.split(',').filter(|s| !s.trim().is_empty()) {
            let (k, v) = kv.split_once('=').ok_or_else(|| anyhow!("{name}: force_style takes KEY=VALUE pairs, not '{kv}'"))?;
            if k.trim().eq_ignore_ascii_case("fontname") {
                forced = Some(v.trim().to_string());
            }
            for c in cues.iter_mut() {
                let before = c.3.start();
                c.3.set(k, v)?;
                // Bold and italic hold for the text, whose first mark is the old style's.
                if c.3.start() != before {
                    let first = c.2.first_mut();
                    if let Some(l) = first.filter(|l| before == 0 || l.starts_with(LOOKS[before as usize])) {
                        *l = format!("{}{}", LOOKS[c.3.start() as usize], l.trim_start_matches(LOOKS[before as usize]));
                    }
                }
            }
        }
    }
    let mut faces = vec![];
    let mut told = std::collections::HashSet::new();
    for (i, c) in cues.iter_mut().enumerate() {
        let f = match c.3.faces(&c.2, &dirs) {
            Ok(f) => f,
            // A script names the fonts of the machine it was made on. libass takes another one
            // when it is missing and says so.
            Err(e) if is_ass && forced.is_none() && e.is::<crate::ff::args::Unsupported>() && !super::fonts::is_bundled(&c.3.family) => {
                if told.insert(c.3.family.clone()) {
                    super::note(&format!("{name}: {e}; Liberation Sans is drawn"));
                }
                c.3.family = "Arial".into();
                c.3.faces(&c.2, &dirs)?
            }
            Err(e) => return Err(e),
        };
        for (ch, look) in runs(&c.2, 0) {
            super::fonts::check(
                &ch.to_string(),
                &[f[look as usize]],
                &c.3.family,
                &format!("{name}: cue {} (from {:.3} s, {:?})", i + 1, c.0, plain_text(&c.2)),
            )?;
        }
        faces.push(f);
    }
    Ok(Box::new(Subtitles { cues, faces, play_y, play_x, info: None, cache: None }))
}

/// The start of a cue's text, without the marks.
fn plain_text(lines: &[String]) -> String {
    lines.join(" / ").chars().filter(|&c| look_of(c).is_none()).take(40).collect()
}

fn make_subtitles(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_subs(o, false)
}
fn make_ass(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_subs(o, true)
}

// ------------------------------------------------------------------ registry

pub static FILTERS: &[FilterDef] = &[
    FilterDef {
        name: "overlay",
        help: "draw the second input on the first at x:y (expressions; enable, eof_action, shortest, alpha PNG)",
        shorthand: &["x", "y"],
        options: &["x", "y", "eof_action", "eval", "shortest", "format", "repeatlast", "alpha", "enable", "ts_sync_mode"],
        pads: "VV->V",
        make: make_overlay,
    },
    FilterDef {
        name: "hstack",
        help: "put the inputs side by side (same heights)",
        shorthand: &["inputs", "shortest"],
        options: &["inputs", "shortest"],
        pads: "VV->V",
        make: make_hstack,
    },
    FilterDef {
        name: "vstack",
        help: "put the inputs one above the other (same widths)",
        shorthand: &["inputs", "shortest"],
        options: &["inputs", "shortest"],
        pads: "VV->V",
        make: make_vstack,
    },
    FilterDef {
        name: "xstack",
        help: "lay the inputs out (layout=0_0|w0_0|0_h0|w0_h0, grid=2x2, fill)",
        shorthand: &["inputs", "layout", "grid", "shortest", "fill"],
        options: &["inputs", "layout", "grid", "shortest", "fill"],
        pads: "VV->V",
        make: make_xstack,
    },
    FilterDef {
        name: "concat",
        help: "join segments one after another (n segments, v video and a audio streams each)",
        shorthand: &[],
        options: &["n", "v", "a", "unsafe"],
        pads: "VV->V",
        make: make_concat,
    },
    FilterDef {
        name: "xfade",
        help: "cross-fade two clips (transition=fade|wipeleft|slideleft|dissolve|..., duration, offset)",
        shorthand: &[],
        options: &["transition", "duration", "offset", "expr"],
        pads: "VV->V",
        make: make_xfade,
    },
    FilterDef {
        name: "rotate",
        help: "rotate by an angle in radians (angle, ow, oh, fillcolor, bilinear; rotw(a), roth(a))",
        shorthand: &["angle", "out_w", "out_h", "fillcolor", "bilinear"],
        options: &["angle", "a", "out_w", "ow", "out_h", "oh", "fillcolor", "c", "bilinear"],
        pads: "V->V",
        make: make_rotate,
    },
    FilterDef {
        name: "reverse",
        help: "play the frames backwards (holds them all; trim first)",
        shorthand: &[],
        options: &[],
        pads: "V->V",
        make: make_reverse,
    },
    FilterDef {
        name: "loop",
        help: "repeat size frames from start, loop times (-1 forever)",
        shorthand: &["loop", "size", "start", "time"],
        options: &["loop", "size", "start", "time"],
        pads: "V->V",
        make: make_loop,
    },
    FilterDef {
        name: "tpad",
        help: "add frames before or after (start, stop, *_mode=add|clone, *_duration, color)",
        shorthand: &[],
        options: &["start", "stop", "start_mode", "stop_mode", "start_duration", "stop_duration", "color"],
        pads: "V->V",
        make: make_tpad,
    },
    FilterDef {
        name: "color",
        help: "a solid colour source (color, size, rate, duration)",
        shorthand: &["color", "size", "rate", "duration", "sar"],
        options: &["color", "c", "size", "s", "rate", "r", "duration", "d", "sar"],
        pads: "->V",
        make: make_color,
    },
    FilterDef {
        name: "anullsrc",
        help: "a silent audio source (channel_layout, sample_rate, duration)",
        shorthand: &["channel_layout", "sample_rate"],
        options: &["channel_layout", "cl", "sample_rate", "r", "nb_samples", "n", "duration", "d"],
        pads: "->A",
        make: make_anullsrc,
    },
    FilterDef {
        name: "subtitles",
        help: "burn SRT or ASS subtitles (filename, force_style=FontSize=24,Outline=2,MarginV=20)",
        shorthand: &["filename"],
        options: &["filename", "f", "original_size", "fontsdir", "alpha", "charenc", "stream_index", "si", "force_style", "wrap_unicode"],
        pads: "V->V",
        make: make_subtitles,
    },
    FilterDef {
        name: "ass",
        help: "burn ASS subtitles (filename)",
        shorthand: &["filename"],
        options: &["filename", "f", "original_size", "fontsdir", "alpha", "shaping"],
        pads: "V->V",
        make: make_ass,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn info(w: usize, h: usize, tb: Q) -> VInfo {
        VInfo {
            w,
            h,
            pix: Pix::Yuv420p,
            tb,
            fps: tb.inv(),
            sar: Q::new(1, 1),
            full_range: false,
            matrix: 1,
            chroma_left: false,
            yuva: false,
            named: None,
            depth: 8,
            chroma: 1,
            negotiable: false,
            prim_trc: (None, None),
        }
    }
    fn frame(pts: i64, w: usize, h: usize, y: u8) -> Frame {
        let mut p = solid(w, h, (y, 128, 128));
        p.y[0] = y;
        Frame::V(VFrame { pts, dur: 1, img: Img::Yuv(p), key: true, meta: vec![], sei: vec![], mafd: None })
    }
    fn run(f: &mut dyn Filter, input: impl FnOnce(&mut dyn Filter, &mut Ctx)) -> Vec<(usize, Frame)> {
        let mut out = vec![];
        let mut ctx = Ctx { out: &mut out, label: "t", addr: 0, class: "t", level: QUIET, json: None };
        input(f, &mut ctx);
        out
    }
    fn make(name: &str, args: &str, linked: usize) -> Box<dyn Filter> {
        let def = FILTERS.iter().chain(super::super::fade::FILTERS).find(|d| d.name == name).unwrap();
        (def.make)(&Opts::parse(Some(args), def.shorthand).unwrap(), &Env { index: 0, linked_inputs: linked, _p: std::marker::PhantomData }).unwrap()
    }
    fn luma(f: &Frame) -> Vec<u8> {
        match f {
            Frame::V(v) => match &v.img {
                Img::Yuv(y) => y.y.clone(),
                _ => panic!(),
            },
            _ => panic!(),
        }
    }

    #[test]
    fn xstack_layout_terms() {
        let s = [(320, 180), (640, 360)];
        assert_eq!(layout_coord("w0+w1", &s).unwrap(), 960);
        assert_eq!(layout_coord("h0+10", &s).unwrap(), 190);
        assert!(layout_coord("w5", &s).is_err());
    }

    #[test]
    fn overlay_repeats_a_still_and_blends_opaque_as_copy() {
        let mut f = make("overlay", "10:4", 2);
        let tb = Q::new(1, 25);
        f.configure(&[PadInfo::V(info(64, 32, tb)), PadInfo::V(info(8, 8, tb))]).unwrap();
        let out = run(f.as_mut(), |f, ctx| {
            f.push(1, frame(0, 8, 8, 200), ctx).unwrap();
            f.eof(1, ctx).unwrap();
            for k in 0..3 {
                f.push(0, frame(k, 64, 32, 50), ctx).unwrap();
            }
            f.eof(0, ctx).unwrap();
        });
        assert_eq!(out.len(), 3);
        for (_, fr) in &out {
            let y = luma(fr);
            assert_eq!(y[4 * 64 + 10], 200);
            assert_eq!(y[4 * 64 + 9], 50);
            assert_eq!(y[12 * 64 + 10], 50);
        }
    }

    #[test]
    fn overlay_shortest_ends_with_the_secondary() {
        let mut f = make("overlay", "shortest=1", 2);
        let tb = Q::new(1, 25);
        f.configure(&[PadInfo::V(info(16, 16, tb)), PadInfo::V(info(4, 4, tb))]).unwrap();
        let out = run(f.as_mut(), |f, ctx| {
            for k in 0..2 {
                f.push(1, frame(k, 4, 4, 200), ctx).unwrap();
            }
            f.eof(1, ctx).unwrap();
            for k in 0..6 {
                f.push(0, frame(k, 16, 16, 50), ctx).unwrap();
            }
        });
        assert_eq!(out.len(), 2);
        assert!(f.done());
    }

    #[test]
    fn hstack_places_inputs_side_by_side() {
        let mut f = make("hstack", "", 2);
        let tb = Q::new(1, 25);
        let o = f.configure(&[PadInfo::V(info(8, 4, tb)), PadInfo::V(info(6, 4, tb))]).unwrap();
        assert!(matches!(&o[0], PadInfo::V(v) if v.w == 14 && v.h == 4));
        let out = run(f.as_mut(), |f, ctx| {
            f.push(0, frame(0, 8, 4, 10), ctx).unwrap();
            f.push(1, frame(0, 6, 4, 90), ctx).unwrap();
            f.eof(0, ctx).unwrap();
            f.eof(1, ctx).unwrap();
        });
        assert_eq!(out.len(), 1);
        let y = luma(&out[0].1);
        assert_eq!((y[7], y[8], y[13]), (10, 90, 90));
    }

    #[test]
    fn concat_shifts_the_second_segment_and_pads_audio() {
        let mut f = make("concat", "n=2:v=1:a=1", 4);
        let tb = Q::new(1, 25);
        let a = AInfo { rate: 100, channels: 1, tb: Q::new(1, 100), fmt: SampleFmt::Flt };
        f.configure(&[PadInfo::V(info(4, 4, tb)), PadInfo::A(a.clone()), PadInfo::V(info(4, 4, tb)), PadInfo::A(a)]).unwrap();
        let out = run(f.as_mut(), |f, ctx| {
            for k in 0..3 {
                f.push(0, frame(k, 4, 4, 1), ctx).unwrap();
                f.push(2, frame(k, 4, 4, 2), ctx).unwrap();
            }
            f.push(1, Frame::A(AFrame { pts: 0, data: vec![0.5; 4], channels: 1, meta: vec![] }), ctx).unwrap();
            f.push(3, Frame::A(AFrame { pts: 0, data: vec![0.5; 4], channels: 1, meta: vec![] }), ctx).unwrap();
            for p in 0..4 {
                f.eof(p, ctx).unwrap();
            }
        });
        let v: Vec<i64> = out.iter().filter_map(|(o, fr)| if let (0, Frame::V(v)) = (o, fr) { Some(v.pts) } else { None }).collect();
        // 1/1000000 time base: three frames of 40 ms, then the second segment from 120 ms.
        assert_eq!(v, vec![0, 40_000, 80_000, 120_000, 160_000, 200_000]);
        let samples: usize = out.iter().filter_map(|(o, fr)| if let (1, Frame::A(a)) = (o, fr) { Some(a.samples()) } else { None }).sum();
        // 4 samples, silence up to 120 ms (12 samples), 4 samples.
        assert_eq!(samples, 16);
    }

    #[test]
    fn fade_in_by_frames_starts_black() {
        let mut f = make("fade", "in:0:4", 1);
        f.configure(&[PadInfo::V(info(4, 4, Q::new(1, 25)))]).unwrap();
        let out = run(f.as_mut(), |f, ctx| {
            for k in 0..6 {
                f.push(0, frame(k, 4, 4, 216), ctx).unwrap();
            }
        });
        let y: Vec<u8> = out.iter().map(|(_, fr)| luma(fr)[1]).collect();
        assert_eq!(y[0], 16);
        assert!(y[1] > 16 && y[1] < y[2] && y[2] < y[3]);
        assert_eq!(y[5], 216);
    }

    #[test]
    fn xfade_frame_count_is_offset_plus_second() {
        let mut f = make("xfade", "transition=wipeleft:duration=0.2:offset=0.2", 2);
        let tb = Q::new(1, 25);
        f.configure(&[PadInfo::V(info(8, 4, tb)), PadInfo::V(info(8, 4, tb))]).unwrap();
        let out = run(f.as_mut(), |f, ctx| {
            for k in 0..10 {
                f.push(0, frame(k, 8, 4, 10), ctx).unwrap();
                f.push(1, frame(k, 8, 4, 200), ctx).unwrap();
            }
            f.eof(0, ctx).unwrap();
            f.eof(1, ctx).unwrap();
        });
        // 5 frames of A, then 10 of B (the first ones blended).
        assert_eq!(out.len(), 15);
        assert_eq!(luma(&out[0].1)[1], 10);
        assert_eq!(luma(&out[14].1)[1], 200);
    }

    #[test]
    fn ass_dialogue_and_style() {
        let (cues, play, play_x) = parse_ass(
            "[Script Info]\nPlayResY: 360\n[V4+ Styles]\nFormat: Name, Fontsize, PrimaryColour, Outline, Alignment\nStyle: Default,30,&H0000FFFF,3,8\n[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,0:00:01.00,0:00:02.50,Default,Hi {\\i1}there\\Nnext, line\n",
        )
        .unwrap();
        assert_eq!((play, play_x), (360.0, 480.0));
        let st = &cues[0].3;
        assert_eq!((st.size, st.outline, st.align, st.primary), (30.0, 3.0, 8, [255, 255, 0, 255]));
        assert_eq!((cues[0].0, cues[0].1, cues[0].2.clone()), (1.0, 2.5, vec![format!("Hi {}there", LOOKS[ITALIC as usize]), "next, line".to_string()]));
    }

    #[test]
    fn ass_dialogue_uses_its_own_style() {
        let (cues, _, _) = parse_ass(
            "[V4+ Styles]\nFormat: Name, Fontsize\nStyle: Default,16\nStyle: Big,60\n[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,0:00:00.00,0:00:01.00,Default,a\nDialogue: 0,0:00:00.00,0:00:01.00,Big,b\nDialogue: 0,0:00:00.00,0:00:01.00,Nope,c\n",
        )
        .unwrap();
        assert_eq!(cues.iter().map(|c| c.3.size).collect::<Vec<_>>(), vec![16.0, 60.0, 16.0]);
    }

    #[test]
    fn xstack_layout_rejects_other_letters() {
        assert!(layout_coord("é0", &[(1, 1)]).is_err());
    }

    #[test]
    fn loop_repeats_then_continues() {
        let mut f = make("loop", "loop=2:size=2:start=0", 1);
        f.configure(&[PadInfo::V(info(4, 4, Q::new(1, 25)))]).unwrap();
        let out = run(f.as_mut(), |f, ctx| {
            for k in 0..4 {
                f.push(0, frame(k, 4, 4, k as u8 * 10), ctx).unwrap();
            }
            while f.pending().is_some() {
                f.pull(ctx).unwrap();
            }
        });
        let y: Vec<u8> = out.iter().map(|(_, fr)| luma(fr)[1]).collect();
        assert_eq!(y, vec![0, 10, 0, 10, 0, 10, 20, 30]);
    }
}
