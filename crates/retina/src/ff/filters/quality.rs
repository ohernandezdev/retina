//! Picture-quality comparisons of two inputs: ssim and psnr, as FFmpeg computes them (8-bit
//! planar 4:2:0). The first input passes through; the second is the reference. Frames are
//! paired by time (`framesync.rs`); when one input ends before the other, its last frame is
//! repeated (`eof_action`, `shortest` and `repeatlast` change that). The summary line is logged when the filter ends.
//!
//! PSNR uses the standard formula; SSIM uses overlapping blocks (see `ssim_plane`).
//! Both were checked against `ffmpeg`.

use super::super::filter::*;
use super::super::graph::Opts;
use super::framesync::{main_and_second, FrameSync};
use anyhow::{bail, Result};
use std::io::Write;

fn vin(inputs: &[PadInfo], pad: usize, name: &str) -> Result<VInfo> {
    match inputs.get(pad) {
        Some(PadInfo::V(v)) => Ok(v.clone()),
        _ => bail!("{name} needs two video inputs"),
    }
}

/// The three planes of an 8-bit 4:2:0 picture with their sizes.
fn planes(img: &Img, name: &str) -> Result<[(Vec<u8>, usize, usize); 3]> {
    let y = match img {
        Img::Yuv(y) => y.clone(),
        Img::Packed { .. } => {
            return Err(super::super::args::unsupported(format!("{name}: the inputs must be YUV 4:2:0 (add format=yuv420p before it)")));
        }
    };
    let (cw, ch) = (y.w.div_ceil(2), y.h.div_ceil(2));
    Ok([(y.y, y.w, y.h), (y.u, cw, ch), (y.v, cw, ch)])
}

/// The frames of the main input and of the reference, paired by time.
struct Pair {
    fs: FrameSync,
}

impl Pair {
    fn new(o: &Opts, name: &str) -> Result<Pair> {
        Ok(Pair { fs: main_and_second(o, name)? })
    }
    /// The output's time base: the common unit of both inputs.
    fn configure(&mut self, main: Q, reference: Q) -> Q {
        self.fs.configure(&[main, reference]);
        self.fs.tb
    }
    /// The next main frame with the reference shown then; none before the reference's first
    /// frame (the main frame then passes without being measured).
    fn next(&mut self) -> Option<(VFrame, Option<VFrame>)> {
        while self.fs.advance() {
            let Some(mut m) = self.fs.take(0) else { continue };
            m.pts = self.fs.pts;
            m.dur = rescale(m.dur, self.fs.ins[0].tb, self.fs.tb);
            let r = self.fs.take(1);
            return Some((m, r));
        }
        None
    }
}

fn fixed(v: f64) -> String {
    if v.is_infinite() {
        "inf".into()
    } else {
        format!("{v:.6}")
    }
}

