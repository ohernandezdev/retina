//! Filter families. Shared helpers: option values, colours, picture conversions, text.

pub mod afx;
pub mod amix;
pub mod atempo;
pub mod audio;
pub mod audiostats;
pub mod compose;
pub mod detect;
pub mod ebur128;
pub mod encode;
pub mod fade;
pub mod fade_curve;
pub mod fixed_sine;
pub mod fonts;
pub mod framesync;
pub mod levels;
pub mod loudnorm;
pub mod palette;
pub mod quality;
pub mod rotate;
pub mod sad;
pub mod sidechain;
pub mod swr;
pub mod transition;
pub mod video;
pub mod waveform;

use super::expr::{Expr, Regs};
use super::filter::{Img, Pix, VFrame};
use super::graph::Opts;
use crate::media::frame::Yuv;
use anyhow::{anyhow, bail, Result};

pub fn f64_opt(o: &Opts, keys: &[&str], default: f64) -> Result<f64> {
    match o.any(keys) {
        None => Ok(default),
        Some(v) => Expr::constant(v).map_err(|_| anyhow!("invalid value '{v}' for {}", keys[0])),
    }
}

pub fn int_opt(o: &Opts, keys: &[&str], default: i64) -> Result<i64> {
    Ok(f64_opt(o, keys, default as f64)?.round() as i64)
}

/// An integer option with its range; outside it the command fails, as with FFmpeg.
pub fn ranged_opt(o: &Opts, keys: &[&str], default: i64, lo: i64, hi: i64) -> Result<i64> {
    let v = f64_opt(o, keys, default as f64)?.round();
    // NaN is outside too.
    if !(v >= lo as f64 && v <= hi as f64) {
        bail!("{} = {v} is out of range ({lo} to {hi})", keys[0]);
    }
    Ok(v as i64)
}

/// How many inputs or outputs a filter has (`split=N`, `hstack=inputs=N`): each one is a pad of
/// the graph, so the number is bounded before they are made.
pub fn pads_opt(o: &Opts, keys: &[&str], default: i64) -> Result<i64> {
    const MOST: i64 = 1024;
    let n = int_opt(o, keys, default)?;
    if n > MOST {
        bail!("{}: {n} is out of range (at most {MOST})", keys[0]);
    }
    Ok(n)
}

thread_local! {
    static NOTES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(vec![]) };
}

/// Something about the filters that the user should know: printed once the graph is ready, as a
/// warning.
pub fn note(text: &str) {
    NOTES.with(|n| n.borrow_mut().push(text.to_string()));
}

pub fn take_notes() -> Vec<String> {
    NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()))
}

/// An option that Retina reads for the values that change nothing here (`ok`); another value is
/// refused: it would change the output.
pub fn only(o: &Opts, keys: &[&str], ok: &[&str], why: &str) -> Result<()> {
    match o.any(keys) {
        Some(v) if !ok.contains(&v) => Err(super::args::unsupported(format!("{}={v}: {why}", keys[0]))),
        _ => Ok(()),
    }
}

pub fn bool_opt(o: &Opts, keys: &[&str], default: bool) -> Result<bool> {
    match o.any(keys) {
        None => Ok(default),
        Some("true" | "1" | "yes" | "on") => Ok(true),
        Some("false" | "0" | "no" | "off") => Ok(false),
        Some(v) => Ok(Expr::constant(v).map_err(|_| anyhow!("invalid boolean '{v}' for {}", keys[0]))? != 0.0),
    }
}

/// Rounds half to even, as `f64::round_ties_even`, without a libm call on targets without
/// SSE4.1: adding and removing 1.5 * 2^52 rounds in the default rounding mode. Exact for
/// |v| < 2^51 (copysign keeps the sign of a result of zero); larger values take the slow path.
#[inline]
pub fn rint(v: f64) -> f64 {
    const MAGIC: f64 = 6_755_399_441_055_744.0;
    if v.abs() < 2_251_799_813_685_248.0 {
        ((v + MAGIC) - MAGIC).copysign(v)
    } else {
        v.round_ties_even()
    }
}

