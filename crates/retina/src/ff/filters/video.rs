//! Video filters: geometry (scale, crop, pad, flips, transpose), timing (select, fps, trim,
//! setpts), layout (tile, hstack, vstack, overlay), drawing (drawtext, drawbox), plumbing
//! (format, null, split, setsar, setdar, showinfo).
//!
//! Geometry and output pixels are checked against `ffmpeg`. The byte-exact scaler
//! is `ff::scaler_cr` with `ff::scaler_design`.

use super::super::expr::{Expr, Regs};
use super::super::filter::*;
use super::super::graph::Opts;
use super::super::scale::{self, Kernel};
use super::{bool_opt, color, convert, eval_with, int_opt, text_mask, to_yuv};
use crate::media::frame::Yuv;
use anyhow::{anyhow, bail, Result};

fn vin(inputs: &[PadInfo], name: &str) -> Result<VInfo> {
    match inputs.first() {
        Some(PadInfo::V(v)) => Ok(v.clone()),
        _ => bail!("{name} needs a video input"),
    }
}

fn vframe(f: Frame, name: &str) -> Result<VFrame> {
    match f {
        Frame::V(v) => Ok(v),
        Frame::A(_) => bail!("{name}: audio frame on a video pad"),
    }
}

fn yuv_mut(f: &mut VFrame, full: bool, matrix: u32) -> &mut Yuv {
    if !matches!(f.img, Img::Yuv(_)) {
        f.img = Img::Yuv(to_yuv(&f.img, full, matrix));
    }
    match &mut f.img {
        Img::Yuv(y) => y,
        _ => unreachable!(),
    }
}

// ------------------------------------------------------------------ scale

struct Scale {
    w: String,
    h: String,
    kernel: Kernel,
    force_ar: i32,
    divisible: i64,
    out: Option<(usize, usize)>,
    out_pix: Option<Pix>,
    /// in_color_matrix / in_range / out_color_matrix / out_range ("auto": None).
    in_m: Option<u32>,
    in_r: Option<bool>,
    out_m: Option<u32>,
    out_r: Option<bool>,
    /// (matrix, full range) of the input and of the output, after configure.
    cs: Option<((u32, bool), (u32, bool))>,
    /// The input's chroma is sited left (H.264/HEVC), for swscale's chroma grid.
    chroma_left_in: bool,
    /// Nothing downstream reads chroma ([`Filter::luma_only`]): only luma is scaled.
    luma_only: bool,
}

/// `bt709`, `bt601`, `bt2020`, ... as ISO/IEC 23091-2 matrix numbers; None for auto.
pub fn matrix_of(s: &str) -> Result<Option<u32>> {
    Ok(match s {
        "auto" => None,
        "bt709" | "1" => Some(1),
        "bt601" | "bt470" | "bt470bg" | "smpte170m" | "5" | "6" => Some(6),
        "bt2020" | "bt2020nc" | "bt2020ncl" | "9" => Some(9),
        _ => return Err(super::super::args::unsupported(format!("colour matrix '{s}' is not supported (auto, bt709, bt601, bt2020 are)"))),
    })
}

/// `tv`/`mpeg`/`limited` and `pc`/`jpeg`/`full`: full range or not; None for auto.
pub fn range_of(s: &str) -> Result<Option<bool>> {
    Ok(match s {
        "auto" | "unknown" => None,
        "tv" | "mpeg" | "limited" | "1" => Some(false),
        "pc" | "jpeg" | "full" | "2" => Some(true),
        _ => return Err(super::super::args::unsupported(format!("colour range '{s}' is not supported (auto, tv, pc are)"))),
    })
}

/// round(n / d) for n ≥ 0, d > 0, halves away from zero.
fn div_round(n: i64, d: i64) -> i64 {
    (2 * n + d) / (2 * d)
}

/// The output size of `scale=w:h`, written from FFmpeg's user documentation of the scale
/// filter (expressions, -1/-n, force_original_aspect_ratio, force_divisible_by) and black-box
/// runs of the `ffmpeg` binary. `force_ar` is 0 (disable), 1 (decrease) or 2 (increase).
fn scale_dims(w: &str, h: &str, iw: usize, ih: usize, sar: Q, force_ar: i32, divisible: i64) -> Result<(usize, usize)> {
    let (iwf, ihf) = (iw as f64, ih as f64);
    let sarf = if sar.num > 0 && sar.den > 0 { sar.f() } else { 1.0 };
    let ew = Expr::parse(w)?;
    let eh = Expr::parse(h)?;
    let mut regs = Regs::default();
    let eval = |e: &Expr, ow: f64, oh: f64, regs: &mut Regs| {
        let a = iwf / ihf;
        let vars = [
            ("iw", iwf),
            ("in_w", iwf),
            ("ih", ihf),
            ("in_h", ihf),
            ("ow", ow),
            ("out_w", ow),
            ("oh", oh),
            ("out_h", oh),
            ("a", a),
            ("sar", sarf),
            ("dar", a * sarf),
            ("hsub", 2.0),
            ("vsub", 2.0),
        ];
        eval_with(e, &vars, regs)
    };
    let w0 = eval(&ew, f64::NAN, f64::NAN, &mut regs)?;
    let hv = eval(&eh, w0, f64::NAN, &mut regs)?;
    let wv = eval(&ew, w0, hv, &mut regs)?;
    if wv.is_nan() || hv.is_nan() {
        bail!("scale: the size expressions '{w}:{h}' give no number");
    }
    let (mut ow, mut oh) = (wv as i64, hv as i64);
    let (iw, ih) = (iw as i64, ih as i64);
    // -n: keep the aspect ratio, divisible by n (-1: by 1).
    let fw = if ow < 0 { -ow } else { 1 };
    let fh = if oh < 0 { -oh } else { 1 };
    if ow < 0 && oh < 0 {
        (ow, oh) = (iw, ih);
    }
    if ow == 0 {
        ow = iw;
    }
    if oh == 0 {
        oh = ih;
    }
    if ow < 0 {
        ow = div_round(oh * iw, ih * fw) * fw;
    }
    if oh < 0 {
        oh = div_round(ow * ih, iw * fh) * fh;
    }
    if force_ar == 1 || force_ar == 2 {
        let d = divisible.max(1);
        let tw = div_round(oh * iw, ih * d) * d;
        let th = div_round(ow * ih, iw * d) * d;
        if force_ar == 1 {
            ow = ow.min(tw);
            oh = oh.min(th);
            if d > 1 {
                ow = ow / d * d;
                oh = oh / d * d;
            }
        } else {
            ow = ow.max(tw);
            oh = oh.max(th);
            if d > 1 {
                ow = (ow + d - 1) / d * d;
                oh = (oh + d - 1) / d * d;
            }
        }
        // A side that rounds to nothing falls back to the input's (as the ffmpeg binary does).
        if ow == 0 {
            ow = iw;
        }
        if oh == 0 {
            oh = ih;
        }
    }
    if !(1..=16384).contains(&ow) || !(1..=16384).contains(&oh) {
        bail!("scale: invalid output size {ow}x{oh}");
    }
    Ok((ow as usize, oh as usize))
}