/// SSIM of one 8-bit plane: the index described in
/// "Image quality assessment: from error visibility to structural similarity", IEEE TIP 13(4),
/// 2004, with uniform weights over 8×8 windows that step by 4 pixels (each window is 2×2
/// blocks of 4×4). Checked against the output of `ffmpeg`.
fn ssim_plane(a: &[u8], b: &[u8], w: usize, h: usize) -> f64 {
    if w < 8 || h < 8 {
        return 1.0;
    }
    let (bw, bh) = (w / 4, h / 4);
    // Per 4×4 block: Σa, Σb, Σ(a²+b²), Σab.
    let mut blocks = vec![[0i64; 4]; bw * bh];
    for by in 0..bh {
        for row in 0..4 {
            let off = (by * 4 + row) * w;
            let (ra, rb) = (&a[off..off + bw * 4], &b[off..off + bw * 4]);
            for (bx, blk) in blocks[by * bw..(by + 1) * bw].iter_mut().enumerate() {
                let (mut sa, mut sb, mut sq, mut sab) = (0i64, 0i64, 0i64, 0i64);
                for k in bx * 4..bx * 4 + 4 {
                    let (x, y) = (ra[k] as i64, rb[k] as i64);
                    sa += x;
                    sb += y;
                    sq += x * x + y * y;
                    sab += x * y;
                }
                blk[0] += sa;
                blk[1] += sb;
                blk[2] += sq;
                blk[3] += sab;
            }
        }
    }
    const N: i64 = 64;
    // round(0.01²·255²·64) and round(0.03²·255²·64·63).
    const C1: i64 = 416;
    const C2: i64 = 235_963;
    let mut total = 0.0f64;
    for wy in 0..bh - 1 {
        let (top, bot) = (&blocks[wy * bw..(wy + 1) * bw], &blocks[(wy + 1) * bw..(wy + 2) * bw]);
        for wx in 0..bw - 1 {
            let mut s = [0i64; 4];
            for blk in [&top[wx], &top[wx + 1], &bot[wx], &bot[wx + 1]] {
                for k in 0..4 {
                    s[k] += blk[k];
                }
            }
            let [s1, s2, ss, s12] = s;
            let var_sum = ss * N - s1 * s1 - s2 * s2;
            let covar = s12 * N - s1 * s2;
            let num = (2 * s1 * s2 + C1) * (2 * covar + C2);
            let den = (s1 * s1 + s2 * s2 + C1) * (var_sum + C2);
            // Each window value is single precision; the sum is double (measured against
            // the ffmpeg binary: a float32 row sum is off in the 6th decimal of the dB value).
            total += (num as f32 / den as f32) as f64;
        }
    }
    total / ((bw - 1) * (bh - 1)) as f64
}

/// 10·log10(1/(1 − s)) for the mean s = `sum`/`n`; +∞ when s is 1.
fn ssim_db(sum: f64, n: f64) -> f64 {
    10.0 * (n / (n - sum)).log10()
}

struct Ssim {
    pair: Pair,
    sums: [f64; 3],
    total: f64,
    frames: u64,
    stats: Option<Box<dyn Write + Send>>,
}

impl Ssim {
    fn compare(&mut self, mut m: VFrame, r: &VFrame, ctx: &mut Ctx) -> Result<()> {
        let pa = planes(&m.img, "ssim")?;
        let pb = planes(&r.img, "ssim")?;
        if pa[0].1 != pb[0].1 || pa[0].2 != pb[0].2 {
            bail!("ssim: input sizes differ ({}x{} and {}x{})", pa[0].1, pa[0].2, pb[0].1, pb[0].2);
        }
        let area: usize = pa.iter().map(|p| p.1 * p.2).sum();
        let mut c = [0.0; 3];
        let mut all = 0.0;
        for k in 0..3 {
            c[k] = ssim_plane(&pa[k].0, &pb[k].0, pa[k].1, pa[k].2);
            all += c[k] * (pa[k].1 * pa[k].2) as f64 / area as f64;
            self.sums[k] += c[k];
        }
        self.total += all;
        self.frames += 1;
        for (k, n) in ["Y", "U", "V"].iter().enumerate() {
            m.meta.push((format!("lavfi.ssim.{n}"), format!("{:.6}", c[k])));
        }
        m.meta.push(("lavfi.ssim.All".into(), format!("{all:.6}")));
        m.meta.push(("lavfi.ssim.dB".into(), fixed(ssim_db(all, 1.0))));
        if let Some(w) = self.stats.as_mut() {
            writeln!(w, "n:{} Y:{:.6} U:{:.6} V:{:.6} All:{:.6} ({})", self.frames, c[0], c[1], c[2], all, fixed(ssim_db(all, 1.0)))?;
        }
        ctx.emit(0, Frame::V(m));
        Ok(())
    }
    fn drain(&mut self, ctx: &mut Ctx) -> Result<()> {
        while let Some((m, r)) = self.pair.next() {
            match r {
                Some(r) => self.compare(m, &r, ctx)?,
                None => ctx.emit(0, Frame::V(m)),
            }
        }
        Ok(())
    }
}