/// Sets a frame metadata entry the way FFmpeg's frame dictionaries do (the order shows in
/// `ametadata=print`): a new key goes at the end; a key set again leaves its place to the last
/// entry and goes at the end with its new value.
pub fn meta_set(meta: &mut Vec<(String, String)>, key: String, val: String) {
    if let Some(i) = meta.iter().position(|(k, _)| *k == key) {
        let last = meta.pop().unwrap();
        if i < meta.len() {
            meta[i] = last;
        }
    }
    meta.push((key, val));
}

/// `-50dB`, `0.003` or `-50`: an amplitude (a bare negative number is read as dB by
/// silencedetect-style options when `db_if_negative`).
pub fn amplitude(v: &str) -> Result<f64> {
    if let Some(x) = v.strip_suffix("dB").or_else(|| v.strip_suffix("db")) {
        let d: f64 = x.trim().parse().map_err(|_| anyhow!("invalid level '{v}'"))?;
        return Ok(10f64.powf(d / 20.0));
    }
    Expr::constant(v).map_err(|_| anyhow!("invalid level '{v}'"))
}

/// FFmpeg colour syntax: a name or `0xRRGGBB[AA]` / `#RRGGBB[AA]`, optionally `@alpha`
/// (0-1 or 0x00-0xff). Returns RGBA.
pub fn color(s: &str) -> Result<[u8; 4]> {
    let (c, alpha) = match s.rsplit_once('@') {
        Some((c, a)) => {
            let a = if let Some(h) = a.strip_prefix("0x") { u8::from_str_radix(h, 16)? as f64 / 255.0 } else { a.parse::<f64>()? };
            (c, Some(a.clamp(0.0, 1.0)))
        }
        None => (s, None),
    };
    let hex = c.strip_prefix("0x").or_else(|| c.strip_prefix('#'));
    let mut rgba = if let Some(h) = hex {
        let v = u32::from_str_radix(h, 16).map_err(|_| anyhow!("invalid colour '{s}'"))?;
        match h.len() {
            6 => [(v >> 16) as u8, (v >> 8) as u8, v as u8, 255],
            8 => [(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8],
            _ => bail!("invalid colour '{s}'"),
        }
    } else {
        let n = c.to_ascii_lowercase();
        let rgb: [u8; 3] = match n.as_str() {
            "black" => [0, 0, 0],
            "white" => [255, 255, 255],
            "red" => [255, 0, 0],
            "green" => [0, 128, 0],
            "lime" => [0, 255, 0],
            "blue" => [0, 0, 255],
            "yellow" => [255, 255, 0],
            "cyan" | "aqua" => [0, 255, 255],
            "magenta" | "fuchsia" => [255, 0, 255],
            "gray" | "grey" => [128, 128, 128],
            "darkgray" | "darkgrey" => [169, 169, 169],
            "lightgray" | "lightgrey" => [211, 211, 211],
            "silver" => [192, 192, 192],
            "orange" => [255, 165, 0],
            "purple" => [128, 0, 128],
            "pink" => [255, 192, 203],
            "brown" => [165, 42, 42],
            "navy" => [0, 0, 128],
            "teal" => [0, 128, 128],
            "olive" => [128, 128, 0],
            "maroon" => [128, 0, 0],
            "gold" => [255, 215, 0],
            "violet" => [238, 130, 238],
            "indigo" => [75, 0, 130],
            "transparent" => {
                return Ok([0, 0, 0, 0]);
            }
            _ => bail!("unknown colour '{c}' (use a name such as white, black, red, or 0xRRGGBB)"),
        };
        [rgb[0], rgb[1], rgb[2], 255]
    };
    if let Some(a) = alpha {
        // Truncated, as FFmpeg does (red@0.5 is 127); the epsilon keeps hexadecimal values exact.
        rgba[3] = (a * 255.0 + 1e-6) as u8;
    }
    Ok(rgba)
}

/// Limited-range YUV of an RGB colour (BT.601, as FFmpeg's drawing utilities use for
/// `yuv420p` without colour space information; BT.709 when `bt709`).
pub fn yuv_of(rgb: [u8; 4], bt709: bool) -> (u8, u8, u8) {
    crate::media::frame::rgb_to_yuv_px(rgb[0], rgb[1], rgb[2], if bt709 { 1 } else { 2 })
}

/// A colour space to draw in: the matrix (ISO/IEC 23091-2 numbers) and the range.
#[derive(Clone, Copy, Debug)]
pub struct Cs {
    pub matrix: u32,
    pub full: bool,
}

impl Cs {
    pub fn of(i: &super::filter::VInfo) -> Cs {
        Cs { matrix: i.matrix, full: i.full_range }
    }
    /// YUV of an RGB colour in this colour space.
    pub fn yuv(&self, rgb: [u8; 4]) -> (u8, u8, u8) {
        let (kr, kb) = match self.matrix {
            1 => (0.2126, 0.0722),
            9 | 10 => (0.2627, 0.0593),
            _ => (0.299, 0.114),
        };
        let (r, g, b) = (rgb[0] as f64 / 255.0, rgb[1] as f64 / 255.0, rgb[2] as f64 / 255.0);
        let y = kr * r + (1.0 - kr - kb) * g + kb * b;
        let u = (b - y) / (2.0 * (1.0 - kb));
        let v = (r - y) / (2.0 * (1.0 - kr));
        let c = |x: f64| x.round().clamp(0.0, 255.0) as u8;
        if self.full {
            (c(255.0 * y), c(128.0 + 255.0 * u), c(128.0 + 255.0 * v))
        } else {
            (c(16.0 + 219.0 * y), c(128.0 + 224.0 * u), c(128.0 + 224.0 * v))
        }
    }
}

/// Any picture as owned 4:2:0.
pub fn to_yuv(i: &Img, full: bool, matrix: u32) -> Yuv {
    match i {
        Img::Yuv(y) => y.clone(),
        Img::Packed { pix: Pix::Rgb24, w, h, data } => super::scale::rgb_to_yuv(data, *w, *h, full, matrix),
        Img::Packed { pix: Pix::Rgba, w, h, data } => {
            let rgb: Vec<u8> = data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            super::scale::rgb_to_yuv(&rgb, *w, *h, full, matrix)
        }
        Img::Packed { pix: _, w, h, data } => {
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            let y = if full { data.clone() } else { data.iter().map(|&v| (16 + (v as u32 * 219 + 127) / 255) as u8).collect() };
            Yuv { w: *w, h: *h, y, u: vec![128; cw * ch], v: vec![128; cw * ch] }
        }
    }
}

/// Any picture as packed RGB24.
pub fn to_rgb(i: &Img, full: bool, matrix: u32) -> Vec<u8> {
    match i {
        Img::Yuv(y) => super::scale::yuv_to_rgb(y, full, matrix),
        Img::Packed { pix: Pix::Rgb24, data, .. } => data.clone(),
        Img::Packed { pix: Pix::Rgba, data, .. } => data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect(),
        Img::Packed { pix: _, data, .. } => data.iter().flat_map(|&v| [v, v, v]).collect(),
    }
}

/// Convert a frame's picture to `pix`.
pub fn convert(f: &mut VFrame, pix: Pix, full: bool, matrix: u32) {
    convert_img(&mut f.img, pix, full, matrix);
}

/// Convert a picture to `pix`.
pub fn convert_img(img: &mut Img, pix: Pix, full: bool, matrix: u32) {
    if img.pix() == pix {
        return;
    }
    let (w, h) = (img.w(), img.h());
    *img = match pix {
        Pix::Yuv420p => Img::Yuv(to_yuv(img, full, matrix)),
        Pix::Rgb24 => Img::Packed { pix, w, h, data: to_rgb(img, full, matrix) },
        Pix::Rgba => Img::Packed { pix, w, h, data: to_rgb(img, full, matrix).chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect() },
        Pix::Gray => {
            let y = to_yuv(img, full, matrix);
            let data = if full { y.y } else { y.y.iter().map(|&v| (((v as i32 - 16) * 255 + 109) / 219).clamp(0, 255) as u8).collect() };
            Img::Packed { pix, w, h, data }
        }
    };
}

/// Text laid out with the bundled font at `size` pixels per em: an alpha mask of its ink,
/// with FFmpeg drawtext's metrics (`tw` = advance width, `th` = ink height from the tallest
/// glyph top to the lowest glyph bottom; `y` addresses the top of the tallest glyph).
pub struct TextMask {
    pub w: usize,
    pub h: usize,
    pub alpha: Vec<u8>,
}

/// The largest text Retina draws, in pixels per em (drawtext `fontsize`; subtitles are
/// clamped to it). The rasteriser writes out of bounds on very large glyphs (seen at 32768
/// and 65536) and a glyph's coverage costs size^2 bytes; 4096 covers full-height text on an
/// 8K picture.
pub const MAX_TEXT_PX: f32 = 4096.0;

/// A glyph of a face, cached per size up to 512 pixels (larger glyphs are rasterised each time,
/// so the cache stays small). A size outside (0, MAX_TEXT_PX] draws nothing.
fn glyph(face: fonts::Face, c: char, size: f32) -> (fontdue::Metrics, Vec<u8>) {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<(usize, char, u32), (fontdue::Metrics, Vec<u8>)>>> = OnceLock::new();
    if size.is_nan() || size <= 0.0 || size > MAX_TEXT_PX {
        let m = compose::sub_font().metrics(' ', 1.0);
        return (fontdue::Metrics { width: 0, height: 0, advance_width: 0.0, advance_height: 0.0, ..m }, vec![]);
    }
    let cache = size <= 512.0;
    let key = (face as *const _ as usize, c, size.to_bits());
    if cache {
        if let Some(g) = CACHE.get_or_init(Default::default).lock().unwrap().get(&key) {
            return g.clone();
        }
    }
    let g = face.rasterize(c, size);
    if cache {
        CACHE.get_or_init(Default::default).lock().unwrap().insert(key, g.clone());
    }
    g
}

/// How text is laid out: FFmpeg drawtext's font, `line_spacing`, `tabsize` and `text_align`
/// (0 left, 1 centre, 2 right).
pub struct TextLook {
    pub face: fonts::Face,
    pub line_spacing: i32,
    pub tabsize: usize,
    pub align: u8,
}

/// Text laid out as [`TextMask`]; an error when the text would be larger than a picture can
/// be (FFmpeg's picture size rule), so a long string at a large size cannot exhaust memory.
pub fn text_mask(s: &str, size: f32, look: &TextLook) -> Result<TextMask> {
    let spaced = s.replace('\t', &" ".repeat(look.tabsize));
    let s = spaced.as_str();
    let lines: Vec<&str> = s.split('\n').collect();
    let mut glyphs = vec![];
    // The glyph pictures are held until the text is laid out: bound them first.
    if s.chars().count() as f64 * (size as f64).powi(2) > (1u64 << 30) as f64 {
        anyhow::bail!("the text is too large to draw ({} characters of size {size})", s.chars().count());
    }
    // Ascent (above baseline) and descent of the ink, over all glyphs.
    let (mut top, mut bottom) = (0i32, 0i32);
    for line in &lines {
        for c in line.chars() {
            let (m, bmp) = glyph(look.face, c, size);
            if m.width > 0 && m.height > 0 {
                top = top.max(m.ymin + m.height as i32);
                bottom = bottom.min(m.ymin);
            }
            glyphs.push((c, m, bmp));
        }
    }
    // The bundled font's lines are FFmpeg's measured 1.17 em; another font states its own.
    let line_h = if std::ptr::eq(look.face, compose::sub_font()) {
        (size * 1.17).ceil() as i32
    } else {
        look.face.horizontal_line_metrics(size).map_or((size * 1.17).ceil(), |m| (m.ascent - m.descent).ceil()) as i32
    };
    let line_h = (line_h + look.line_spacing).max(1);
    let ink_h = (top - bottom).max(1);
    let mut width = 0f32;
    let mut pen_rows = vec![];
    let mut k = 0;
    for line in &lines {
        let mut pen = 0f32;
        let mut row = vec![];
        for _ in line.chars() {
            let (c, m, _) = &glyphs[k];
            row.push((k, pen));
            let _ = c;
            pen += m.advance_width;
            k += 1;
        }
        width = width.max(pen);
        pen_rows.push((pen, row));
    }
    let w = width.ceil().max(1.0) as usize;
    let h = (ink_h as i64 + line_h as i64 * (lines.len() as i64 - 1)).max(1) as usize;
    crate::ff::filter::check_picture_size(w, h).map_err(|e| anyhow::anyhow!("the text is too large to draw ({e})"))?;
    let mut alpha = vec![0u8; w * h];
    for (li, (len, row)) in pen_rows.iter().enumerate() {
        let shift = (width - len) * look.align as f32 / 2.0;
        let baseline = top + li as i32 * line_h;
        for &(k, pen) in row {
            let (_, m, bmp) = &glyphs[k];
            let gx = (shift + pen + m.xmin as f32).round() as i32;
            let gy = baseline - (m.ymin + m.height as i32);
            for j in 0..m.height {
                for i in 0..m.width {
                    let (x, y) = (gx + i as i32, gy + j as i32);
                    if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                        let a = &mut alpha[y as usize * w + x as usize];
                        *a = (*a).max(bmp[j * m.width + i]);
                    }
                }
            }
        }
    }
    Ok(TextMask { w, h, alpha })
}