impl Filter for Scale {
    fn scales_to(&self) -> Option<(usize, usize)> {
        if self.out_pix.is_some() {
            return None;
        }
        self.out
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
        let mut v = vin(inputs, "scale")?;
        let (w, h) = scale_dims(&self.w, &self.h, v.w, v.h, v.sar, self.force_ar, self.divisible)?;
        // The sample aspect ratio follows the change of shape (FFmpeg's scale).
        if v.sar.num > 0 {
            v.sar = Q::new(h as i64 * v.w as i64 * v.sar.num, w as i64 * v.h as i64 * v.sar.den).reduce();
        }
        v.w = w;
        v.h = h;
        if let Some(p) = self.out_pix {
            v.pix = p;
        }
        self.chroma_left_in = v.chroma_left;
        // swscale does not keep the chroma siting.
        v.chroma_left = false;
        let cin = (self.in_m.unwrap_or(v.matrix), self.in_r.unwrap_or(v.full_range));
        // What the output options do not name stays as the picture arrived, not as the input
        // options read it: `in_range=pc` alone converts to the picture's own range.
        let cout = (self.out_m.unwrap_or(v.matrix), self.out_r.unwrap_or(v.full_range));
        v.matrix = cout.0;
        v.full_range = cout.1;
        // BT.601 has two numbers (5 and 6): the same picture.
        let one = |c: (u32, bool)| (if matches!(c.0, 1 | 9) { c.0 } else { 6 }, c.1);
        let (cin, cout) = (one(cin), one(cout));
        self.cs = Some((cin, cout));
        self.out = Some((w, h));
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let f = self.map(vframe(f, "scale")?)?;
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
    fn as_map(&self) -> Option<&dyn MapFilter> {
        Some(self)
    }
    fn luma_only(&mut self) -> bool {
        self.luma_only = true;
        true
    }
}

impl Scale {
    /// The luma plane scaled, chroma left neutral (nobody reads it: [`Filter::luma_only`]).
    fn luma_planes(&self, p: &crate::media::frame::Planes, w: usize, h: usize) -> Yuv {
        let y = match self.exact(p.w, p.h, w, h).filter(|_| crate::ff::scaler_cr::handles(p)) {
            Some(plan) => crate::ff::scaler_cr::scale_luma(p, &plan),
            None => {
                let mut eight = None;
                let p = p.eight(&mut eight);
                scale::plane(p.y, p.w, p.h, p.sy, w, h, self.kernel, (0.0, 0.0))
            }
        };
        let c = w.div_ceil(2) * h.div_ceil(2);
        Yuv { w, h, y, u: vec![128; c], v: vec![128; c] }
    }
    /// swscale's own filters for this picture size, when the kernel has them (4:2:0 8-bit).
    fn exact(&self, sw: usize, sh: usize, dw: usize, dh: usize) -> Option<std::sync::Arc<crate::ff::scaler_cr::Plan>> {
        use crate::ff::scaler_cr::Algo;
        let algo = match self.kernel {
            Kernel::Bicubic => Algo::Bicubic,
            Kernel::Bilinear => Algo::Bilinear,
            Kernel::Lanczos => Algo::Lanczos,
            Kernel::Area => Algo::Area,
            Kernel::Neighbor => Algo::Point,
            Kernel::FastBilinear => return None,
        };
        crate::ff::scaler_cr::plan(sw, sh, dw, dh, algo, self.chroma_left_in)
    }
}

impl MapFilter for Scale {
    fn reads(&self) -> (bool, bool) {
        let plain = self.out.is_some() && self.out_pix.is_none() && self.cs.is_none_or(|(a, b)| a == b);
        (true, !(self.luma_only && plain))
    }
    fn map_planes(&self, p: &crate::media::frame::Planes) -> Option<Result<Img>> {
        let (w, h) = self.out?;
        if self.out_pix.is_some() || self.cs.is_some_and(|(a, b)| a != b) {
            return None;
        }
        if self.luma_only && p.a.is_none() {
            return Some(Ok(Img::Yuv(self.luma_planes(p, w, h))));
        }
        if let Some(plan) = self.exact(p.w, p.h, w, h).filter(|_| p.a.is_none() && crate::ff::scaler_cr::handles(p)) {
            return Some(Ok(Img::Yuv(crate::ff::scaler_cr::scale_planes(p, &plan))));
        }
        let mut eight = None;
        Some(Ok(Img::Yuv(scale::from_planes(&p.eight(&mut eight), w, h, self.kernel))))
    }
    fn map(&self, mut f: VFrame) -> Result<VFrame> {
        let (w, h) = self.out.ok_or_else(|| anyhow!("scale used before configure"))?;
        if (f.img.w(), f.img.h()) != (w, h) {
            if let (true, Img::Yuv(y), None) = (self.luma_only, &f.img, self.out_pix) {
                if self.cs.is_none_or(|(a, b)| a == b) {
                    f.img = Img::Yuv(self.luma_planes(&y.planes(), w, h));
                    return Ok(f);
                }
            }
            let exact = match &f.img {
                Img::Yuv(y) => self.exact(y.w, y.h, w, h).map(|plan| crate::ff::scaler_cr::scale_planes(&y.planes(), &plan)),
                _ => None,
            };
            f.img = match exact {
                Some(y) => Img::Yuv(y),
                None => scale::img(&f.img, w, h, self.kernel),
            };
        }
        if let Some(p) = self.out_pix {
            convert(&mut f, p, false, 1);
        }
        // A change of matrix or range converts YUV pictures; RGB ones only change their tag.
        if let (Some((cin, cout)), Img::Yuv(y)) = (self.cs, &f.img) {
            if cin != cout {
                f.img = Img::Yuv(recolor(y, cin, cout));
            }
        }
        Ok(f)
    }
}

/// A picture moved from one (matrix, full range) to another.
pub fn recolor(y: &Yuv, from: (u32, bool), to: (u32, bool)) -> Yuv {
    // A change of range alone keeps every sample in its plane: no trip through RGB. Luma is
    // rounded; chroma goes down to full range and up to limited range (measured on ffmpeg).
    if from.0 == to.0 {
        let table = |f: &dyn Fn(f64) -> f64| -> [u8; 256] { std::array::from_fn(|i| f(i as f64).floor().clamp(0.0, 255.0) as u8) };
        let (luma, chroma) = match to.1 {
            true => (table(&|v| (v - 16.0) * 255.0 / 219.0 + 0.5), table(&|v| (v - 128.0) * 255.0 / 224.0 + 128.0)),
            false => (table(&|v| v * 219.0 / 255.0 + 16.5), table(&|v| (v - 128.0) * 224.0 / 255.0 + 128.94)),
        };
        let through = |p: &[u8], t: &[u8; 256]| p.iter().map(|&b| t[b as usize]).collect::<Vec<u8>>();
        return Yuv { w: y.w, h: y.h, y: through(&y.y, &luma), u: through(&y.u, &chroma), v: through(&y.v, &chroma) };
    }
    let rgb = Img::Packed { pix: Pix::Rgb24, w: y.w, h: y.h, data: scale::yuv_to_rgb(y, from.1, from.0) };
    super::to_yuv(&rgb, to.1, to.0)
}

fn make_scale(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let (mut w, mut h) = (o.any(&["w", "width"]).unwrap_or("iw").to_string(), o.any(&["h", "height"]).unwrap_or("ih").to_string());
    if let Some(s) = o.any(&["s", "size"]) {
        let (a, b) = size(s)?;
        w = a.to_string();
        h = b.to_string();
    }
    // `scale=640x360` (a size as the first positional value).
    if let Some((a, b)) = w.split_once('x').filter(|(a, b)| a.parse::<u32>().is_ok() && b.parse::<u32>().is_ok()) {
        let (a, b) = (a.to_string(), b.to_string());
        w = a;
        h = b;
    }
    let force_ar = match o.get("force_original_aspect_ratio") {
        None | Some("disable") | Some("0") => 0,
        Some("decrease") | Some("1") => 1,
        Some("increase") | Some("2") => 2,
        Some(v) => bail!("scale: invalid force_original_aspect_ratio '{v}'"),
    };
    if (o.any(&["w", "width"]).is_some() || o.any(&["h", "height"]).is_some()) && o.any(&["s", "size"]).is_some() {
        bail!("scale: size and width or height expressions cannot be set at the same time");
    }
    // Sizes that change with the frame: the inputs and the outputs keep one size here.
    if o.get("eval").is_some_and(|v| v == "frame" || v == "1") {
        for e in [&w, &h] {
            let e = Expr::parse(e)?;
            if ["n", "t", "pos"].iter().any(|v| e.uses(v)) {
                return Err(super::super::args::unsupported("scale: eval=frame with a size that changes over time is not supported"));
            }
        }
    }
    super::only(o, &["interl"], &["0", "false", "-1"], "scale: interlaced scaling is not supported (progressive video only)")?;
    super::only(o, &["sws_dither"], &["auto"], "scale: the scaler's dither cannot be chosen")?;
    super::only(o, &["reset_sar"], &["0", "false"], "scale: the pixel shape always follows the size")?;
    for p in ["param0", "param1"] {
        super::only(o, &[p], &["default"], "scale: the kernel's parameters cannot be changed")?;
    }
    if o.get("out_color_matrix") == Some("auto") {
        bail!("scale: out_color_matrix has no auto (bt709, bt601, bt2020, ...)");
    }
    Ok(Box::new(Scale {
        w,
        h,
        kernel: Kernel::parse(o.get("flags").unwrap_or("bicubic"))?,
        force_ar,
        divisible: int_opt(o, &["force_divisible_by"], 1)?,
        out: None,
        out_pix: None,
        in_m: o.get("in_color_matrix").map(matrix_of).transpose()?.flatten(),
        in_r: o.get("in_range").map(range_of).transpose()?.flatten(),
        out_m: o.get("out_color_matrix").map(matrix_of).transpose()?.flatten(),
        out_r: o.get("out_range").map(range_of).transpose()?.flatten(),
        cs: None,
        chroma_left_in: false,
        luma_only: false,
    }))
}

/// `640x360` or a named size.
pub fn size(s: &str) -> Result<(usize, usize)> {
    let named = match s {
        "hd720" => Some((1280, 720)),
        "hd1080" => Some((1920, 1080)),
        "4k" | "uhd2160" => Some((3840, 2160)),
        "vga" => Some((640, 480)),
        "qvga" => Some((320, 240)),
        "svga" => Some((800, 600)),
        "nhd" => Some((640, 360)),
        _ => None,
    };
    if let Some(n) = named {
        return Ok(n);
    }
    let (a, b) = s.split_once('x').ok_or_else(|| anyhow!("invalid size '{s}'"))?;
    Ok((a.parse()?, b.parse()?))
}

// ------------------------------------------------------------------ crop

struct Crop {
    w: Expr,
    h: Expr,
    x: Expr,
    y: Expr,
    exact: bool,
    keep_aspect: bool,
    info: Option<VInfo>,
    out: (usize, usize),
    n: u64,
    regs: Regs,
}

impl Crop {
    fn vars(&self, iw: f64, ih: f64, ow: f64, oh: f64, x: f64, y: f64, n: f64, t: f64, sar: f64) -> [(&'static str, f64); 18] {
        [
            ("iw", iw),
            ("in_w", iw),
            ("ih", ih),
            ("in_h", ih),
            ("ow", ow),
            ("out_w", ow),
            ("oh", oh),
            ("out_h", oh),
            ("a", iw / ih),
            ("sar", sar),
            ("dar", iw / ih * sar),
            ("hsub", 2.0),
            ("vsub", 2.0),
            ("x", x),
            ("y", y),
            ("n", n),
            ("t", t),
            ("pos", f64::NAN),
        ]
    }
}

impl Filter for Crop {
    fn one_to_one(&self) -> bool {
        true
    }
    fn per_frame(&self) -> bool {
        [&self.w, &self.h, &self.x, &self.y].iter().all(|e| e.frame_local())
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let mut v = vin(inputs, "crop")?;
        let (iw, ih) = (v.w as f64, v.h as f64);
        let sar = if v.sar.num > 0 { v.sar.f() } else { 1.0 };
        let nan = f64::NAN;
        let mut regs = Regs::default();
        let ow0 = eval_with(&self.w, &self.vars(iw, ih, nan, nan, nan, nan, nan, nan, sar), &mut regs).unwrap_or(nan);
        let oh = eval_with(&self.h, &self.vars(iw, ih, ow0, nan, nan, nan, nan, nan, sar), &mut regs)?;
        let ow = eval_with(&self.w, &self.vars(iw, ih, ow0, oh, nan, nan, nan, nan, sar), &mut regs)?;
        if !(ow > 0.0 && oh > 0.0) {
            bail!("crop: invalid size {ow}x{oh}");
        }
        // FFmpeg's normalize_double: lrint (720 * 0.7 is 503.99999999999994: 504).
        let (mut ow, mut oh) = (ow.round_ties_even() as usize, oh.round_ties_even() as usize);
        if self.keep_aspect {
            // Keep the display aspect: adjust the sample aspect ratio.
            v.sar = Q::from_f64(sar * (iw / ih) / (ow as f64 / oh as f64), 1 << 20);
        }
        if !self.exact && v.pix == Pix::Yuv420p {
            ow &= !1;
            oh &= !1;
        }
        if ow > v.w || oh > v.h || ow == 0 || oh == 0 {
            bail!("crop: the area {ow}x{oh} is larger than the input {}x{}", v.w, v.h);
        }
        self.out = (ow, oh);
        v.w = ow;
        v.h = oh;
        self.info = Some(vin(inputs, "crop")?);
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut f = vframe(f, "crop")?;
        let info = self.info.clone().unwrap();
        let (iw, ih) = (info.w as f64, info.h as f64);
        let (ow, oh) = (self.out.0 as f64, self.out.1 as f64);
        let sar = if info.sar.num > 0 { info.sar.f() } else { 1.0 };
        let t = f.pts as f64 * info.tb.f();
        let mut regs = std::mem::take(&mut self.regs);
        let x0 = eval_with(&self.x, &self.vars(iw, ih, ow, oh, f64::NAN, f64::NAN, self.n as f64, t, sar), &mut regs)?;
        let y0 = eval_with(&self.y, &self.vars(iw, ih, ow, oh, x0, f64::NAN, self.n as f64, t, sar), &mut regs)?;
        let x0 = eval_with(&self.x, &self.vars(iw, ih, ow, oh, x0, y0, self.n as f64, t, sar), &mut regs)?;
        self.regs = regs;
        self.n += 1;
        let clampi = |v: f64, max: f64| -> usize {
            if v.is_nan() {
                0
            } else {
                v.round_ties_even().clamp(0.0, max.max(0.0)) as usize
            }
        };
        let mut x = clampi(x0, iw - ow);
        let mut y = clampi(y0, ih - oh);
        if !self.exact && info.pix == Pix::Yuv420p {
            x &= !1;
            y &= !1;
        }
        f.img = crop_img(&f.img, x, y, self.out.0, self.out.1);
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
}

pub fn crop_img(img: &Img, x: usize, y: usize, w: usize, h: usize) -> Img {
    match img {
        Img::Yuv(s) => {
            let (scw, dcw, dch) = (s.w.div_ceil(2), w.div_ceil(2), h.div_ceil(2));
            let mut o = Yuv { w, h, y: Vec::with_capacity(w * h), u: Vec::with_capacity(dcw * dch), v: Vec::with_capacity(dcw * dch) };
            for r in 0..h {
                o.y.extend_from_slice(&s.y[(y + r) * s.w + x..(y + r) * s.w + x + w]);
            }
            for r in 0..dch {
                let row = (y / 2 + r).min(s.h.div_ceil(2) - 1);
                let c0 = x / 2;
                let end = (c0 + dcw).min(scw);
                o.u.extend_from_slice(&s.u[row * scw + c0..row * scw + end]);
                o.v.extend_from_slice(&s.v[row * scw + c0..row * scw + end]);
                for _ in end - c0..dcw {
                    o.u.push(128);
                    o.v.push(128);
                }
            }
            Img::Yuv(o)
        }
        Img::Packed { pix, w: sw, data, .. } => {
            let bpp = data.len() / (sw * img.h()).max(1);
            let mut out = Vec::with_capacity(w * h * bpp);
            for r in 0..h {
                out.extend_from_slice(&data[((y + r) * sw + x) * bpp..((y + r) * sw + x + w) * bpp]);
            }
            Img::Packed { pix: *pix, w, h, data: out }
        }
    }
}

fn make_crop(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let e = |k: &[&str], d: &str| Expr::parse(o.any(k).unwrap_or(d));
    Ok(Box::new(Crop {
        w: e(&["w", "out_w"], "iw")?,
        h: e(&["h", "out_h"], "ih")?,
        x: e(&["x"], "(in_w-out_w)/2")?,
        y: e(&["y"], "(in_h-out_h)/2")?,
        exact: bool_opt(o, &["exact"], false)?,
        keep_aspect: bool_opt(o, &["keep_aspect"], false)?,
        info: None,
        out: (0, 0),
        n: 0,
        regs: Regs::default(),
    }))
}

// ------------------------------------------------------------------ select

pub struct Select {
    /// Decided at plan time (pushdown): pass every frame to output 0.
    bypass: bool,
    expr: Expr,
    outputs: usize,
    media: Media,
    tb: Q,
    vars: SelectVars,
    scene: bool,
    prev_luma: Option<(usize, usize, Vec<u8>)>,
    prev_mafd: f64,
    regs: Regs,
}

#[derive(Default)]
struct SelectVars {
    n: f64,
    selected_n: f64,
    prev_selected_n: f64,
    prev_pts: f64,
    prev_t: f64,
    prev_selected_pts: f64,
    prev_selected_t: f64,
    start_pts: f64,
    start_t: f64,
    consumed_samples_n: f64,
}

impl Select {
    /// Evaluate the expression for one frame and update the counters: the output pad, or -1.
    fn decide(&mut self, pts: i64, key: bool, scene: f64, samples: f64) -> Result<i64> {
        let t = pts as f64 * self.tb.f();
        let v = &mut self.vars;
        if v.n == 0.0 {
            v.start_pts = pts as f64;
            v.start_t = t;
        }
        let vars: [(&str, f64); 24] = [
            ("n", v.n),
            ("selected_n", v.selected_n),
            ("prev_selected_n", v.prev_selected_n),
            ("t", t),
            ("pts", pts as f64),
            ("prev_pts", v.prev_pts),
            ("prev_t", v.prev_t),
            ("prev_selected_pts", v.prev_selected_pts),
            ("prev_selected_t", v.prev_selected_t),
            ("start_pts", v.start_pts),
            ("start_t", v.start_t),
            ("scene", scene),
            ("key", if key { 1.0 } else { 0.0 }),
            ("pict_type", if key { 1.0 } else { 2.0 }),
            ("I", 1.0),
            ("P", 2.0),
            ("B", 3.0),
            ("PICT_TYPE_I", 1.0),
            ("PICT_TYPE_P", 2.0),
            ("PICT_TYPE_B", 3.0),
            ("pos", f64::NAN),
            ("samples_n", samples),
            ("consumed_samples_n", v.consumed_samples_n),
            ("interlace_type", 0.0),
        ];
        let res = eval_with(&self.expr, &vars, &mut self.regs)?;
        let out: i64 = if res == 0.0 {
            -1
        } else if res.is_nan() || res < 0.0 {
            0
        } else {
            ((res.ceil() as i64) - 1).min(self.outputs as i64 - 1)
        };
        let v = &mut self.vars;
        if res != 0.0 {
            v.prev_selected_n = v.n;
            v.prev_selected_pts = pts as f64;
            v.prev_selected_t = t;
            v.selected_n += 1.0;
            if !samples.is_nan() {
                v.consumed_samples_n += samples;
            }
        }
        v.n += 1.0;
        v.prev_pts = pts as f64;
        v.prev_t = t;
        Ok(out)
    }
}

/// Luma of a picture for scene detection: the Y plane itself when the picture has one.
fn luma(img: &Img) -> std::borrow::Cow<'_, [u8]> {
    match img {
        Img::Yuv(y) => std::borrow::Cow::Borrowed(&y.y),
        Img::Packed { pix: Pix::Gray, data, .. } => std::borrow::Cow::Borrowed(data),
        other => std::borrow::Cow::Owned(to_yuv(other, false, 1).y),
    }
}

/// The luma plane of a frame that is not passed on, moved out instead of copied.
fn take_luma(f: Frame, converted: Option<Vec<u8>>) -> Vec<u8> {
    if let Some(c) = converted {
        return c;
    }
    match f {
        Frame::V(vf) => match vf.img {
            Img::Yuv(y) => y.y,
            Img::Packed { data, .. } => data,
        },
        Frame::A(_) => Vec::new(),
    }
}

/// The score select compares: min(mafd, |mafd - previous mafd|) / 100 in 0..1, held in single
/// precision as FFmpeg's select holds it (a score printed with 6 decimals, or compared with a
/// threshold, can differ from the double in its last digit).
fn scene_score(mafd: f64, diff: f64) -> f64 {
    ((mafd.min(diff) / 100.0) as f32).clamp(0.0, 1.0) as f64
}

/// FFmpeg's scene change score of `cur` against `prev`: the mean absolute luma difference
/// (0-255), with the previous one, as min(mafd, |mafd - prev_mafd|).
pub fn scene_mafd(prev: &[u8], cur: &[u8]) -> f64 {
    super::sad::sad(prev, cur) as f64 / cur.len().max(1) as f64
}

impl Filter for Select {
    fn picture_blind(&self) -> bool {
        !self.scene && self.outputs == 1
    }
    fn inputs(&self) -> Vec<Media> {
        vec![self.media]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![self.media; self.outputs]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let i = inputs.first().cloned().ok_or_else(|| anyhow!("select needs an input"))?;
        self.tb = match &i {
            PadInfo::V(v) => v.tb,
            PadInfo::A(a) => a.tb,
        };
        Ok(vec![i; self.outputs])
    }
    fn pushdown(&mut self, frames: &[(i64, bool)]) -> Option<(Vec<bool>, bool)> {
        if self.scene || self.outputs != 1 || self.media != Media::Video || self.expr.uses("pos") {
            return None;
        }
        // Run the expression over the index alone: the same decisions as on the frames.
        let mut keep = vec![false; frames.len()];
        let saved = (std::mem::take(&mut self.vars), self.regs.clone());
        self.vars = SelectVars {
            prev_selected_n: f64::NAN,
            prev_pts: f64::NAN,
            prev_t: f64::NAN,
            prev_selected_pts: f64::NAN,
            prev_selected_t: f64::NAN,
            start_pts: f64::NAN,
            start_t: f64::NAN,
            ..Default::default()
        };
        for (i, &(pts, key)) in frames.iter().enumerate() {
            match self.decide(pts, key, f64::NAN, f64::NAN) {
                Ok(o) => keep[i] = o >= 0,
                Err(_) => {
                    (self.vars, self.regs) = saved;
                    return None;
                }
            }
        }
        (self.vars, self.regs) = saved;
        self.bypass = true;
        Some((keep, true))
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        if self.bypass {
            ctx.emit(0, f);
            return Ok(());
        }
        let (pts, key) = match &f {
            Frame::V(v) => (v.pts, v.key),
            Frame::A(a) => (a.pts, true),
        };
        let t = pts as f64 * self.tb.f();
        let mut scene = f64::NAN;
        // The luma kept for the next score: a copy only of a picture that goes on, or of one
        // that had to be converted.
        let mut converted: Option<Vec<u8>> = None;
        let mut dims = (0, 0);
        // Scored beside the decoder ([`Filter::scene_from_source`]): no luma kept here.
        let mut scored = false;
        let mut f = f;
        if self.scene {
            if let Frame::V(vf) = &mut f {
                scene = 0.0;
                if let Some(mafd) = vf.mafd.take() {
                    scored = true;
                    // NaN: no previous picture of the same size.
                    if !mafd.is_nan() {
                        let diff = (mafd - self.prev_mafd).abs();
                        scene = scene_score(mafd, diff);
                        self.prev_mafd = mafd;
                    }
                } else {
                    let cur = luma(&vf.img);
                    dims = (vf.img.w(), vf.img.h());
                    if let Some((pw, ph, prev)) = &self.prev_luma {
                        if (*pw, *ph) == dims {
                            let mafd = scene_mafd(prev, &cur);
                            let diff = (mafd - self.prev_mafd).abs();
                            scene = scene_score(mafd, diff);
                            self.prev_mafd = mafd;
                        }
                    }
                    if let std::borrow::Cow::Owned(c) = cur {
                        converted = Some(c);
                    }
                }
            }
        }
        let samples = if let Frame::A(a) = &f { a.samples() as f64 } else { f64::NAN };
        let out = self.decide(pts, key, scene, samples)?;
        let _ = t;
        let keep_luma = self.scene && !scored && matches!(f, Frame::V(_));
        if out >= 0 {
            if keep_luma {
                let l = match converted {
                    Some(c) => c,
                    None => match &f {
                        Frame::V(vf) => luma(&vf.img).into_owned(),
                        Frame::A(_) => unreachable!(),
                    },
                };
                self.prev_luma = Some((dims.0, dims.1, l));
            }
            if self.scene {
                if let Frame::V(vf) = &mut f {
                    vf.meta.push(("lavfi.scene_score".into(), format!("{scene:.6}")));
                }
            }
            ctx.emit(out as usize, f);
        } else if keep_luma {
            self.prev_luma = Some((dims.0, dims.1, take_luma(f, converted)));
        }
        Ok(())
    }
    fn scene_from_source(&mut self) -> bool {
        self.scene && self.media == Media::Video
    }
}

fn make_select(o: &Opts, media: Media) -> Result<Box<dyn Filter>> {
    let text = o.any(&["expr", "e"]).unwrap_or("1");
    let expr = Expr::parse(text)?;
    let n = super::pads_opt(o, &["outputs", "n"], 1)?.max(1) as usize;
    Ok(Box::new(Select {
        bypass: false,
        scene: expr.uses("scene"),
        expr,
        outputs: n,
        media,
        tb: Q::new(1, 1),
        vars: SelectVars {
            prev_selected_n: f64::NAN,
            prev_pts: f64::NAN,
            prev_t: f64::NAN,
            prev_selected_pts: f64::NAN,
            prev_selected_t: f64::NAN,
            start_pts: f64::NAN,
            start_t: f64::NAN,
            ..Default::default()
        },
        prev_luma: None,
        prev_mafd: 0.0,
        regs: Regs::default(),
    }))
}

// ------------------------------------------------------------------ showinfo

struct ShowInfo {
    info: Option<VInfo>,
    n: u64,
}

fn adler32(data: &[u8], mut a: u32, mut b: u32) -> (u32, u32) {
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (a, b)
}

impl Filter for ShowInfo {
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
        let v = vin(inputs, "showinfo")?;
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let f = vframe(f, "showinfo")?;
        let info = self.info.as_ref().unwrap();
        if self.n == 0 {
            ctx.info(&format!("config in time_base: {}, frame_rate: {}", info.tb, info.fps));
            ctx.info("config out time_base: 0/0, frame_rate: 0/0");
        }
        let planes: Vec<&[u8]> = match &f.img {
            Img::Yuv(y) => vec![&y.y[..], &y.u[..], &y.v[..]],
            Img::Packed { data, .. } => vec![&data[..]],
        };
        // FFmpeg starts its Adler-32 sums at 0, not 1 (measured).
        let (mut a, mut b) = (0u32, 0u32);
        let mut pcs = vec![];
        let mut means = vec![];
        let mut stdevs = vec![];
        for d in &planes {
            let (pa, pb) = adler32(d, 0, 0);
            pcs.push(format!("{:08X}", (pb << 16) | pa));
            let r = adler32(d, a, b);
            (a, b) = r;
            let n = d.len().max(1) as u64;
            let sum: u64 = d.iter().map(|&x| x as u64).sum();
            let sum2: u64 = d.iter().map(|&x| (x as u64) * (x as u64)).sum();
            means.push(format!("{}", (sum + n / 2) / n));
            let mean = sum as f64 / n as f64;
            stdevs.push(format!("{:.1}", (sum2 as f64 / n as f64 - mean * mean).max(0.0).sqrt()));
        }
        let pts_time = ts_str(f.pts, info.tb);
        let dur_time = ts_str(f.dur, info.tb);
        let key = if f.key { 1 } else { 0 };
        ctx.info(&format!(
            "n:{:4} pts:{:7} pts_time:{:<7} duration:{:7} duration_time:{:<7} fmt:{} cl:{} sar:{}/{} s:{}x{} i:P iskey:{} type:{} checksum:{:08X} plane_checksum:[{}] mean:[{}] stdev:[{}]",
            self.n,
            f.pts,
            pts_time,
            f.dur,
            dur_time,
            f.img.pix().name(),
            if info.chroma_left { "left" } else { "unspecified" },
            info.sar.num.max(1),
            info.sar.den.max(1),
            f.img.w(),
            f.img.h(),
            key,
            if f.key { 'I' } else { 'P' },
            (b << 16) | a,
            pcs.join(" "),
            means.join(" "),
            stdevs.join(" ")
        ));
        for (uuid, data) in &f.sei {
            let u: String = uuid.iter().enumerate().map(|(i, b)| format!("{}{b:02x}", if matches!(i, 4 | 6 | 8 | 10) { "-" } else { "" })).collect();
            ctx.info(&format!("  side data - H.26[45] User Data Unregistered SEI message: UUID={u}"));
            ctx.info(&format!("User Data={}", data.iter().map(|b| format!("{b:02x}")).collect::<String>()));
            ctx.info("");
        }
        let (range, space) = (if info.full_range { "pc" } else { "tv" }, matrix_name(info.matrix));
        ctx.info(&format!("color_range:{range} color_space:{space} color_primaries:{space} color_trc:{space}"));
        self.n += 1;
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
}

pub fn matrix_name(m: u32) -> &'static str {
    match m {
        1 => "bt709",
        5 => "bt470bg",
        6 => "smpte170m",
        9 => "bt2020nc",
        _ => "unknown",
    }
}

// ------------------------------------------------------------------ tile

struct Tile {
    cols: usize,
    rows: usize,
    nb: usize,
    margin: usize,
    padding: usize,
    color: [u8; 4],
    /// Places left empty in the first sheet.
    init_padding: usize,
    info: Option<VInfo>,
    sheet: Option<(VFrame, usize)>,
    emitted: u64,
}

impl Tile {
    fn place(&self, i: usize) -> (usize, usize) {
        let info = self.info.as_ref().unwrap();
        let (c, r) = (i % self.cols, i / self.cols);
        (self.margin + c * (info.w + self.padding), self.margin + r * (info.h + self.padding))
    }
    fn blank(&self, pts: i64, dur: i64) -> VFrame {
        let info = self.info.as_ref().unwrap();
        let w = self.margin * 2 + self.cols * info.w + (self.cols - 1) * self.padding;
        let h = self.margin * 2 + self.rows * info.h + (self.rows - 1) * self.padding;
        let (y, u, v) = super::Cs::of(info).yuv(self.color);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        VFrame {
            pts,
            dur,
            img: if info.pix == Pix::Yuv420p {
                Img::Yuv(Yuv { w, h, y: vec![y; w * h], u: vec![u; cw * ch], v: vec![v; cw * ch] })
            } else {
                Img::Packed { pix: info.pix, w, h, data: blank_packed(info, w, h, self.color) }
            },
            key: true,
            meta: vec![],
            sei: vec![],
            mafd: None,
        }
    }
    fn flush(&mut self, ctx: &mut Ctx) {
        if let Some((f, _)) = self.sheet.take() {
            self.emitted += 1;
            ctx.emit(0, Frame::V(f));
        }
    }
}

impl Filter for Tile {
    fn inputs_per_output(&self) -> Option<usize> {
        (self.init_padding == 0).then_some(self.nb)
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let mut v = vin(inputs, "tile")?;
        self.info = Some(v.clone());
        v.w = self.margin * 2 + self.cols * v.w + (self.cols - 1) * self.padding;
        v.h = self.margin * 2 + self.rows * v.h + (self.rows - 1) * self.padding;
        if v.fps.num > 0 {
            v.fps = Q::new(v.fps.num, v.fps.den * self.nb as i64).reduce();
        }
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut f = vframe(f, "tile")?;
        if self.sheet.is_none() {
            // A sheet has the time and the duration of its first picture, as FFmpeg's.
            let mut b = self.blank(f.pts, f.dur);
            b.meta = f.meta.clone();
            self.sheet = Some((b, std::mem::take(&mut self.init_padding)));
        }
        let info = self.info.clone().unwrap();
        let (sheet, idx) = self.sheet.as_mut().unwrap();
        let i = *idx;
        let (x, y) = {
            let (c, r) = (i % self.cols, i / self.cols);
            (self.margin + c * (info.w + self.padding), self.margin + r * (info.h + self.padding))
        };
        convert(&mut f, info.pix, info.full_range, info.matrix);
        match (&mut sheet.img, &f.img) {
            (Img::Yuv(dst), Img::Yuv(src)) => paste(dst, src, x, y),
            (Img::Packed { pix, w, h, data }, Img::Packed { w: sw, data: src, .. }) => paste_packed(data, (*w, *h), src, *sw, x, y, bpp(*pix)),
            _ => unreachable!("converted to the sheet's layout"),
        }
        *idx += 1;
        if *idx >= self.nb {
            self.flush(ctx);
            let _ = self.place(0);
        }
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        self.flush(ctx);
        Ok(())
    }
}

/// Bytes per pixel of a packed layout.
fn bpp(pix: Pix) -> usize {
    match pix {
        Pix::Rgb24 => 3,
        Pix::Rgba => 4,
        _ => 1,
    }
}

/// A `w` x `h` picture of one colour in the packed layout `pix`.
fn blank_packed(i: &VInfo, w: usize, h: usize, c: [u8; 4]) -> Vec<u8> {
    let px = match i.pix {
        // Gray samples are full range.
        Pix::Gray => {
            let y = super::Cs::of(i).yuv(c).0 as i32;
            vec![if i.full_range { y } else { ((y - 16) * 255 + 109) / 219 }.clamp(0, 255) as u8]
        }
        p => c[..bpp(p)].to_vec(),
    };
    px.repeat(w * h)
}

/// Copy a packed picture (`sw` pixels a row) into a `dw` x `dh` one at `(x, y)`.
fn paste_packed(dst: &mut [u8], (dw, dh): (usize, usize), src: &[u8], sw: usize, x: usize, y: usize, bpp: usize) {
    let n = sw.min(dw.saturating_sub(x)) * bpp;
    for (r, row) in src.chunks_exact((sw * bpp).max(1)).enumerate().take(dh.saturating_sub(y)) {
        let d = ((y + r) * dw + x) * bpp;
        dst[d..d + n].copy_from_slice(&row[..n]);
    }
}

/// Copy `src` into `dst` at `(x, y)` (both 4:2:0; `x`, `y` rounded down to even for chroma).
pub fn paste(dst: &mut Yuv, src: &Yuv, x: usize, y: usize) {
    for r in 0..src.h {
        let dy = y + r;
        if dy >= dst.h {
            break;
        }
        let n = src.w.min(dst.w.saturating_sub(x));
        dst.y[dy * dst.w + x..dy * dst.w + x + n].copy_from_slice(&src.y[r * src.w..r * src.w + n]);
    }
    let (scw, sch, dcw, dch) = (src.w.div_ceil(2), src.h.div_ceil(2), dst.w.div_ceil(2), dst.h.div_ceil(2));
    let (cx, cy) = (x / 2, y / 2);
    for r in 0..sch {
        let dy = cy + r;
        if dy >= dch {
            break;
        }
        let n = scw.min(dcw.saturating_sub(cx));
        dst.u[dy * dcw + cx..dy * dcw + cx + n].copy_from_slice(&src.u[r * scw..r * scw + n]);
        dst.v[dy * dcw + cx..dy * dcw + cx + n].copy_from_slice(&src.v[r * scw..r * scw + n]);
    }
}

fn make_tile(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let (cols, rows) = size(o.any(&["layout"]).unwrap_or("6x5"))?;
    if cols == 0 || rows == 0 {
        bail!("tile: invalid layout");
    }
    let nb = super::ranged_opt(o, &["nb_frames"], 0, 0, i32::MAX as i64)? as usize;
    if nb > cols * rows {
        bail!("tile: nb_frames {nb} must be less than or equal to {cols}x{rows}={}", cols * rows);
    }
    let nb = if nb == 0 { cols * rows } else { nb };
    super::only(o, &["overlap"], &["0"], "tile: sheets that share frames are not implemented")?;
    Ok(Box::new(Tile {
        cols,
        rows,
        nb,
        margin: super::ranged_opt(o, &["margin"], 0, 0, 1024)? as usize,
        padding: super::ranged_opt(o, &["padding"], 0, 0, 1024)? as usize,
        color: color(o.get("color").unwrap_or("black"))?,
        init_padding: match super::ranged_opt(o, &["init_padding"], 0, 0, i32::MAX as i64)? as usize {
            n if n >= nb => bail!("tile: init_padding {n} must be less than {nb}"),
            n => n,
        },
        info: None,
        sheet: None,
        emitted: 0,
    }))
}

// ------------------------------------------------------------------ drawtext

struct DrawText {
    text: String,
    /// `expansion=none`: the text as it is.
    plain: bool,
    size: Expr,
    look: super::TextLook,
    font: String,
    alpha: Option<Expr>,
    fix_bounds: bool,
    /// What `n` starts at.
    start_number: i64,
    color: [u8; 4],
    x: Expr,
    y: Expr,
    box_: bool,
    boxcolor: [u8; 4],
    /// Top, right, bottom, left.
    boxborderw: [i64; 4],
    borderw: i64,
    bordercolor: [u8; 4],
    shadow: (i64, i64),
    shadowcolor: [u8; 4],
    info: Option<VInfo>,
    n: u64,
    regs: Regs,
    enable: Option<Expr>,
}

/// `%{...}` expansion of drawtext's text (expansion=normal).
fn expand(text: &str, pts_t: f64, n: i64, regs: &mut Regs, vars: &[(&str, f64)]) -> Result<String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(p) = rest.find("%{") {
        out.push_str(&rest[..p]);
        let after = &rest[p + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[p..]);
            rest = "";
            break;
        };
        let inner = &after[..end];
        rest = &after[end + 1..];
        let mut parts = inner.splitn(3, ':');
        let fname = parts.next().unwrap_or("");
        let a1 = parts.next();
        let a2 = parts.next();
        match fname {
            "pts" => {
                let off = a2.map(|s| s.parse::<f64>().unwrap_or(0.0)).unwrap_or(0.0);
                let t = pts_t + off;
                match a1.unwrap_or("flt") {
                    "flt" => out.push_str(&format!("{t:.6}")),
                    "hms" | "hms24hh" => {
                        let neg = t < 0.0;
                        let ms = (t.abs() * 1000.0).round() as i64;
                        let (h, m, s, msec) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
                        let h = if a1 == Some("hms24hh") { h % 24 } else { h };
                        out.push_str(&format!("{}{:02}:{:02}:{:02}.{:03}", if neg { "-" } else { "" }, h, m, s, msec));
                    }
                    "localtime" | "gmtime" => out.push_str(&format!("{t:.6}")),
                    f => bail!("drawtext: unsupported pts format '{f}'"),
                }
            }
            "n" | "frame_num" => out.push_str(&n.to_string()),
            "e" | "expr" => {
                let v = eval_with(&Expr::parse(a1.unwrap_or("0"))?, vars, regs)?;
                out.push_str(&super::super::filter::g6(v));
            }
            "eif" => {
                let v = eval_with(&Expr::parse(a1.unwrap_or("0"))?, vars, regs)?;
                let fmt = a2.unwrap_or("d");
                let (f, width) = match fmt.split_once(':') {
                    // A text of more digits than this is a mistake, and Rust's own padding
                    // panics above 65535.
                    Some((f, w)) => match w.parse::<i64>() {
                        Ok(n) if n <= 4096 => (f, n.max(0) as usize),
                        Ok(n) => bail!("drawtext: %{{eif}}: {n} positions are too many (at most 4096)"),
                        Err(_) => bail!("drawtext: %{{eif}}: invalid number of positions '{w}'"),
                    },
                    None => (fmt, 0),
                };
                // A 32-bit integer, its bits for the unsigned formats.
                let iv = v as i32;
                out.push_str(&match f {
                    "x" => format!("{iv:0width$x}"),
                    "X" => format!("{iv:0width$X}"),
                    "u" => format!("{:0width$}", iv as u32),
                    "d" => format!("{iv:0width$}"),
                    _ => bail!("drawtext: %{{eif}}: invalid format '{f}' (x, X, d or u)"),
                });
            }
            f => bail!("drawtext: unsupported text expansion '%{{{f}}}'"),
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Whether drawtext's text is the same for a frame whatever frames came before it: no frame
/// number, and expansions with frame-local expressions.
fn text_frame_local(text: &str) -> bool {
    let mut rest = text;
    while let Some(p) = rest.find("%{") {
        let after = &rest[p + 2..];
        let Some(end) = after.find('}') else { break };
        let mut parts = after[..end].splitn(3, ':');
        let local = match parts.next().unwrap_or("") {
            "n" | "frame_num" => false,
            "e" | "expr" | "eif" => Expr::parse(parts.next().unwrap_or("0")).is_ok_and(|e| e.frame_local()),
            _ => true,
        };
        if !local {
            return false;
        }
        rest = &after[end + 1..];
    }
    true
}

impl Filter for DrawText {
    fn one_to_one(&self) -> bool {
        true
    }
    fn per_frame(&self) -> bool {
        let each = [Some(&self.x), Some(&self.y), Some(&self.size), self.alpha.as_ref(), self.enable.as_ref()];
        each.into_iter().flatten().all(|e| e.frame_local()) && (self.plain || text_frame_local(&self.text))
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vin(inputs, "drawtext")?;
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(PadInfo::V(v).into_v())])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut f = vframe(f, "drawtext")?;
        let info = self.info.clone().unwrap();
        let t = f.pts as f64 * info.tb.f();
        let (w, h) = (f.img.w() as f64, f.img.h() as f64);
        let n = self.n as i64 + self.start_number;
        self.n += 1;
        let sar = if info.sar.num > 0 { info.sar.f() } else { 1.0 };
        let base = [
            ("w", w),
            ("W", w),
            ("h", h),
            ("H", h),
            ("n", n as f64),
            ("t", t),
            ("main_w", w),
            ("main_h", h),
            ("sar", sar),
            ("dar", w / h * sar),
            ("hsub", 2.0),
            ("vsub", 2.0),
        ];
        if let Some(e) = &self.enable {
            if eval_with(e, &base, &mut self.regs)? == 0.0 {
                ctx.emit(0, Frame::V(f));
                return Ok(());
            }
        }
        let text = if self.plain { self.text.clone() } else { expand(&self.text, t, n, &mut self.regs, &base)? };
        let text = super::fonts::visible(&text);
        // FFmpeg's fontsize is a whole number of pixels.
        let size = eval_with(&self.size, &base, &mut self.regs)?;
        if size.is_nan() || size > super::MAX_TEXT_PX as f64 {
            bail!("drawtext: fontsize {size} is out of range (Retina draws text up to {} pixels)", super::MAX_TEXT_PX);
        }
        super::fonts::check(&text, &[self.look.face], &self.font, "drawtext: the text")?;
        let mask = text_mask(&text, size as f32, &self.look).map_err(|e| anyhow!("drawtext: {e}"))?;
        let (tw, th) = (mask.w as f64, mask.h as f64);
        let vars = [
            ("w", w),
            ("W", w),
            ("main_w", w),
            ("h", h),
            ("H", h),
            ("main_h", h),
            ("tw", tw),
            ("text_w", tw),
            ("th", th),
            ("text_h", th),
            ("lh", size * 1.17),
            ("line_h", size * 1.17),
            ("n", n as f64),
            ("t", t),
            ("max_glyph_w", size * 0.6),
            ("max_glyph_h", th),
            ("max_glyph_a", th),
            ("max_glyph_d", 0.0),
            ("x", f64::NAN),
            ("y", f64::NAN),
        ];
        let x = eval_with(&self.x, &vars, &mut self.regs)?;
        let mut vars2 = vars;
        vars2[18].1 = x;
        let y = eval_with(&self.y, &vars2, &mut self.regs)?;
        vars2[19].1 = y;
        let x = eval_with(&self.x, &vars2, &mut self.regs)?;
        let (mut x, mut y) = (x.round() as i64, y.round() as i64);
        if self.fix_bounds {
            // The whole text inside the picture, its left and top first.
            x = x.min(w as i64 - mask.w as i64).max(0);
            y = y.min(h as i64 - mask.h as i64).max(0);
        }
        let mut faded = 1.0;
        if let Some(a) = &self.alpha {
            let a = eval_with(a, &vars2, &mut self.regs)?;
            faded = if a.is_nan() { 0.0 } else { a.clamp(0.0, 1.0) };
        }
        let of = |c: [u8; 4]| [c[0], c[1], c[2], (c[3] as f64 * faded) as u8];
        let (dst, i, blend) = (&mut f.img, &info, super::AlphaDraw::Blend);
        if self.box_ {
            let [top, right, bottom, left] = self.boxborderw;
            super::draw_rect(dst, x - left, y - top, mask.w as i64 + left + right, mask.h as i64 + top + bottom, of(self.boxcolor), i, blend);
        }
        if self.shadow != (0, 0) {
            super::draw_mask(dst, &mask.alpha, mask.w, mask.h, x + self.shadow.0, y + self.shadow.1, of(self.shadowcolor), i, blend);
        }
        if self.borderw > 0 {
            let bw = self.borderw;
            for dy in -bw..=bw {
                for dx in -bw..=bw {
                    if dx * dx + dy * dy <= bw * bw && (dx, dy) != (0, 0) {
                        super::draw_mask(dst, &mask.alpha, mask.w, mask.h, x + dx, y + dy, of(self.bordercolor), i, blend);
                    }
                }
            }
        }
        super::draw_mask(dst, &mask.alpha, mask.w, mask.h, x, y, of(self.color), i, blend);
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
}

trait IntoV {
    fn into_v(self) -> VInfo;
}
impl IntoV for PadInfo {
    fn into_v(self) -> VInfo {
        match self {
            PadInfo::V(v) => v,
            PadInfo::A(_) => unreachable!(),
        }
    }
}

fn make_drawtext(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let text = match (o.get("text"), o.get("textfile")) {
        (Some(t), _) => t.to_string(),
        (None, Some(f)) => {
            crate::ff::stage::auxiliary(std::path::Path::new(f))?;
            crate::media::read_text(std::path::Path::new(f), 1 << 20).map_err(|e| anyhow!("drawtext: cannot read {f}: {e}"))?.trim_end_matches('\n').to_string()
        }
        (None, None) => bail!("drawtext: give text= or textfile="),
    };
    let shadow = (int_opt(o, &["shadowx"], 0)?, int_opt(o, &["shadowy"], 0)?);
    let size = Expr::parse(o.get("fontsize").unwrap_or("16")).map_err(|e| anyhow!("invalid value for fontsize: {e}"))?;
    if o.get("fontsize").is_some_and(|v| v.trim().eq_ignore_ascii_case("nan")) {
        bail!("invalid value 'nan' for fontsize");
    }
    // A constant size is checked before anything runs.
    if let Ok(v) = Expr::constant(o.get("fontsize").unwrap_or("16")) {
        if v.is_nan() || v > super::MAX_TEXT_PX as f64 {
            bail!("fontsize {v} is out of range (Retina draws text up to {} pixels)", super::MAX_TEXT_PX);
        }
    }
    let (face, font) = match (o.get("fontfile"), o.get("font")) {
        // As in FFmpeg, the file wins.
        (Some(f), _) => (super::fonts::file(f)?, f.to_string()),
        (None, Some(n)) => (super::fonts::find(n, false, false, &[])?, n.to_string()),
        (None, None) => (super::compose::sub_font(), "Liberation Sans (bundled)".to_string()),
    };
    let plain = match o.get("expansion").unwrap_or("normal") {
        "normal" | "1" => false,
        "none" | "0" => true,
        v => return Err(super::super::args::unsupported(format!("drawtext: expansion={v} is not supported (normal, none are)"))),
    };
    let align = match o.get("text_align").unwrap_or("left") {
        "left" | "L" | "TL" | "T+L" | "top+left" => 0,
        "center" | "C" | "TC" | "T+C" | "top+center" => 1,
        "right" | "R" | "TR" | "T+R" | "top+right" => 2,
        v => return Err(super::super::args::unsupported(format!("drawtext: text_align={v} is not supported (left, center and right are)"))),
    };
    super::only(o, &["y_align"], &["text", "0"], "drawtext: y is the top of the text here")?;
    super::only(o, &["reload"], &["0"], "drawtext: the file is read once")?;
    let spacing = int_opt(o, &["line_spacing"], 0)?;
    if !(-10_000..=10_000).contains(&spacing) {
        bail!("line_spacing {spacing} is out of range");
    }
    let borders: Vec<i64> = o
        .get("boxborderw")
        .map_or(Ok(vec![0]), |v| v.split('|').map(|x| x.trim().parse()).collect::<Result<_, _>>().map_err(|_| anyhow!("invalid boxborderw '{v}'")))?;
    // As in CSS: one for all, two for top/bottom and the sides, three, or the four from the top.
    let boxborderw = match borders[..] {
        [a] => [a; 4],
        [a, b] => [a, b, a, b],
        [a, b, c] => [a, b, c, b],
        [a, b, c, d] => [a, b, c, d],
        _ => bail!("boxborderw takes one to four widths"),
    };
    Ok(Box::new(DrawText {
        text,
        plain,
        size,
        look: super::TextLook { face, line_spacing: spacing as i32, tabsize: super::ranged_opt(o, &["tabsize"], 4, 0, 1000)? as usize, align },
        font,
        alpha: o.get("alpha").map(Expr::parse).transpose()?,
        fix_bounds: bool_opt(o, &["fix_bounds"], false)?,
        start_number: int_opt(o, &["start_number"], 0)?,
        color: color(o.get("fontcolor").unwrap_or("black"))?,
        x: Expr::parse(o.get("x").unwrap_or("0"))?,
        y: Expr::parse(o.get("y").unwrap_or("0"))?,
        box_: bool_opt(o, &["box"], false)?,
        boxcolor: color(o.get("boxcolor").unwrap_or("white"))?,
        boxborderw,
        borderw: {
            // The outline is drawn once per offset within its radius.
            let n = int_opt(o, &["borderw"], 0)?;
            if !(0..=256).contains(&n) {
                bail!("drawtext: borderw {n} is out of range (0 to at most 256)");
            }
            n
        },
        bordercolor: color(o.get("bordercolor").unwrap_or("black"))?,
        shadow,
        shadowcolor: color(o.get("shadowcolor").unwrap_or("black"))?,
        info: None,
        n: 0,
        regs: Regs::default(),
        enable: o.get("enable").map(Expr::parse).transpose()?,
    }))
}

// ------------------------------------------------------------------ fps

struct Fps {
    rate: Q,
    of_source: Option<Expr>,
    /// The input's frame rate (after configure; 0 when unknown).
    in_rate: Q,
    start_time: Option<f64>,
    round: i32,
    in_tb: Q,
    out_tb: Q,
    next_pts: Option<i64>,
    frames: Vec<VFrame>,
    last_end: Option<i64>,
    /// The input's end in the output time base, once it ended.
    upto: Option<i64>,
    /// When the input ends, once it did.
    end: Option<End>,
    /// `drain` stopped at [`FPS_CHUNK`] frames with more due.
    more: bool,
}

/// The most frames fps emits at once (see [`Filter::backlog`]).
const FPS_CHUNK: usize = 16;

impl Fps {
    /// av_rescale_q_rnd: exact rational arithmetic (in floating point 300 ms at 5 fps is
    /// 1.4999..., which rounded to the wrong output frame).
    fn rescale_round(&self, ts: i64, from: Q, to: Q) -> i64 {
        let n = ts as i128 * from.num as i128 * to.den as i128;
        let d = from.den as i128 * to.num as i128;
        if d == 0 {
            return 0;
        }
        let (n, d) = if d < 0 { (-n, -d) } else { (n, d) };
        let floor = n.div_euclid(d);
        let exact = n.rem_euclid(d) == 0;
        (match self.round {
            // up
            1 => floor + (!exact) as i128,
            // down
            2 => floor,
            // zero
            3 if n < 0 => floor + (!exact) as i128,
            3 => floor,
            // near: half away from zero
            _ => {
                let twice = 2 * n.rem_euclid(d);
                if twice > d || (twice == d && n >= 0) {
                    floor + 1
                } else {
                    floor
                }
            }
        }) as i64
    }
    /// Emit the output frames due so far, at most [`FPS_CHUNK`] per call (`more` then says
    /// that the executor should call again: a 25 fps input at fps=1001000 repeats each picture
    /// 40,040 times). `upto`: the input's end, once it ended.
    fn drain(&mut self, ctx: &mut Ctx) {
        let mut n = 0;
        self.more = false;
        loop {
            let Some(next) = self.next_pts else { return };
            if self.frames.is_empty() {
                return;
            }
            if self.frames.len() >= 2 && self.frames[1].pts <= next {
                self.frames.remove(0);
                continue;
            }
            if self.frames.len() < 2 {
                // Need the next frame (or the end) to know whether frame 0 still covers `next`.
                match self.upto {
                    Some(end) if next < end => {}
                    _ => return,
                }
            }
            if n == FPS_CHUNK {
                self.more = true;
                return;
            }
            let mut out = self.frames[0].clone();
            out.pts = next;
            out.dur = 1;
            self.next_pts = Some(next + 1);
            ctx.emit(0, Frame::V(out));
            n += 1;
        }
    }
}

impl Filter for Fps {
    fn picture_blind(&self) -> bool {
        true
    }
    fn commutes_with_maps(&self) -> bool {
        // Only when it drops (almost) nothing: a map moved ahead of it works on every frame.
        self.in_rate.num > 0 && self.in_rate.den > 0 && self.rate.f() >= self.in_rate.f() * 0.99
    }
    fn pushdown(&mut self, frames: &[(i64, bool)]) -> Option<(Vec<bool>, bool)> {
        if frames.is_empty() || self.start_time.is_some() {
            return None;
        }
        // Replay `drain` on the index: the frames it shows, plus the first and last (they set
        // where the output starts and ends).
        let r: Vec<i64> = frames.iter().map(|f| self.rescale_round(f.0, self.in_tb, self.out_tb)).collect();
        let mut keep = vec![false; frames.len()];
        keep[0] = true;
        keep[frames.len() - 1] = true;
        let mut buf: std::collections::VecDeque<usize> = Default::default();
        let mut next = r[0];
        for i in 0..frames.len() {
            buf.push_back(i);
            while buf.len() >= 2 {
                if r[buf[1]] <= next {
                    buf.pop_front();
                    continue;
                }
                // buf[0] is shown on every tick until the next frame is due.
                keep[buf[0]] = true;
                next = r[buf[1]];
            }
        }
        for &i in &buf {
            keep[i] = true;
        }
        Some((keep, false))
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let mut v = vin(inputs, "fps")?;
        self.in_tb = v.tb;
        self.in_rate = v.fps;
        if let Some(e) = &self.of_source {
            let source = if v.fps.num > 0 { v.fps.f() } else { f64::NAN };
            let r = eval_with(e, &[("source_fps", source)], &mut Regs::default())?;
            if !r.is_finite() || r <= 0.0 {
                bail!("fps: the rate of the input is not known");
            }
            self.rate = super::super::args::parse_rate(&format!("{r}"))?;
        }
        self.out_tb = self.rate.inv();
        v.tb = self.out_tb;
        v.fps = self.rate;
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut f = vframe(f, "fps")?;
        let end = f.pts + f.dur.max(1);
        let exact = rescale(f.pts, self.in_tb, self.out_tb);
        f.pts = self.rescale_round(f.pts, self.in_tb, self.out_tb);
        let _ = exact;
        self.last_end = Some(end);
        if self.next_pts.is_none() {
            self.next_pts = Some(match self.start_time {
                // Exactly: 0.3 s at 5 fps is tick 1.5, which rounds to 2.
                Some(s) => self.rescale_round((s * 1e6).round() as i64, Q::new(1, 1_000_000), self.out_tb),
                None => f.pts,
            });
        }
        if let Some(s) = self.start_time {
            let _ = s;
        }
        self.frames.push(f);
        self.drain(ctx);
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        // The last frame covers up to the end of the stream.
        let end = self.end.or(self.last_end.map(|e| (e, self.in_tb)));
        if let Some((t, tb)) = end {
            self.upto = Some(self.rescale_round(t, tb, self.out_tb));
            self.drain(ctx);
        }
        Ok(())
    }
    fn ends_at(&mut self, _pad: usize, t: Option<End>) {
        self.end = t;
    }
    fn end_time(&mut self, _ends: &[Option<End>]) -> Option<End> {
        self.end?;
        self.upto.map(|t| (t, self.out_tb))
    }
    fn backlog(&self) -> bool {
        self.more
    }
    fn resume(&mut self, ctx: &mut Ctx) -> Result<()> {
        self.drain(ctx);
        Ok(())
    }
}

fn make_fps(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    // A rate, or an expression of the input's (`source_fps*2`), known once the input is.
    let text = o.any(&["fps"]).unwrap_or("25").to_string();
    let of_source = text.contains("source_fps").then(|| Expr::parse(&text)).transpose()?;
    let rate = if of_source.is_some() { Q::new(25, 1) } else { super::super::args::parse_rate(&text)? };
    super::only(o, &["eof_action"], &["round", "0"], "fps: the last frame's time is rounded like the others")?;
    let round = match o.get("round").unwrap_or("near") {
        "zero" => 3,
        "inf" => 0,
        "down" => 2,
        "up" => 1,
        "near" => 0,
        r => bail!("fps: invalid round '{r}'"),
    };
    Ok(Box::new(Fps {
        rate,
        of_source,
        start_time: o.get("start_time").map(|s| s.parse()).transpose()?,
        round,
        in_tb: Q::new(1, 1),
        in_rate: Q::new(0, 1),
        out_tb: rate.inv(),
        next_pts: None,
        frames: vec![],
        last_end: None,
        upto: None,
        end: None,
        more: false,
    }))
}

// ------------------------------------------------------------------ trim / setpts

struct Trim {
    bypass: bool,
    start: Option<f64>,
    end: Option<f64>,
    start_pts: Option<i64>,
    end_pts: Option<i64>,
    duration: Option<f64>,
    start_frame: Option<u64>,
    end_frame: Option<u64>,
    tb: Q,
    n: u64,
    first_kept: Option<i64>,
    finished: bool,
    /// The frame that ended the stream.
    cut: Option<i64>,
    media: Media,
}

impl Filter for Trim {
    fn picture_blind(&self) -> bool {
        true
    }
    fn pushdown(&mut self, frames: &[(i64, bool)]) -> Option<(Vec<bool>, bool)> {
        if self.media != Media::Video {
            return None;
        }
        let mut keep = vec![false; frames.len()];
        let (n0, first0, fin0) = (self.n, self.first_kept, self.finished);
        for (i, &(pts, _)) in frames.iter().enumerate() {
            keep[i] = self.admit(pts);
        }
        (self.n, self.first_kept, self.finished) = (n0, first0, fin0);
        // `cut` stays: the frame that ended the stream is not decoded.
        self.bypass = true;
        Some((keep, true))
    }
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
        if self.bypass {
            ctx.emit(0, f);
            return Ok(());
        }
        let pts = match &f {
            Frame::V(v) => v.pts,
            Frame::A(a) => a.pts,
        };
        if self.admit(pts) {
            ctx.emit(0, f);
        }
        Ok(())
    }
    fn done(&self) -> bool {
        self.finished && !self.bypass
    }
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        self.cut.map(|t| (t, self.tb)).or(ends[0])
    }
}