impl Filter for Ssim {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video, Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let mut v = vin(inputs, 0, "ssim")?;
        v.tb = self.pair.configure(v.tb, vin(inputs, 1, "ssim")?.tb);
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Frame::V(v) = f else { bail!("ssim: audio frame on a video pad") };
        self.pair.fs.ins[pad].q.push_back(v);
        self.drain(ctx)
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        self.pair.fs.ins[pad].ended = true;
        self.drain(ctx)
    }
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        self.pair.fs.end_time(ends)
    }
    fn done(&self) -> bool {
        self.pair.fs.eof
    }
    fn closed(&self, _pad: usize) -> bool {
        self.pair.fs.eof
    }
    fn finish(&mut self, ctx: &mut Ctx) -> Result<()> {
        if let Some(w) = self.stats.as_mut() {
            w.flush()?;
        }
        if self.frames == 0 {
            return Ok(());
        }
        let n = self.frames as f64;
        let mut line = String::from("SSIM");
        for (k, c) in ["Y", "U", "V"].iter().enumerate() {
            line.push_str(&format!(" {c}:{:.6} ({})", self.sums[k] / n, fixed(ssim_db(self.sums[k], n))));
        }
        line.push_str(&format!(" All:{:.6} ({})", self.total / n, fixed(ssim_db(self.total, n))));
        ctx.info(&line);
        Ok(())
    }
}

fn stats_file(o: &Opts) -> Result<Option<Box<dyn Write + Send>>> {
    o.any(&["stats_file", "f"]).map(crate::ff::stage::side_file).transpose()
}

fn make_ssim(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(Ssim { pair: Pair::new(o, "ssim")?, sums: [0.0; 3], total: 0.0, frames: 0, stats: stats_file(o)? }))
}

// ------------------------------------------------------------------ psnr

fn psnr(mse: f64, frames: f64, max: f64) -> f64 {
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (max * max / (mse / frames)).log10()
    }
}

fn two(v: f64) -> String {
    if v.is_infinite() {
        "inf".into()
    } else {
        format!("{v:.2}")
    }
}

struct Psnr {
    pair: Pair,
    mse: f64,
    comp: [f64; 3],
    min_mse: f64,
    max_mse: f64,
    frames: u64,
    stats: Option<Box<dyn Write + Send>>,
}

impl Psnr {
    fn compare(&mut self, mut m: VFrame, r: &VFrame, ctx: &mut Ctx) -> Result<()> {
        let pa = planes(&m.img, "psnr")?;
        let pb = planes(&r.img, "psnr")?;
        if pa[0].1 != pb[0].1 || pa[0].2 != pb[0].2 {
            bail!("psnr: input sizes differ ({}x{} and {}x{})", pa[0].1, pa[0].2, pb[0].1, pb[0].2);
        }
        let area: usize = pa.iter().map(|p| p.1 * p.2).sum();
        let mut c = [0.0; 3];
        let mut mse = 0.0;
        for k in 0..3 {
            let (a, b, w, h) = (&pa[k].0, &pb[k].0, pa[k].1, pa[k].2);
            let sq: u64 = a[..w * h].iter().zip(&b[..w * h]).map(|(&x, &y)| ((x as i32 - y as i32).pow(2)) as u64).sum();
            c[k] = sq as f64 / (w * h) as f64;
            mse += c[k] * (w * h) as f64 / area as f64;
            self.comp[k] += c[k];
        }
        self.min_mse = if self.frames == 0 { mse } else { self.min_mse.min(mse) };
        self.max_mse = if self.frames == 0 { mse } else { self.max_mse.max(mse) };
        self.mse += mse;
        self.frames += 1;
        for (k, n) in ["y", "u", "v"].iter().enumerate() {
            m.meta.push((format!("lavfi.psnr.mse.{n}"), format!("{:.2}", c[k])));
            m.meta.push((format!("lavfi.psnr.psnr.{n}"), two(psnr(c[k], 1.0, 255.0))));
        }
        m.meta.push(("lavfi.psnr.mse_avg".into(), format!("{mse:.2}")));
        m.meta.push(("lavfi.psnr.psnr_avg".into(), two(psnr(mse, 1.0, 255.0))));
        if let Some(w) = self.stats.as_mut() {
            write!(w, "n:{} mse_avg:{:.2} mse_y:{:.2} mse_u:{:.2} mse_v:{:.2} ", self.frames, mse, c[0], c[1], c[2])?;
            writeln!(
                w,
                "psnr_avg:{} psnr_y:{} psnr_u:{} psnr_v:{} ",
                two(psnr(mse, 1.0, 255.0)),
                two(psnr(c[0], 1.0, 255.0)),
                two(psnr(c[1], 1.0, 255.0)),
                two(psnr(c[2], 1.0, 255.0))
            )?;
        }
        ctx.emit(0, Frame::V(m));
        Ok(())
    }
    fn drain(&mut self, ctx: &mut Ctx) -> Result<()> {
        while let Some((m, r)) = self.pair.next() {
            match r {
                Some(r) => self.compare(m, &r, ctx)?,
                None => ctx.emit(0, Frame::V(m)),
            }
        }
        Ok(())
    }
}