/// Blend a solid colour through an alpha mask (scaled by the colour's own alpha) into a
/// 4:2:0 picture at `(x0, y0)`.
pub fn blend_mask(dst: &mut Yuv, mask: &[u8], mw: usize, mh: usize, x0: i64, y0: i64, rgba: [u8; 4], cs: Cs) {
    let (cy, cu, cv) = cs.yuv(rgba);
    let ca = rgba[3] as u32;
    let (w, h) = (dst.w as i64, dst.h as i64);
    let cw = dst.w.div_ceil(2);
    let ch = dst.h.div_ceil(2);
    let mut acc = vec![0u32; cw * ch];
    let (cx0, cy0) = ((x0.max(0) / 2) as usize, (y0.max(0) / 2) as usize);
    for my in 0..mh {
        let y = y0 + my as i64;
        if y < 0 || y >= h {
            continue;
        }
        for mx in 0..mw {
            let x = x0 + mx as i64;
            if x < 0 || x >= w {
                continue;
            }
            let a = mask[my * mw + mx] as u32 * ca / 255;
            if a == 0 {
                continue;
            }
            let i = (y * w + x) as usize;
            dst.y[i] = ((dst.y[i] as u32 * (255 - a) + cy as u32 * a + 127) / 255) as u8;
            acc[(y as usize / 2) * cw + x as usize / 2] += a;
        }
    }
    let _ = (cx0, cy0);
    for (i, &a4) in acc.iter().enumerate() {
        if a4 == 0 {
            continue;
        }
        let a = (a4 / 4).min(255);
        dst.u[i] = ((dst.u[i] as u32 * (255 - a) + cu as u32 * a + 127) / 255) as u8;
        dst.v[i] = ((dst.v[i] as u32 * (255 - a) + cv as u32 * a + 127) / 255) as u8;
    }
}