impl Trim {
    /// Whether the next frame (at `pts`) is kept; counts it.
    fn admit(&mut self, pts: i64) -> bool {
        let n = self.n;
        self.n += 1;
        if self.finished {
            return false;
        }
        let t = pts as f64 * self.tb.f();
        // FFmpeg's trim: a frame passes once any start condition holds; the stream ends once
        // every end condition has been reached.
        let starts = [self.start_frame.map(|s| n >= s), self.start.map(|s| t >= s - 1e-9), self.start_pts.map(|s| pts >= s)];
        if starts.iter().any(|c| c.is_some()) && !starts.iter().flatten().any(|c| *c) {
            return false;
        }
        let first = self.first_kept.unwrap_or(pts);
        let ends = [
            self.end_frame.map(|e| n >= e),
            self.end.map(|e| t >= e - 1e-9),
            self.end_pts.map(|e| pts >= e),
            self.duration.map(|d| (pts - first) as f64 * self.tb.f() >= d - 1e-9),
        ];
        if ends.iter().any(|c| c.is_some()) && ends.iter().flatten().all(|c| *c) {
            self.finished = true;
            self.cut = Some(pts);
            return false;
        }
        self.first_kept.get_or_insert(pts);
        true
    }
}

fn make_trim_media(o: &Opts, media: Media) -> Result<Box<dyn Filter>> {
    let t = |k: &[&str]| -> Result<Option<f64>> { o.any(k).map(super::super::args::parse_time).transpose() };
    Ok(Box::new(Trim {
        bypass: false,
        start: t(&["start", "starti"])?,
        end: t(&["end", "endi"])?,
        start_pts: o.get("start_pts").map(|v| v.parse()).transpose()?,
        end_pts: o.get("end_pts").map(|v| v.parse()).transpose()?,
        duration: t(&["duration", "durationi"])?,
        start_frame: o.any(&["start_frame", "start_sample"]).map(|v| v.parse()).transpose()?,
        end_frame: o.any(&["end_frame", "end_sample"]).map(|v| v.parse()).transpose()?,
        tb: Q::new(1, 1),
        n: 0,
        first_kept: None,
        finished: false,
        cut: None,
        media,
    }))
}

