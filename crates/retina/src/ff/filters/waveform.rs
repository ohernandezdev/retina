//! showwavespic: the whole stream's waveform as one RGBA picture.
//!
//! Options follow `ffmpeg -h filter=showwavespic`. The output format and timing were
//! measured with `ffmpeg`: one frame, pts 0, time base 1/1, full-range RGBA.

use super::super::filter::*;
use super::super::graph::Opts;
use super::audio::{aframe, ain};
use super::bool_opt;
use anyhow::{bail, Result};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Amp {
    Lin,
    Log,
}

struct WavePicture {
    w: usize,
    h: usize,
    split: bool,
    colors: Vec<[u8; 4]>,
    amp: Amp,
    /// draw=full: every pixel gets the channel's colour; draw=scale: colours are scaled and added.
    full: bool,
    peak: bool,
    ch: usize,
    /// Every sample as s16, interleaved.
    samples: Vec<i16>,
    sent: bool,
}

/// A sample in -1..1 as s16: round half to even, then clamp.
fn to_s16(x: f32) -> i16 {
    super::rint(x as f64 * 32768.0).clamp(-32768.0, 32767.0) as i16
}

impl WavePicture {
    /// The bar height in a band `band` rows high for a column value `v` (0..=32768).
    fn bar(&self, v: u32, band: usize) -> usize {
        let h = match self.amp {
            Amp::Lin => (v as u64 * band as u64 + 16383) / 32767,
            Amp::Log => ((1.0 + v as f64).log10() * band as f64 / 32768f64.log10()) as u64,
        };
        (h as usize).min(band)
    }

    /// The per-column values of every channel: the mean or the peak of |x|.
    fn columns(&self) -> Result<Vec<Vec<u32>>> {
        let ch = self.ch;
        let total = self.samples.len() / ch;
        let per = total / self.w;
        if per == 0 {
            bail!("showwavespic: {total} samples are too few for {} columns", self.w);
        }
        let mut cols = vec![vec![0u32; self.w]; ch];
        for x in 0..self.w {
            let from = x * per;
            let to = if x + 1 == self.w { total } else { from + per };
            for (c, col) in cols.iter_mut().enumerate() {
                let it = self.samples[from * ch..to * ch].iter().skip(c).step_by(ch).map(|&s| (s as i32).unsigned_abs());
                col[x] = if self.peak { it.max().unwrap_or(0) } else { (it.map(u64::from).sum::<u64>() / (to - from) as u64) as u32 };
            }
        }
        Ok(cols)
    }

    fn picture(&self) -> Result<Vec<u8>> {
        let (w, h, ch) = (self.w, self.h, self.ch);
        let cols = self.columns()?;
        let band = if self.split { h / ch } else { h };
        let k = if self.split { 255 } else { 255 / ch as u32 };
        let mut pic = vec![0u8; w * h * 4];
        for (c, col) in cols.iter().enumerate() {
            // Channels past the list take its last colour.
            let color = self.colors[c.min(self.colors.len() - 1)];
            let paint = if self.full { color } else { color.map(|v| (v as u32 * k / 255) as u8) };
            let top = if self.split { c * band } else { 0 };
            for (x, &v) in col.iter().enumerate() {
                let bar = self.bar(v, band);
                let y0 = top + (band - bar) / 2;
                for y in y0..y0 + bar {
                    let px = &mut pic[(y * w + x) * 4..][..4];
                    for (p, &q) in px.iter_mut().zip(paint.iter()) {
                        *p = if self.full { q } else { p.wrapping_add(q) };
                    }
                }
            }
        }
        Ok(pic)
    }
}

impl Filter for WavePicture {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Audio]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let a = ain(inputs, "showwavespic")?;
        self.ch = a.channels.max(1);
        Ok(vec![PadInfo::V(VInfo {
            w: self.w,
            h: self.h,
            pix: Pix::Rgba,
            tb: Q::new(1, 1),
            fps: Q::new(1, 1),
            sar: Q::new(1, 1),
            full_range: true,
            matrix: 6,
            chroma_left: false,
            depth: 8,
            chroma: 1,
            yuva: false,
            named: None,
            negotiable: false,
            prim_trc: (None, None),
        })])
    }
    fn push(&mut self, _pad: usize, f: Frame, _ctx: &mut Ctx) -> Result<()> {
        let a = aframe(f, "showwavespic")?;
        self.samples.extend(a.data.iter().map(|&x| to_s16(x)));
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        if self.sent {
            return Ok(());
        }
        self.sent = true;
        let data = self.picture()?;
        self.samples = vec![];
        let img = Img::Packed { pix: Pix::Rgba, w: self.w, h: self.h, data };
        ctx.emit(0, Frame::V(VFrame { pts: 0, dur: 1, img, key: false, meta: vec![], sei: vec![], mafd: None }));
        Ok(())
    }
}

/// A colour as FFmpeg reads it here: a decimal alpha after `@` is truncated (`@0.7` is 178),
/// where the shared parser rounds.
fn wave_color(s: &str) -> Result<[u8; 4]> {
    let Some((base, a)) = s.rsplit_once('@') else { return super::color(s) };
    let mut c = super::color(base)?;
    c[3] = if let Some(h) = a.strip_prefix("0x") {
        u8::from_str_radix(h, 16).map_err(|_| anyhow::anyhow!("showwavespic: invalid alpha in '{s}'"))?
    } else {
        let v: f64 = a.parse().map_err(|_| anyhow::anyhow!("showwavespic: invalid alpha in '{s}'"))?;
        if !(0.0..=1.0).contains(&v) {
            bail!("showwavespic: invalid alpha value specifier '{a}' in '{s}'");
        }
        (v * 255.0) as u8
    };
    Ok(c)
}

pub fn make_showwavespic(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let (w, h) = super::video::size(o.any(&["size", "s"]).unwrap_or("600x240"))?;
    let amp = match o.any(&["scale"]).unwrap_or("lin") {
        "lin" | "0" => Amp::Lin,
        "log" | "1" => Amp::Log,
        v @ ("sqrt" | "cbrt" | "2" | "3") => return Err(super::super::args::unsupported(format!("showwavespic scale={v} is not supported (lin, log)"))),
        v => bail!("showwavespic: invalid scale '{v}'"),
    };
    let full = match o.any(&["draw"]).unwrap_or("scale") {
        "scale" | "0" => false,
        "full" | "1" => true,
        v => bail!("showwavespic: invalid draw '{v}'"),
    };
    let peak = match o.any(&["filter"]).unwrap_or("average") {
        "average" | "0" => false,
        "peak" | "1" => true,
        v => bail!("showwavespic: invalid filter '{v}'"),
    };
    let names = o.any(&["colors"]).unwrap_or("red|green|blue|yellow|orange|lime|pink|magenta|brown");
    let colors = names.split('|').filter(|s| !s.is_empty()).map(wave_color).collect::<Result<Vec<_>>>()?;
    if colors.is_empty() {
        bail!("showwavespic: no colours");
    }
    Ok(Box::new(WavePicture { w, h, split: bool_opt(o, &["split_channels"], false)?, colors, amp, full, peak, ch: 1, samples: vec![], sent: false }))
}