/// Fill a rectangle (clipped) with a colour, blended by its alpha.
pub fn fill_rect(dst: &mut Yuv, x0: i64, y0: i64, rw: i64, rh: i64, rgba: [u8; 4], cs: Cs) {
    let x1 = (x0 + rw).min(dst.w as i64);
    let y1 = (y0 + rh).min(dst.h as i64);
    let (x0, y0) = (x0.max(0), y0.max(0));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (mw, mh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    blend_mask(dst, &vec![255u8; mw * mh], mw, mh, x0, y0, rgba, cs);
}

/// What drawing does to the alpha of an RGBA picture, measured from FFmpeg 8's output: drawbox
/// leaves it, drawtext blends it towards the colour's own alpha.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AlphaDraw {
    Keep,
    Blend,
}

/// `blend_mask` on any picture: RGB and RGBA are drawn on as they are (no 4:2:0 round trip),
/// gray goes through 4:2:0.
#[allow(clippy::too_many_arguments)]
pub fn draw_mask(img: &mut Img, mask: &[u8], mw: usize, mh: usize, x0: i64, y0: i64, rgba: [u8; 4], i: &super::filter::VInfo, alpha: AlphaDraw) {
    match img {
        Img::Yuv(y) => blend_mask(y, mask, mw, mh, x0, y0, rgba, Cs::of(i)),
        _ => draw_px(img, mw, mh, x0, y0, rgba, i, alpha, |k| mask[k] as u32),
    }
}