pub struct SetPts {
    expr: Expr,
    media: Media,
    tb: Q,
    n: u64,
    start_pts: Option<i64>,
    prev_in: f64,
    prev_out: f64,
    fps: f64,
    rate: f64,
    consumed: f64,
    regs: Regs,
}

impl SetPts {
    /// The expression at input timestamp `pts`.
    fn eval(&mut self, pts: i64, samples: f64, start: i64) -> Result<i64> {
        let tb = self.tb.f();
        let vars = [
            ("PTS", pts as f64),
            // N: the frame count for video; for audio, the samples consumed before this frame
            // (FFmpeg's setpts), so asetpts=N/SR/TB lays the samples end to end.
            ("N", if samples.is_nan() { self.n as f64 } else { self.consumed }),
            ("STARTPTS", start as f64),
            ("STARTT", start as f64 * tb),
            ("T", pts as f64 * tb),
            ("TB", tb),
            ("PREV_INPTS", self.prev_in),
            ("PREV_INT", self.prev_in * tb),
            ("PREV_OUTPTS", self.prev_out),
            ("PREV_OUTT", self.prev_out * tb),
            ("FRAME_RATE", self.fps),
            ("FR", self.fps),
            ("SAMPLE_RATE", self.rate),
            ("SR", self.rate),
            ("NB_SAMPLES", samples),
            ("S", samples),
            ("NB_CONSUMED_SAMPLES", self.consumed),
            ("INTERLACED", 0.0),
            ("POS", f64::NAN),
            ("RTCTIME", 0.0),
        ];
        let d = eval_with(&self.expr, &vars, &mut self.regs)?;
        Ok(if d.is_nan() { pts } else { d as i64 })
    }
}