impl Filter for Psnr {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video, Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let mut v = vin(inputs, 0, "psnr")?;
        v.tb = self.pair.configure(v.tb, vin(inputs, 1, "psnr")?.tb);
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Frame::V(v) = f else { bail!("psnr: audio frame on a video pad") };
        self.pair.fs.ins[pad].q.push_back(v);
        self.drain(ctx)
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        self.pair.fs.ins[pad].ended = true;
        self.drain(ctx)
    }
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        self.pair.fs.end_time(ends)
    }
    fn done(&self) -> bool {
        self.pair.fs.eof
    }
    fn closed(&self, _pad: usize) -> bool {
        self.pair.fs.eof
    }
    fn finish(&mut self, ctx: &mut Ctx) -> Result<()> {
        if let Some(w) = self.stats.as_mut() {
            w.flush()?;
        }
        if self.frames == 0 {
            return Ok(());
        }
        let n = self.frames as f64;
        let mut line = String::from("PSNR");
        for (k, c) in ["y", "u", "v"].iter().enumerate() {
            line.push_str(&format!(" {c}:{}", fixed(psnr(self.comp[k], n, 255.0))));
        }
        line.push_str(&format!(
            " average:{} min:{} max:{}",
            fixed(psnr(self.mse, n, 255.0)),
            fixed(psnr(self.max_mse, 1.0, 255.0)),
            fixed(psnr(self.min_mse, 1.0, 255.0))
        ));
        ctx.info(&line);
        Ok(())
    }
}

fn make_psnr(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    Ok(Box::new(Psnr { pair: Pair::new(o, "psnr")?, mse: 0.0, comp: [0.0; 3], min_mse: 0.0, max_mse: 0.0, frames: 0, stats: stats_file(o)? }))
}

pub static FILTERS: &[FilterDef] = &[
    FilterDef {
        name: "ssim",
        help: "SSIM of the first input against the second (Y, U, V, All and dB; stats_file)",
        shorthand: &["stats_file"],
        options: &["stats_file", "f", "eof_action", "shortest", "repeatlast"],
        pads: "VV->V",
        make: make_ssim,
    },
    FilterDef {
        name: "psnr",
        help: "PSNR of the first input against the second (per plane, average, min, max; stats_file)",
        shorthand: &["stats_file"],
        options: &["stats_file", "f", "eof_action", "shortest", "repeatlast"],
        pads: "VV->V",
        make: make_psnr,
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identical_planes_give_one() {
        let a: Vec<u8> = (0..64 * 48).map(|i| (i * 7 % 251) as u8).collect();
        assert!((ssim_plane(&a, &a, 64, 48) - 1.0).abs() < 1e-6);
        assert!(ssim_db(1.0, 1.0).is_infinite());
        assert_eq!(fixed(f64::INFINITY), "inf");
    }
    #[test]
    fn noise_lowers_ssim() {
        let a: Vec<u8> = (0..64 * 48).map(|i| (i * 7 % 251) as u8).collect();
        let b: Vec<u8> = a.iter().enumerate().map(|(i, &x)| x.wrapping_add((i % 5) as u8 * 9)).collect();
        let s = ssim_plane(&a, &b, 64, 48);
        assert!(s < 0.99 && s > 0.0, "{s}");
    }
}