/// `fill_rect` on any picture, as `draw_mask`.
#[allow(clippy::too_many_arguments)]
pub fn draw_rect(img: &mut Img, x0: i64, y0: i64, rw: i64, rh: i64, rgba: [u8; 4], i: &super::filter::VInfo, alpha: AlphaDraw) {
    let (x1, y1) = ((x0 + rw).min(img.w() as i64), (y0 + rh).min(img.h() as i64));
    let (x0, y0) = (x0.max(0), y0.max(0));
    if x1 > x0 && y1 > y0 {
        draw_px(img, (x1 - x0) as usize, (y1 - y0) as usize, x0, y0, rgba, i, alpha, |_| 255)
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_px(img: &mut Img, mw: usize, mh: usize, x0: i64, y0: i64, rgba: [u8; 4], i: &super::filter::VInfo, alpha: AlphaDraw, mask: impl Fn(usize) -> u32) {
    if matches!(img, Img::Packed { pix: Pix::Gray, .. }) {
        *img = Img::Yuv(to_yuv(img, i.full_range, i.matrix));
    }
    match img {
        Img::Yuv(y) => blend_mask(y, &(0..mw * mh).map(|k| mask(k) as u8).collect::<Vec<u8>>(), mw, mh, x0, y0, rgba, Cs::of(i)),
        Img::Packed { pix, w, h, data } => {
            let n = if *pix == Pix::Rgba { 4 } else { 3 };
            let drawn = if n == 4 && alpha == AlphaDraw::Blend { 4 } else { 3 };
            for my in 0..mh as i64 {
                let y = y0 + my;
                if y < 0 || y >= *h as i64 {
                    continue;
                }
                for mx in (-x0).max(0)..(mw as i64).min(*w as i64 - x0) {
                    let a = mask((my * mw as i64 + mx) as usize) * rgba[3] as u32 / 255;
                    if a == 0 {
                        continue;
                    }
                    let p = (y as usize * *w + (x0 + mx) as usize) * n;
                    for (d, c) in data[p..p + drawn].iter_mut().zip(rgba) {
                        *d = ((*d as u32 * (255 - a) + c as u32 * a) / 255) as u8;
                    }
                }
            }
        }
    }
}

/// Evaluate `e` once with variables from a list.
pub fn eval_with(e: &Expr, vars: &[(&str, f64)], regs: &mut Regs) -> Result<f64> {
    e.eval(&|n| vars.iter().find(|(k, _)| *k == n).map(|v| v.1), regs)
}