impl Filter for SetPts {
    /// The expression at the input's end.
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        let (t, tb) = ends[0]?;
        if self.media != Media::Video {
            return None;
        }
        let pts = rescale(t, tb, self.tb);
        let start = self.start_pts.unwrap_or(pts);
        Some((self.eval(pts, f64::NAN, start).ok()?, self.tb))
    }
    fn picture_blind(&self) -> bool {
        true
    }
    fn commutes_with_maps(&self) -> bool {
        true
    }
    fn one_to_one(&self) -> bool {
        true
    }
    fn inputs(&self) -> Vec<Media> {
        vec![self.media]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![self.media]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let i = inputs[0].clone();
        match &i {
            PadInfo::V(v) => {
                self.tb = v.tb;
                self.fps = v.fps.f();
            }
            PadInfo::A(a) => {
                self.tb = a.tb;
                self.rate = a.rate as f64;
            }
        }
        Ok(vec![i])
    }
    fn push(&mut self, _pad: usize, mut f: Frame, ctx: &mut Ctx) -> Result<()> {
        let (pts, samples) = match &f {
            Frame::V(v) => (v.pts, f64::NAN),
            Frame::A(a) => (a.pts, a.samples() as f64),
        };
        let start = *self.start_pts.get_or_insert(pts);
        let out = self.eval(pts, samples, start)?;
        self.prev_in = pts as f64;
        self.prev_out = out as f64;
        self.n += 1;
        if !samples.is_nan() {
            self.consumed += samples;
        }
        match &mut f {
            Frame::V(v) => v.pts = out,
            Frame::A(a) => a.pts = out,
        }
        ctx.emit(0, f);
        Ok(())
    }
}

