//! `rotate`: turn the picture clockwise by an angle in radians, with fixed-point sine and
//! cosine and nearest or bilinear sampling.
//!
//! Options and `rotw`/`roth` follow the user documentation and were checked against
//! black-box runs of `ffmpeg`. The
//! sine is the Taylor series x − x³/3! + x⁵/5! − x⁷/7! + x⁹/9! in integers.

use super::super::expr::{Expr, Regs};
use super::super::filter::*;
use super::super::graph::Opts;
use super::{bool_opt, color, eval_with, to_yuv, Cs};
use crate::media::frame::Yuv;
use anyhow::{anyhow, bail, Result};

/// Spell out `rotw(a)` and `roth(a)` (the rotated picture's bounding box) in plain expression
/// functions: rotw(a) = |iw·cos a| + |ih·sin a|, roth(a) = |ih·cos a| + |iw·sin a|.
pub fn rotate_funcs(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 32);
    let mut rest = s;
    loop {
        let w = rest.find("rotw(");
        let h = rest.find("roth(");
        let (at, wide) = match (w, h) {
            (None, None) => break,
            (Some(a), None) => (a, true),
            (None, Some(b)) => (b, false),
            (Some(a), Some(b)) => (a.min(b), a < b),
        };
        out.push_str(&rest[..at]);
        let open = at + 5;
        let mut depth = 1usize;
        let mut close = None;
        for (i, c) in rest[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            // Unbalanced: leave the rest for the parser to report.
            out.push_str(&rest[at..]);
            return out;
        };
        let arg = rotate_funcs(&rest[open..close]);
        let (a, b) = if wide { ("iw", "ih") } else { ("ih", "iw") };
        out.push_str(&format!("(abs({a}*cos({arg}))+abs({b}*sin({arg})))"));
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// One plane: `src` iw×ih into `dst` ow×oh with sine `s` and cosine `c` (2^−16 units).
/// `fill` None leaves uncovered samples as they are.
#[allow(clippy::too_many_arguments)]
fn rotate_plane(src: &[u8], iw: usize, ih: usize, dst: &mut [u8], ow: usize, oh: usize, s: i64, c: i64, bilinear: bool) {
    let (iwi, ihi) = (iw as i64, ih as i64);
    let xi = -((ow as i64 - 1) * c) / 2;
    let yi = ((ow as i64 - 1) * s) / 2;
    let mut xr = -((oh as i64 - 1) * s) / 2;
    let mut yr = -((oh as i64 - 1) * c) / 2;
    let cx = (iwi - 1) * 65536 / 2;
    let cy = (ihi - 1) * 65536 / 2;
    for row in dst.chunks_exact_mut(ow).take(oh) {
        let mut x = xr + xi + cx;
        let mut y = yr + yi + cy;
        for o in row.iter_mut() {
            let (x1, y1) = (x >> 16, y >> 16);
            if bilinear && x1 >= 0 && y1 >= 0 && x1 < iwi - 1 && y1 < ihi - 1 {
                // Inside: the four neighbours exist, no clamping.
                let p = y1 as usize * iw + x1 as usize;
                let q = &src[p..p + iw + 2];
                let (fx, fy) = (x & 0xffff, y & 0xffff);
                let top = (65536 - fx) * q[0] as i64 + fx * q[1] as i64;
                let bot = (65536 - fx) * q[iw] as i64 + fx * q[iw + 1] as i64;
                *o = (((65536 - fy) * top + fy * bot) >> 32) as u8;
            } else if (-1..=iwi).contains(&x1) && (-1..=ihi).contains(&y1) {
                let ix = x1.clamp(0, iwi - 1) as usize;
                let iy = y1.clamp(0, ihi - 1) as usize;
                if bilinear {
                    let fx = x & 0xffff;
                    let fy = y & 0xffff;
                    let ix2 = (ix + 1).min(iw - 1);
                    let iy2 = (iy + 1).min(ih - 1);
                    let (r0, r1) = (iy * iw, iy2 * iw);
                    let top = (65536 - fx) * src[r0 + ix] as i64 + fx * src[r0 + ix2] as i64;
                    let bot = (65536 - fx) * src[r1 + ix] as i64 + fx * src[r1 + ix2] as i64;
                    *o = (((65536 - fy) * top + fy * bot) >> 32) as u8;
                } else {
                    *o = src[iy * iw + ix];
                }
            }
            x += c;
            y -= s;
        }
        xr += s;
        yr += c;
    }
}

/// Exact quarter turns: 0, 1, 2 or 3 times π/2.
fn quarter_plane(src: &[u8], iw: usize, dst: &mut [u8], ow: usize, oh: usize, quarter: u8) {
    match quarter {
        0 => {
            for j in 0..oh {
                dst[j * ow..(j + 1) * ow].copy_from_slice(&src[j * iw..j * iw + ow]);
            }
        }
        2 => {
            for j in 0..oh {
                let s = &src[(oh - 1 - j) * iw..(oh - 1 - j) * iw + ow];
                for (o, v) in dst[j * ow..(j + 1) * ow].iter_mut().zip(s.iter().rev()) {
                    *o = *v;
                }
            }
        }
        _ => {
            // A transpose with a flip, in 32×32 tiles so both pictures stay in cache.
            const T: usize = 32;
            for j0 in (0..oh).step_by(T) {
                for i0 in (0..ow).step_by(T) {
                    for j in j0..(j0 + T).min(oh) {
                        let row = &mut dst[j * ow..(j + 1) * ow];
                        for i in i0..(i0 + T).min(ow) {
                            row[i] = if quarter == 1 { src[(ow - 1 - i) * iw + j] } else { src[i * iw + (oh - 1 - j)] };
                        }
                    }
                }
            }
        }
    }
}

struct Rotate {
    angle: Expr,
    ow_e: String,
    oh_e: String,
    fill: Option<[u8; 4]>,
    bilinear: bool,
    info: Option<VInfo>,
    out: (usize, usize),
    fill_yuv: (u8, u8, u8),
    n: u64,
    regs: Regs,
}

impl Rotate {
    fn vars(&self, n: f64, t: f64) -> [(&'static str, f64); 12] {
        let i = self.info.as_ref().unwrap();
        let (iw, ih) = (i.w as f64, i.h as f64);
        let (ow, oh) = (self.out.0 as f64, self.out.1 as f64);
        [
            ("n", n),
            ("t", t),
            ("hsub", 2.0),
            ("vsub", 2.0),
            ("in_w", iw),
            ("iw", iw),
            ("in_h", ih),
            ("ih", ih),
            ("out_w", ow),
            ("ow", ow),
            ("out_h", oh),
            ("oh", oh),
        ]
    }

    /// The rotated picture for angle `theta`. RGB and RGBA turn channel by channel, so they
    /// keep their colours and their alpha.
    fn render(&self, img: &Img, theta: f64) -> Img {
        let (ow, oh) = self.out;
        match img {
            Img::Packed { pix, w, h, data } if *pix != Pix::Gray => {
                let n = if *pix == Pix::Rgba { 4 } else { 3 };
                let mut out = vec![0u8; ow * oh * n];
                for c in 0..n {
                    let src: Vec<u8> = data.iter().skip(c).step_by(n).copied().collect();
                    let mut dst = vec![self.fill.map_or(0, |f| f[c]); ow * oh];
                    self.turn(&src, *w, *h, &mut dst, ow, oh, theta);
                    out.iter_mut().skip(c).step_by(n).zip(dst).for_each(|(o, v)| *o = v);
                }
                Img::Packed { pix: *pix, w: ow, h: oh, data: out }
            }
            _ => Img::Yuv(self.render_yuv(img, theta)),
        }
    }

    /// One plane of `iw`×`ih` samples turned by `theta` into `ow`×`oh`.
    #[allow(clippy::too_many_arguments)]
    fn turn(&self, src: &[u8], iw: usize, ih: usize, dst: &mut [u8], ow: usize, oh: usize, theta: f64) {
        match self.quarter(iw, ih, theta) {
            Some(q) => quarter_plane(src, iw, dst, ow, oh, q),
            None => {
                let a = (theta * (1u64 << 20) as f64) as i64;
                let (s, c) = (super::fixed_sine::sin_q16(a), super::fixed_sine::cos_q16(a));
                rotate_plane(src, iw, ih, dst, ow, oh, s, c, self.bilinear);
            }
        }
    }

    /// Quarter turns that fit the output exactly are moves of samples.
    fn quarter(&self, iw: usize, ih: usize, theta: f64) -> Option<u8> {
        let (ow, oh) = self.out;
        let pi = std::f64::consts::PI;
        [(0.0, 0u8), (pi / 2.0, 1), (pi, 2), (3.0 * pi / 2.0, 3)].into_iter().find_map(|(a, q)| {
            let fits = if q % 2 == 0 { (ow, oh) == (iw, ih) } else { (ow, oh) == (ih, iw) };
            ((theta - a).abs() < f32::EPSILON as f64 && fits).then_some(q)
        })
    }

    fn render_yuv(&self, img: &Img, theta: f64) -> Yuv {
        let i = self.info.as_ref().unwrap();
        let conv;
        let src = match img {
            Img::Yuv(y) => y,
            o => {
                conv = to_yuv(o, i.full_range, i.matrix);
                &conv
            }
        };
        let (ow, oh) = self.out;
        let (cw, ch) = (ow.div_ceil(2), oh.div_ceil(2));
        let (f0, f1, f2) = if self.fill.is_some() { self.fill_yuv } else { (0, 0, 0) };
        let mut dst = Yuv { w: ow, h: oh, y: vec![f0; ow * oh], u: vec![f1; cw * ch], v: vec![f2; cw * ch] };
        let (iw, ih) = (src.w, src.h);
        let (icw, ich) = (iw.div_ceil(2), ih.div_ceil(2));
        if let Some(q) = self.quarter(iw, ih, theta) {
            quarter_plane(&src.y, iw, &mut dst.y, ow, oh, q);
            quarter_plane(&src.u, icw, &mut dst.u, cw, ch, q);
            quarter_plane(&src.v, icw, &mut dst.v, cw, ch, q);
            return dst;
        }
        let a = (theta * (1u64 << 20) as f64) as i64;
        let s = super::fixed_sine::sin_q16(a);
        let c = super::fixed_sine::cos_q16(a);
        rotate_plane(&src.y, iw, ih, &mut dst.y, ow, oh, s, c, self.bilinear);
        rotate_plane(&src.u, icw, ich, &mut dst.u, cw, ch, s, c, self.bilinear);
        rotate_plane(&src.v, icw, ich, &mut dst.v, cw, ch, s, c, self.bilinear);
        dst
    }
}

impl Filter for Rotate {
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
        let Some(PadInfo::V(v)) = inputs.first() else { bail!("rotate needs a video input") };
        let mut v = v.clone();
        self.info = Some(v.clone());
        let ew = Expr::parse(&rotate_funcs(&self.ow_e))?;
        let eh = Expr::parse(&rotate_funcs(&self.oh_e))?;
        let (iw, ih) = (v.w as f64, v.h as f64);
        let mut regs = Regs::default();
        let size_vars = |ow: f64, oh: f64| {
            [("hsub", 2.0), ("vsub", 2.0), ("in_w", iw), ("iw", iw), ("in_h", ih), ("ih", ih), ("out_w", ow), ("ow", ow), ("out_h", oh), ("oh", oh)]
        };
        let w0 = eval_with(&ew, &size_vars(f64::NAN, f64::NAN), &mut regs)?;
        let h = eval_with(&eh, &size_vars(w0, f64::NAN), &mut regs)?;
        let w = eval_with(&ew, &size_vars(w0, h), &mut regs)?;
        let (w, h) = (w.round(), h.round());
        if !(w >= 1.0 && h >= 1.0 && w <= 32768.0 && h <= 32768.0) {
            bail!("rotate: invalid output size {w}x{h}");
        }
        self.out = (w as usize, h as usize);
        if let Some(c) = self.fill {
            self.fill_yuv = Cs::of(&v).yuv(c);
        }
        v.w = self.out.0;
        v.h = self.out.1;
        // Gray is turned in 4:2:0; the stream keeps its format, so a gray output gets it back.
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Frame::V(mut f) = f else { bail!("rotate: audio frame on a video pad") };
        let tb = self.info.as_ref().unwrap().tb;
        let vars = self.vars(self.n as f64, f.pts as f64 * tb.f());
        let theta = eval_with(&self.angle, &vars, &mut self.regs)?;
        self.n += 1;
        f.img = self.render(&f.img, if theta.is_nan() { 0.0 } else { theta });
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
}

pub fn make_rotate(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let angle = rotate_funcs(o.any(&["angle", "a"]).unwrap_or("0"));
    let fill = match o.any(&["fillcolor", "c"]).unwrap_or("black") {
        "none" => None,
        c => Some(color(c)?),
    };
    Ok(Box::new(Rotate {
        angle: Expr::parse(&angle).map_err(|e| anyhow!("rotate: {e}"))?,
        ow_e: o.any(&["out_w", "ow"]).unwrap_or("iw").to_string(),
        oh_e: o.any(&["out_h", "oh"]).unwrap_or("ih").to_string(),
        fill,
        bilinear: bool_opt(o, &["bilinear"], true)?,
        info: None,
        out: (0, 0),
        fill_yuv: (16, 128, 128),
        n: 0,
        regs: Regs::default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotw_roth_are_spelled_out() {
        assert_eq!(rotate_funcs("rotw(0.3)"), "(abs(iw*cos(0.3))+abs(ih*sin(0.3)))");
        assert_eq!(rotate_funcs("roth(PI/(2))+1"), "(abs(ih*cos(PI/(2)))+abs(iw*sin(PI/(2))))+1");
        assert_eq!(rotate_funcs("t*0.5"), "t*0.5");
    }

    #[test]
    fn quarter_turn_moves_corners() {
        // 3x2 input, π/2 gives 2x3: output (i, j) takes input (j, ow-1-i).
        let src = [1u8, 2, 3, 4, 5, 6];
        let mut dst = [0u8; 6];
        quarter_plane(&src, 3, &mut dst, 2, 3, 1);
        assert_eq!(dst, [4, 1, 5, 2, 6, 3]);
    }
}