fn make_setpts_media(o: &Opts, media: Media) -> Result<Box<dyn Filter>> {
    Ok(Box::new(SetPts {
        expr: {
            super::only(o, &["strip_fps"], &["0", "false"], "setpts: the frame rate is kept")?;
            Expr::parse(o.any(&["expr"]).unwrap_or("PTS"))?
        },
        media,
        tb: Q::new(1, 1),
        n: 0,
        start_pts: None,
        prev_in: f64::NAN,
        prev_out: f64::NAN,
        fps: f64::NAN,
        rate: f64::NAN,
        consumed: 0.0,
        regs: Regs::default(),
    }))
}

/// settb / asettb: a new time base for the timestamps (`AVTB`, `intb`, `sr`, expressions of them),
/// as FFmpeg's settb: the base from av_d2q, the timestamps rescaled to the nearest tick.
pub struct SetTb {
    expr: Expr,
    media: Media,
    from: Q,
    to: Q,
}

impl Filter for SetTb {
    fn picture_blind(&self) -> bool {
        true
    }
    fn commutes_with_maps(&self) -> bool {
        true
    }
    fn one_to_one(&self) -> bool {
        true
    }
    fn inputs(&self) -> Vec<Media> {
        vec![self.media]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![self.media]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let mut i = inputs[0].clone();
        let (intb, sr) = match &i {
            PadInfo::V(v) => (v.tb, f64::NAN),
            PadInfo::A(a) => (a.tb, a.rate as f64),
        };
        let vars = [("AVTB", 1e-6), ("intb", intb.f()), ("INTB", intb.f()), ("sr", sr), ("SR", sr)];
        let v = eval_with(&self.expr, &vars, &mut Regs::default())?;
        if !(v.is_finite() && v > 0.0) {
            bail!("Invalid timebase: {v}");
        }
        // av_d2q(v, INT_MAX): an exact 1/n when it is one.
        let inv = 1.0 / v;
        let to = if (inv - inv.round()).abs() < 1e-9 * inv.max(1.0) { Q::new(1, inv.round() as i64) } else { Q::from_f64(v, i32::MAX as i64) };
        self.from = intb;
        self.to = to;
        match &mut i {
            PadInfo::V(v) => v.tb = to,
            PadInfo::A(a) => a.tb = to,
        }
        Ok(vec![i])
    }
    fn push(&mut self, _pad: usize, mut f: Frame, ctx: &mut Ctx) -> Result<()> {
        match &mut f {
            Frame::V(v) => {
                v.pts = rescale(v.pts, self.from, self.to);
                v.dur = rescale(v.dur, self.from, self.to);
            }
            Frame::A(a) => a.pts = rescale(a.pts, self.from, self.to),
        }
        ctx.emit(0, f);
        Ok(())
    }
}

pub fn make_settb_media(o: &Opts, media: Media) -> Result<Box<dyn Filter>> {
    Ok(Box::new(SetTb { expr: Expr::parse(o.any(&["expr", "tb"]).unwrap_or("intb"))?, media, from: Q::new(1, 1), to: Q::new(1, 1) }))
}

fn make_settb(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_settb_media(o, Media::Video)
}

// ------------------------------------------------------------------ format, null, flips

/// One pixel format of `format=a|b`.
struct Choice {
    pix: Pix,
    /// The format's own name when `pix` is only how Retina holds it.
    named: Option<&'static str>,
    /// Bits per sample of the converted pictures (FFmpeg's p010/p016: 10/16).
    bits: u8,
    /// yuva420p: RGBA here, so its transparency is kept.
    yuva: bool,
}

struct Format {
    choices: Vec<Choice>,
    /// The one the pictures are converted to.
    pick: usize,
    info: Option<VInfo>,
}

impl Filter for Format {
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
        let mut v = vin(inputs, "format")?;
        self.info = Some(v.clone());
        // Of several formats: the input's own, else one that keeps its alpha (or has none to
        // keep), else the first.
        let own = |c: &Choice| c.pix == v.pix && c.named.is_none() && c.bits == 8 && c.yuva == v.yuva;
        let kin = |c: &Choice| (c.pix == Pix::Rgba) == (v.pix == Pix::Rgba);
        self.pick = self.choices.iter().position(own).or(self.choices.iter().position(kin)).unwrap_or(0);
        let c = &self.choices[self.pick];
        v.chroma_left &= v.pix == c.pix;
        v.pix = c.pix;
        v.yuva = c.yuva;
        // More than 8 bits of a source that has them are not there to write.
        v.named = c.named.filter(|_| !c.yuva && !(c.bits > 8 && v.depth > 8)).map(|n| (n, c.pix));
        v.depth = c.bits as u32;
        v.chroma = 1;
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let f = self.map(vframe(f, "format")?)?;
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
    fn as_map(&self) -> Option<&dyn MapFilter> {
        Some(self)
    }
}

impl MapFilter for Format {
    fn map(&self, mut f: VFrame) -> Result<VFrame> {
        let i = self.info.as_ref().ok_or_else(|| anyhow!("format used before configure"))?;
        convert(&mut f, self.choices[self.pick].pix, i.full_range, i.matrix);
        Ok(f)
    }
}

fn make_format(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let list = o.any(&["pix_fmts"]).unwrap_or("yuv420p");
    let mut choices = vec![];
    for name in list.split('|') {
        // Planar or reordered RGB holds the same pictures as packed RGB here; the semi-planar
        // layouts of GPU pipelines (`hwdownload,format=nv12`) hold the same 4:2:0 samples
        // (Retina's frames are planar, 8-bit). Pictures with an alpha plane are RGBA here.
        let alias = match name {
            "gbrp" | "bgr24" | "rgb0" | "bgr0" | "0rgb" | "0bgr" => "rgb24",
            "gbrap" | "bgra" | "argb" | "abgr" | "yuva420p" => "rgba",
            "yuvj420p" | "nv12" | "nv21" | "p010le" | "p010" | "p016le" | "p016" => "yuv420p",
            "gray8" | "y8" => "gray",
            x => x,
        };
        let pix = Pix::parse(alias).ok_or_else(|| {
            super::super::args::unsupported(format!("format: pixel format '{name}' is not supported (yuv420p, yuva420p, rgb24, rgba, gray are)"))
        })?;
        let bits = match name {
            "p010le" | "p010" | "yuv420p10le" | "yuv420p10" => 10,
            "p016le" | "p016" => 16,
            _ => 8,
        };
        let named = super::super::pixfmt::ffmpeg_name(name).filter(|n| *n != pix.name() && !matches!(name, "gray8" | "y8"));
        choices.push(Choice { pix, named, bits, yuva: name == "yuva420p" });
    }
    Ok(Box::new(Format { choices, pick: 0, info: None }))
}

/// alphaextract: the alpha channel as a gray picture (RGBA input, as from a VP8/VP9 decoded
/// with its alpha or a PNG with transparency).
struct AlphaExtract;

impl Filter for AlphaExtract {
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
        let mut v = vin(inputs, "alphaextract")?;
        if v.pix != Pix::Rgba {
            // FFmpeg cannot negotiate a format with alpha for an opaque input either.
            bail!("alphaextract: the input has no alpha channel ({}); decode VP8/VP9 with -c:v libvpx-vp9 or libvpx to get it", v.pix.name());
        }
        v.pix = Pix::Gray;
        v.yuva = false;
        v.full_range = true;
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let f = self.map(vframe(f, "alphaextract")?)?;
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
    fn as_map(&self) -> Option<&dyn MapFilter> {
        Some(self)
    }
}

impl MapFilter for AlphaExtract {
    fn map(&self, mut f: VFrame) -> Result<VFrame> {
        let (w, h) = (f.img.w(), f.img.h());
        let data = match &f.img {
            Img::Packed { pix: Pix::Rgba, data, .. } => data.chunks_exact(4).map(|p| p[3]).collect(),
            _ => vec![255u8; w * h],
        };
        f.img = Img::Packed { pix: Pix::Gray, w, h, data };
        Ok(f)
    }
}

fn make_alphaextract(_: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(AlphaExtract))
}

/// Pass-through (null, copy, anull, setsar/setdar after configure, ...).
struct Pass {
    media: Media,
    adjust: Option<Box<dyn Fn(&mut PadInfo) -> Result<()> + Send>>,
}

impl Filter for Pass {
    fn per_frame(&self) -> bool {
        self.media == Media::Video
    }
    fn picture_blind(&self) -> bool {
        true
    }
    fn commutes_with_maps(&self) -> bool {
        self.media == Media::Video
    }
    fn one_to_one(&self) -> bool {
        true
    }
    fn inputs(&self) -> Vec<Media> {
        vec![self.media]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![self.media]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let mut i = inputs[0].clone();
        if let Some(a) = &self.adjust {
            a(&mut i)?;
        }
        Ok(vec![i])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        ctx.emit(0, f);
        Ok(())
    }
}

struct Geometry {
    op: u8, // b'h' hflip, b'v' vflip, 0..=3 transpose dir
    info: Option<VInfo>,
}

impl Filter for Geometry {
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
        let mut v = vin(inputs, "transpose")?;
        self.info = Some(v.clone());
        if self.op <= 3 {
            std::mem::swap(&mut v.w, &mut v.h);
            v.sar = v.sar.inv();
            if v.sar.num <= 0 {
                v.sar = Q::new(1, 1);
            }
        }
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let f = self.map(vframe(f, "transpose")?)?;
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
    fn as_map(&self) -> Option<&dyn MapFilter> {
        Some(self)
    }
}

fn flip_plane(p: &[u8], w: usize, h: usize, op: u8) -> (Vec<u8>, usize, usize) {
    match op {
        b'h' => (p.chunks_exact(w.max(1)).flat_map(|r| r.iter().rev().copied()).collect(), w, h),
        b'v' => (p.chunks_exact(w.max(1)).rev().flatten().copied().collect(), w, h),
        d => {
            // transpose: 0 = cclock_flip, 1 = clock, 2 = cclock, 3 = clock_flip.
            let mut o = vec![0u8; w * h];
            for y in 0..h {
                for x in 0..w {
                    let (nx, ny) = match d {
                        0 => (y, x),
                        1 => (h - 1 - y, x),
                        2 => (y, w - 1 - x),
                        _ => (h - 1 - y, w - 1 - x),
                    };
                    o[ny * h + nx] = p[y * w + x];
                }
            }
            (o, h, w)
        }
    }
}

impl MapFilter for Geometry {
    fn map(&self, mut f: VFrame) -> Result<VFrame> {
        let y = match &f.img {
            Img::Yuv(y) => y,
            // RGB, RGBA and gray keep their layout (and the alpha), as in FFmpeg.
            Img::Packed { pix, w, h, data } => {
                let n = bpp(*pix);
                let (mut out, mut size) = (vec![0u8; data.len()], (0, 0));
                for c in 0..n {
                    let plane: Vec<u8> = data.iter().skip(c).step_by(n).copied().collect();
                    let (p, nw, nh) = flip_plane(&plane, *w, *h, self.op);
                    out.iter_mut().skip(c).step_by(n).zip(p).for_each(|(o, v)| *o = v);
                    size = (nw, nh);
                }
                f.img = Img::Packed { pix: *pix, w: size.0, h: size.1, data: out };
                return Ok(f);
            }
        };
        let (cw, ch) = (y.w.div_ceil(2), y.h.div_ceil(2));
        let (ny, nw, nh) = flip_plane(&y.y, y.w, y.h, self.op);
        let (nu, _, _) = flip_plane(&y.u, cw, ch, self.op);
        let (nv, _, _) = flip_plane(&y.v, cw, ch, self.op);
        f.img = Img::Yuv(Yuv { w: nw, h: nh, y: ny, u: nu, v: nv });
        Ok(f)
    }
}

fn make_transpose(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let d = match o.any(&["dir"]).unwrap_or("cclock_flip") {
        "cclock_flip" | "0" => 0,
        "clock" | "1" => 1,
        "cclock" | "2" => 2,
        "clock_flip" | "3" => 3,
        v => bail!("transpose: invalid dir '{v}'"),
    };
    super::only(o, &["passthrough"], &["none", "0"], "transpose: every picture is turned")?;
    Ok(Box::new(Geometry { op: d, info: None }))
}

// ------------------------------------------------------------------ pad, drawbox

struct Pad {
    w: Expr,
    h: Expr,
    x: Expr,
    y: Expr,
    color: [u8; 4],
    aspect: Option<f64>,
    info: Option<VInfo>,
    geo: (usize, usize, usize, usize),
}

impl Filter for Pad {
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
        let mut v = vin(inputs, "pad")?;
        let (iw, ih) = (v.w as f64, v.h as f64);
        let sar = if v.sar.num > 0 { v.sar.f() } else { 1.0 };
        let mut regs = Regs::default();
        let vars = |ow: f64, oh: f64, x: f64, y: f64| {
            [
                ("iw", iw),
                ("in_w", iw),
                ("ih", ih),
                ("in_h", ih),
                ("ow", ow),
                ("out_w", ow),
                ("oh", oh),
                ("out_h", oh),
                ("a", iw / ih),
                ("sar", sar),
                ("dar", iw / ih * sar),
                ("hsub", 2.0),
                ("vsub", 2.0),
                ("x", x),
                ("y", y),
            ]
        };
        let nan = f64::NAN;
        let w0 = eval_with(&self.w, &vars(nan, nan, nan, nan), &mut regs).unwrap_or(nan);
        let h = eval_with(&self.h, &vars(w0, nan, nan, nan), &mut regs)?;
        let w = eval_with(&self.w, &vars(w0, h, nan, nan), &mut regs)?;
        let (mut w, mut h) = (if w == 0.0 { iw } else { w }, if h == 0.0 { ih } else { h });
        // aspect: the size grows to this display shape.
        if let Some(a) = self.aspect {
            let a = a / sar;
            if a < w / h {
                h = (w / a).round();
            } else {
                w = (h * a).round();
            }
        }
        let x0 = eval_with(&self.x, &vars(w, h, nan, nan), &mut regs)?;
        let y = eval_with(&self.y, &vars(w, h, x0, nan), &mut regs)?;
        let x = eval_with(&self.x, &vars(w, h, x0, y), &mut regs)?;
        if w < iw || h < ih {
            bail!("Padded dimensions cannot be smaller than input dimensions.");
        }
        // Even sizes and offsets only where the chroma is subsampled.
        let even = if v.pix == Pix::Yuv420p { !1 } else { !0 };
        let (w, h) = ((w as usize) & even, (h as usize) & even);
        // A position that is negative or would push the input out is centred, as FFmpeg does.
        let x = if x < 0.0 || x + iw > w as f64 { (w as f64 - iw) / 2.0 } else { x };
        let y = if y < 0.0 || y + ih > h as f64 { (h as f64 - ih) / 2.0 } else { y };
        let (x, y) = ((x.max(0.0) as usize) & even, (y.max(0.0) as usize) & even);
        if x + v.w > w || y + v.h > h {
            bail!("Input area {x}:{y}:{}:{} not within the padded area 0:0:{w}:{h} or zero-sized", x + v.w, y + v.h);
        }
        self.info = Some(v.clone());
        self.geo = (w, h, x, y);
        v.w = w;
        v.h = h;
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let f = self.map(vframe(f, "pad")?)?;
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
    fn as_map(&self) -> Option<&dyn MapFilter> {
        Some(self)
    }
}

impl MapFilter for Pad {
    fn map(&self, mut f: VFrame) -> Result<VFrame> {
        let i = self.info.as_ref().ok_or_else(|| anyhow!("pad used before configure"))?;
        let (w, h, x, y) = self.geo;
        if i.pix != Pix::Yuv420p {
            convert(&mut f, i.pix, i.full_range, i.matrix);
            let mut data = blank_packed(i, w, h, self.color);
            if let Img::Packed { w: sw, data: src, .. } = &f.img {
                paste_packed(&mut data, (w, h), src, *sw, x, y, bpp(i.pix));
            }
            f.img = Img::Packed { pix: i.pix, w, h, data };
            return Ok(f);
        }
        let (cy, cu, cv) = super::Cs::of(i).yuv(self.color);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut out = Yuv { w, h, y: vec![cy; w * h], u: vec![cu; cw * ch], v: vec![cv; cw * ch] };
        let src = yuv_mut(&mut f, i.full_range, i.matrix);
        paste(&mut out, src, x, y);
        f.img = Img::Yuv(out);
        Ok(f)
    }
}

fn make_pad(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let e = |k: &[&str], d: &str| Expr::parse(o.any(k).unwrap_or(d));
    super::only(o, &["eval"], &["init", "0"], "pad: the size and the position are evaluated once")?;
    let aspect = o.get("aspect").map(|v| Expr::constant(v).map_err(|_| anyhow!("pad: invalid aspect '{v}'"))).transpose()?.filter(|a| *a > 0.0);
    Ok(Box::new(Pad {
        w: e(&["w", "width"], "iw")?,
        h: e(&["h", "height"], "ih")?,
        x: e(&["x"], "0")?,
        y: e(&["y"], "0")?,
        color: color(o.get("color").unwrap_or("black"))?,
        aspect,
        info: None,
        geo: (0, 0, 0, 0),
    }))
}

struct DrawBox {
    x: Expr,
    y: Expr,
    w: Expr,
    h: Expr,
    color: [u8; 4],
    t: Option<i64>,
    info: Option<VInfo>,
    regs: Regs,
    /// Timeline `enable` (t, n, w, h): frames where it is 0 pass unchanged.
    enable: Option<Expr>,
    n: u64,
}

impl Filter for DrawBox {
    fn one_to_one(&self) -> bool {
        true
    }
    fn per_frame(&self) -> bool {
        [&self.x, &self.y, &self.w, &self.h].iter().all(|e| e.frame_local()) && self.enable.as_ref().is_none_or(|e| e.frame_local())
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vin(inputs, "drawbox")?;
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut f = vframe(f, "drawbox")?;
        let i = self.info.clone().unwrap();
        let (iw, ih) = (i.w as f64, i.h as f64);
        let n = self.n;
        self.n += 1;
        if let Some(e) = &self.enable {
            let t = f.pts as f64 * i.tb.f();
            let tv = [("t", t), ("T", t), ("n", n as f64), ("N", n as f64), ("w", iw), ("W", iw), ("h", ih), ("H", ih), ("pos", f64::NAN)];
            if eval_with(e, &tv, &mut self.regs)? == 0.0 {
                ctx.emit(0, Frame::V(f));
                return Ok(());
            }
        }
        let vars = [("iw", iw), ("in_w", iw), ("ih", ih), ("in_h", ih), ("w", 0.0), ("h", 0.0), ("x", 0.0), ("y", 0.0), ("t", 3.0), ("fill", 1e9)];
        let x = eval_with(&self.x, &vars, &mut self.regs)? as i64;
        let y = eval_with(&self.y, &vars, &mut self.regs)? as i64;
        let mut w = eval_with(&self.w, &vars, &mut self.regs)? as i64;
        let mut h = eval_with(&self.h, &vars, &mut self.regs)? as i64;
        if w <= 0 {
            w = i.w as i64;
        }
        if h <= 0 {
            h = i.h as i64;
        }
        let (dst, i, keep) = (&mut f.img, &i, super::AlphaDraw::Keep);
        match self.t {
            None => super::draw_rect(dst, x, y, w, h, self.color, i, keep),
            Some(t) => {
                super::draw_rect(dst, x, y, w, t, self.color, i, keep);
                super::draw_rect(dst, x, y + h - t, w, t, self.color, i, keep);
                super::draw_rect(dst, x, y + t, t, h - 2 * t, self.color, i, keep);
                super::draw_rect(dst, x + w - t, y + t, t, h - 2 * t, self.color, i, keep);
            }
        }
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
}

fn make_drawbox(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let e = |k: &[&str], d: &str| Expr::parse(o.any(k).unwrap_or(d));
    let t = match o.any(&["t", "thickness"]).unwrap_or("3") {
        "fill" | "max" => None,
        v => Some(Expr::constant(v)? as i64),
    };
    super::only(o, &["replace"], &["0", "false"], "drawbox: the box is drawn over the picture")?;
    super::only(o, &["box_source"], &[""], "drawbox: boxes of side data are not read")?;
    if o.any(&["color", "c"]).is_some_and(|c| c.split('@').next() == Some("invert")) {
        return Err(super::super::args::unsupported("drawbox: color=invert is not supported"));
    }
    Ok(Box::new(DrawBox {
        x: e(&["x"], "0")?,
        y: e(&["y"], "0")?,
        w: e(&["w", "width"], "0")?,
        h: e(&["h", "height"], "0")?,
        color: color(o.any(&["color", "c"]).unwrap_or("black"))?,
        t,
        info: None,
        regs: Regs::default(),
        enable: o.get("enable").map(Expr::parse).transpose()?,
        n: 0,
    }))
}

// ------------------------------------------------------------------ split

struct Split {
    n: usize,
    media: Media,
    /// The outputs something reads; the others get no copy of the frames.
    live: Vec<usize>,
}

impl Filter for Split {
    fn inputs(&self) -> Vec<Media> {
        vec![self.media]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![self.media; self.n]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        Ok(vec![inputs[0].clone(); self.n])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        if let Some((last, rest)) = self.live.split_last() {
            for &i in rest {
                ctx.emit(i, f.clone());
            }
            ctx.emit(*last, f);
        }
        Ok(())
    }
    fn connected(&mut self, outputs: &[bool]) {
        self.live = (0..self.n).filter(|&i| outputs.get(i).copied().unwrap_or(false)).collect();
    }
}

// ------------------------------------------------------------------ registry

fn make_select_v(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_select(o, Media::Video)
}
fn make_showinfo(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    super::only(o, &["checksum"], &["1", "true"], "showinfo: the checksums are always printed")?;
    super::only(o, &["udu_sei_as_ascii"], &["0", "false"], "showinfo: SEI messages are printed as bytes")?;
    crate::ff::filter::WANT_SEI.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(Box::new(ShowInfo { info: None, n: 0 }))
}
fn make_trim(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_trim_media(o, Media::Video)
}
fn make_setpts(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_setpts_media(o, Media::Video)
}
const HW_SCALE_OPTS: &[&str] = &[
    "w",
    "h",
    "width",
    "height",
    "s",
    "size",
    "format",
    "interp_algo",
    "mode",
    "passthrough",
    "force_original_aspect_ratio",
    "force_divisible_by",
    "out_range",
    "param",
];

fn make_null(_: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(Pass { media: Media::Video, adjust: None }))
}
fn make_hflip(_: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(Geometry { op: b'h', info: None }))
}
fn make_vflip(_: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(Geometry { op: b'v', info: None }))
}
fn make_split(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(Split { n: super::pads_opt(o, &["outputs"], 2)?.max(1) as usize, media: Media::Video, live: vec![] }))
}
/// The fraction closest to `x` whose terms are at most `max`, as FFmpeg's setsar and setdar
/// reduce a ratio (measured: 4 with max=3 is 3/1).
fn ratio(x: f64, max: i64) -> Q {
    let mut best = (f64::INFINITY, Q::new(0, 1));
    for den in 1..=max {
        let num = ((x * den as f64).round() as i64).clamp(0, max);
        let off = (num as f64 / den as f64 - x).abs();
        if off < best.0 - 1e-12 {
            best = (off, Q::new(num, den));
        }
    }
    best.1
}

/// The ratio that setsar or setdar asks for, on a picture: an expression of its size and shape.
fn shape(o: &Opts, keys: &[&str]) -> Result<impl Fn(&VInfo) -> Result<Q>> {
    let text = o.any(keys).unwrap_or("0").replace(':', "/");
    let e = Expr::parse(&text)?;
    let max = super::ranged_opt(o, &["max"], 100, 1, 1_000_000)?;
    Ok(move |v: &VInfo| {
        let sar = if v.sar.num > 0 { v.sar.f() } else { 1.0 };
        let (w, h) = (v.w as f64, v.h as f64);
        let vars = [("w", w), ("h", h), ("a", w / h), ("sar", sar), ("dar", w / h * sar), ("hsub", 2.0), ("vsub", 2.0)];
        let x = eval_with(&e, &vars, &mut Regs::default())?;
        if !x.is_finite() || x < 0.0 {
            bail!("invalid ratio '{text}'");
        }
        Ok(ratio(x, max))
    })
}

fn make_setsar(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let r = shape(o, &["r", "ratio", "sar"])?;
    Ok(Box::new(Pass {
        media: Media::Video,
        adjust: Some(Box::new(move |p| {
            if let PadInfo::V(v) = p {
                let q = r(v)?;
                v.sar = if q.num == 0 { Q::new(1, 1) } else { q };
            }
            Ok(())
        })),
    }))
}
fn make_setdar(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let r = shape(o, &["r", "ratio", "dar"])?;
    Ok(Box::new(Pass {
        media: Media::Video,
        adjust: Some(Box::new(move |p| {
            if let PadInfo::V(v) = p {
                let q = r(v)?;
                v.sar = if q.num == 0 { Q::new(1, 1) } else { Q::new(q.num * v.h as i64, q.den * v.w as i64).reduce() };
            }
            Ok(())
        })),
    }))
}

/// `scale_cuda`, `scale_npp`, `scale_vaapi`: `scale` with their own names for the kernel.
fn make_hw_scale(o: &Opts, e: &Env) -> Result<Box<dyn Filter>> {
    let formats = ["nv12", "yuv420p", "p010", "p010le", "same", "cuda"];
    super::only(o, &["format"], &formats, "scaling to another pixel format is not supported (scale, then format)")?;
    let kernel = match o.any(&["interp_algo", "mode"]).unwrap_or("bicubic") {
        "0" | "cubic" | "bicubic" | "default" | "hq" | "cubic2p_bspline" | "cubic2p_catmullrom" | "cubic2p_b05c03" => "bicubic",
        "nearest" | "nn" => "neighbor",
        "bilinear" | "linear" => "bilinear",
        "lanczos" => "lanczos",
        v => return Err(super::super::args::unsupported(format!("the interpolation {v} is not supported (nearest, bilinear, bicubic and lanczos are)"))),
    };
    super::only(o, &["param"], &["default"], "the kernel's parameter cannot be changed")?;
    make_scale(&o.with("flags", kernel), e)
}

pub static FILTERS: &[FilterDef] = &[
    // GPU filters of FFmpeg's hardware pipelines (`-hwaccel cuda -hwaccel_output_format cuda`,
    // `scale_cuda`, `hwdownload`): Retina's frames are always in system memory, so the scalers
    // are `scale` (the decoder may already have scaled on the GPU) and the transfers pass frames
    // through.
    FilterDef {
        name: "scale_cuda",
        help: "scale (hardware pipelines: frames are in system memory here)",
        shorthand: &["w", "h"],
        options: HW_SCALE_OPTS,
        pads: "V->V",
        make: make_hw_scale,
    },
    FilterDef { name: "scale_npp", help: "scale (hardware pipelines)", shorthand: &["w", "h"], options: HW_SCALE_OPTS, pads: "V->V", make: make_hw_scale },
    FilterDef { name: "scale_vaapi", help: "scale (hardware pipelines)", shorthand: &["w", "h"], options: HW_SCALE_OPTS, pads: "V->V", make: make_hw_scale },
    FilterDef { name: "hwdownload", help: "pass frames through (they are in system memory)", shorthand: &[], options: &[], pads: "V->V", make: make_null },
    FilterDef {
        name: "hwupload",
        help: "pass frames through (filters run on the CPU)",
        shorthand: &[],
        options: &["derive_device", "extra_hw_frames"],
        pads: "V->V",
        make: make_null,
    },
    FilterDef {
        name: "hwupload_cuda",
        help: "pass frames through (filters run on the CPU)",
        shorthand: &[],
        options: &["device"],
        pads: "V->V",
        make: make_null,
    },
    FilterDef {
        name: "scale",
        help: "resize (w:h, -1/-2 keep aspect, flags=bicubic|bilinear|lanczos|area|neighbor)",
        shorthand: &["w", "h", "flags"],
        options: &[
            "w",
            "h",
            "width",
            "height",
            "s",
            "size",
            "flags",
            "force_original_aspect_ratio",
            "force_divisible_by",
            "interl",
            "eval",
            "in_range",
            "out_range",
            "in_color_matrix",
            "out_color_matrix",
            "sws_dither",
            "param0",
            "param1",
            "reset_sar",
        ],
        pads: "V->V",
        make: make_scale,
    },
    FilterDef {
        name: "crop",
        help: "cut a rectangle (w:h:x:y, expressions)",
        shorthand: &["w", "h", "x", "y", "keep_aspect", "exact"],
        options: &["w", "h", "x", "y", "out_w", "out_h", "keep_aspect", "exact"],
        pads: "V->V",
        make: make_crop,
    },
    FilterDef {
        name: "select",
        help: "keep frames where the expression is non-zero (n, t, scene, prev_selected_t, ...)",
        shorthand: &["expr", "outputs"],
        options: &["expr", "e", "outputs", "n"],
        pads: "V->V",
        make: make_select_v,
    },
    FilterDef {
        name: "showinfo",
        help: "log n, pts, pts_time, size and checksums of each frame",
        shorthand: &["checksum"],
        options: &["checksum", "udu_sei_as_ascii"],
        pads: "V->V",
        make: make_showinfo,
    },
    FilterDef {
        name: "tile",
        help: "lay frames out in a grid (layout=CxR, padding, margin, color)",
        shorthand: &["layout", "nb_frames", "margin", "padding", "color", "overlap", "init_padding"],
        options: &["layout", "nb_frames", "margin", "padding", "color", "overlap", "init_padding"],
        pads: "V->V",
        make: make_tile,
    },
    FilterDef {
        name: "drawtext",
        help: "draw text (text, %{pts:hms}, %{n}, x, y, fontsize, fontcolor, box, boxcolor)",
        shorthand: &[],
        options: &[
            "text",
            "textfile",
            "fontsize",
            "fontcolor",
            "x",
            "y",
            "box",
            "boxcolor",
            "boxborderw",
            "borderw",
            "bordercolor",
            "shadowx",
            "shadowy",
            "shadowcolor",
            "fontfile",
            "font",
            "expansion",
            "enable",
            "line_spacing",
            "fix_bounds",
            "alpha",
            "text_align",
            "y_align",
            "reload",
            "tabsize",
            "start_number",
        ],
        pads: "V->V",
        make: make_drawtext,
    },
    FilterDef {
        name: "fps",
        help: "constant frame rate by dropping or duplicating frames",
        shorthand: &["fps", "start_time", "round", "eof_action"],
        options: &["fps", "start_time", "round", "eof_action"],
        pads: "V->V",
        make: make_fps,
    },
    FilterDef {
        name: "trim",
        help: "keep a time or frame range (start, end, duration, start_frame, end_frame)",
        shorthand: &["start", "end"],
        options: &["start", "end", "starti", "endi", "start_pts", "end_pts", "duration", "durationi", "start_frame", "end_frame"],
        pads: "V->V",
        make: make_trim,
    },
    FilterDef {
        name: "settb",
        help: "set the time base of the timestamps (AVTB, intb, sr, expressions)",
        shorthand: &["expr"],
        options: &["expr", "tb"],
        pads: "V->V",
        make: make_settb,
    },
    FilterDef {
        name: "setpts",
        help: "rewrite timestamps (PTS-STARTPTS, PTS/2, N/FRAME_RATE/TB)",
        shorthand: &["expr"],
        options: &["expr", "strip_fps"],
        pads: "V->V",
        make: make_setpts,
    },
    FilterDef {
        name: "format",
        help: "convert the pixel format (yuv420p, rgb24, rgba, gray)",
        shorthand: &["pix_fmts"],
        options: &["pix_fmts"],
        pads: "V->V",
        make: make_format,
    },
    FilterDef { name: "null", help: "pass frames through", shorthand: &[], options: &[], pads: "V->V", make: make_null },
    FilterDef { name: "alphaextract", help: "the alpha channel as a gray picture", shorthand: &[], options: &[], pads: "V->V", make: make_alphaextract },
    FilterDef { name: "copy", help: "pass frames through", shorthand: &[], options: &[], pads: "V->V", make: make_null },
    FilterDef { name: "hflip", help: "mirror left to right", shorthand: &[], options: &[], pads: "V->V", make: make_hflip },
    FilterDef { name: "vflip", help: "flip upside down", shorthand: &[], options: &[], pads: "V->V", make: make_vflip },
    FilterDef {
        name: "transpose",
        help: "rotate by 90 degrees (dir=clock|cclock|clock_flip|cclock_flip)",
        shorthand: &["dir", "passthrough"],
        options: &["dir", "passthrough"],
        pads: "V->V",
        make: make_transpose,
    },
    FilterDef {
        name: "pad",
        help: "add borders (w:h:x:y:color)",
        shorthand: &["w", "h", "x", "y", "color", "eval", "aspect"],
        options: &["w", "h", "width", "height", "x", "y", "color", "eval", "aspect"],
        pads: "V->V",
        make: make_pad,
    },
    FilterDef {
        name: "drawbox",
        help: "draw a rectangle (x:y:w:h:color:t, t=fill)",
        shorthand: &["x", "y", "w", "h", "color", "thickness", "replace", "box_source"],
        options: &["x", "y", "w", "h", "width", "height", "color", "c", "t", "thickness", "replace", "box_source", "enable"],
        pads: "V->V",
        make: make_drawbox,
    },
    FilterDef { name: "split", help: "copy the stream to several outputs", shorthand: &["outputs"], options: &["outputs"], pads: "V->VV", make: make_split },
    FilterDef {
        name: "setsar",
        help: "set the sample aspect ratio",
        shorthand: &["r", "max"],
        options: &["r", "ratio", "sar", "max"],
        pads: "V->V",
        make: make_setsar,
    },
    FilterDef {
        name: "setdar",
        help: "set the display aspect ratio",
        shorthand: &["r", "max"],
        options: &["r", "ratio", "dar", "max"],
        pads: "V->V",
        make: make_setdar,
    },
];

pub fn make_select_a(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_select(o, Media::Audio)
}
pub fn make_atrim(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_trim_media(o, Media::Audio)
}
pub fn make_asetpts(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    make_setpts_media(o, Media::Audio)
}
pub fn make_anull(_: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(Pass { media: Media::Audio, adjust: None }))
}
pub fn make_asplit(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(Split { n: super::pads_opt(o, &["outputs"], 2)?.max(1) as usize, media: Media::Audio, live: vec![] }))
}

#[cfg(test)]
mod fps_round_tests {
    use super::*;
    #[test]
    fn exact_rational_rounding() {
        let f = |round| Fps {
            of_source: None,
            rate: Q::new(5, 1),
            start_time: None,
            round,
            in_tb: Q::new(1, 1000),
            in_rate: Q::new(0, 1),
            out_tb: Q::new(1, 5),
            next_pts: None,
            frames: vec![],
            last_end: None,
            upto: None,
            end: None,
            more: false,
        };
        let near = f(0);
        // 300 ms at 5 fps is exactly 1.5: half away from zero (1.4999... in floating point).
        assert_eq!(near.rescale_round(300, Q::new(1, 1000), Q::new(1, 5)), 2);
        assert_eq!(near.rescale_round(500, Q::new(1, 1000), Q::new(1, 5)), 3);
        assert_eq!(near.rescale_round(-300, Q::new(1, 1000), Q::new(1, 5)), -2);
        assert_eq!(near.rescale_round(267, Q::new(1, 1000), Q::new(1, 5)), 1);
        assert_eq!(f(1).rescale_round(201, Q::new(1, 1000), Q::new(1, 5)), 2);
        assert_eq!(f(2).rescale_round(399, Q::new(1, 1000), Q::new(1, 5)), 1);
        assert_eq!(f(3).rescale_round(-399, Q::new(1, 1000), Q::new(1, 5)), -1);
    }

    /// A huge rate repeats each picture tens of thousands of times: fps emits them
    /// FPS_CHUNK at a time through the backlog (fps=1e308 used to clone them all at once and
    /// exhaust memory), and the frames are the same as one burst would give.
    #[test]
    fn repeats_come_in_chunks() {
        let mut f = make_fps(&Opts::parse(Some("1000"), &["fps"]).unwrap(), &Env { index: 0, linked_inputs: 0, _p: std::marker::PhantomData }).unwrap();
        let tb = Q::new(1, 25);
        let vi = VInfo {
            w: 2,
            h: 2,
            pix: Pix::Yuv420p,
            tb,
            fps: Q::new(25, 1),
            sar: Q::new(1, 1),
            full_range: false,
            matrix: 6,
            chroma_left: false,
            yuva: false,
            named: None,
            depth: 8,
            chroma: 1,
            negotiable: false,
            prim_trc: (None, None),
        };
        f.configure(&[PadInfo::V(vi)]).unwrap();
        let frame = |pts| Frame::V(VFrame { pts, dur: 1, img: Img::Yuv(Yuv::new(2, 2)), key: true, meta: vec![], sei: vec![], mafd: None });
        let mut out = vec![];
        let mut ctx = Ctx { out: &mut out, label: "t", addr: 0, class: "t", level: QUIET, json: None };
        let mut chunks = vec![];
        let run = |f: &mut Box<dyn Filter>, ctx: &mut Ctx, chunks: &mut Vec<usize>| {
            while f.backlog() {
                let before = ctx.out.len();
                f.resume(ctx).unwrap();
                chunks.push(ctx.out.len() - before);
            }
        };
        f.push(0, frame(0), &mut ctx).unwrap();
        f.push(0, frame(1), &mut ctx).unwrap();
        // Frame 0 covers output ticks 0..40; the first push emitted nothing (frame 1 unknown).
        assert_eq!(ctx.out.len(), FPS_CHUNK);
        run(&mut f, &mut ctx, &mut chunks);
        f.eof(0, &mut ctx).unwrap();
        run(&mut f, &mut ctx, &mut chunks);
        assert!(chunks.iter().all(|&c| c <= FPS_CHUNK), "{chunks:?}");
        let pts: Vec<i64> = ctx.out.iter().map(|(_, fr)| if let Frame::V(v) = fr { v.pts } else { -1 }).collect();
        assert_eq!(pts, (0..80).collect::<Vec<i64>>());
        assert!(!f.backlog());
    }
}
