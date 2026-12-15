//! GIF palette filters: palettegen (one palette for the whole stream, median cut) and
//! paletteuse (map each frame to it, Sierra-2-4A dithering by default), as FFmpeg's
//! `split[a][b];[a]palettegen[p];[b][p]paletteuse` recipe uses them.
//!
//! Behaviour matches FFmpeg's palettegen and paletteuse (used as the reference); this
//! implementation is original: its own median cut and colour search, with the standard
//! Floyd-Steinberg, Sierra and Bayer dithering kernels.

use super::super::filter::*;
use super::super::graph::Opts;
use super::{bool_opt, to_rgb};
use anyhow::{bail, Result};

fn vin(inputs: &[PadInfo], pad: usize, name: &str) -> Result<VInfo> {
    match inputs.get(pad) {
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

fn rgb_info(mut v: VInfo, w: usize, h: usize) -> VInfo {
    v.w = w;
    v.h = h;
    v.pix = Pix::Rgb24;
    v.full_range = true;
    v.depth = 8;
    v.chroma = 1;
    v.chroma_left = false;
    v
}

// ------------------------------------------------------------------ palettegen

/// The alpha samples of an RGBA picture.
fn alpha_of(img: &Img) -> Option<Vec<u8>> {
    match img {
        Img::Packed { pix: Pix::Rgba, data, .. } => Some(data.iter().skip(3).step_by(4).copied().collect()),
        _ => None,
    }
}

/// Histogram resolution: 6 bits per channel.
const BITS: u32 = 6;
const BINS: usize = 1 << (3 * BITS);

struct PaletteGen {
    info: Option<VInfo>,
    colors: usize,
    count: Vec<u32>,
    sum: Vec<[u64; 3]>,
    /// `stats_mode=diff`: only the pixels that changed since the last picture count.
    diff: bool,
    prev: Vec<u8>,
    /// Transparent pixels have an entry of their own.
    reserve: bool,
    clear: bool,
}

fn bin(r: u8, g: u8, b: u8) -> usize {
    let s = 8 - BITS;
    ((r as usize >> s) << (2 * BITS)) | ((g as usize >> s) << BITS) | (b as usize >> s)
}

/// Median cut over the occupied histogram bins: split the box with the largest squared error
/// along its longest axis at the weighted median, until `colors` boxes.
pub fn median_cut(count: &[u32], sum: &[[u64; 3]], colors: usize) -> Vec<[u8; 3]> {
    let mut bins: Vec<usize> = (0..count.len()).filter(|&i| count[i] > 0).collect();
    if bins.is_empty() {
        return vec![[0, 0, 0]];
    }
    let mean = |b: &[usize]| -> [f64; 3] {
        let n: f64 = b.iter().map(|&i| count[i] as f64).sum();
        let mut m = [0.0; 3];
        for &i in b {
            for c in 0..3 {
                m[c] += sum[i][c] as f64;
            }
        }
        m.map(|x| x / n.max(1.0))
    };
    let sse = |b: &[usize]| -> f64 {
        let m = mean(b);
        b.iter()
            .map(|&i| {
                let n = count[i] as f64;
                (0..3).map(|c| (sum[i][c] as f64 / n - m[c]).powi(2) * n).sum::<f64>()
            })
            .sum()
    };
    let mut boxes: Vec<(std::ops::Range<usize>, f64)> = vec![(0..bins.len(), sse(&bins))];
    while boxes.len() < colors {
        let Some((k, _)) = boxes.iter().enumerate().filter(|(_, (r, _))| r.len() > 1).max_by(|a, b| a.1 .1.total_cmp(&b.1 .1)) else { break };
        let (r, e) = boxes[k].clone();
        if e <= 0.0 {
            break;
        }
        let part = &mut bins[r.clone()];
        let avg = |i: usize, c: usize| sum[i][c] as f64 / count[i] as f64;
        let mut axis = 0;
        let mut widest = -1.0;
        for c in 0..3 {
            let (lo, hi) = part.iter().fold((f64::MAX, f64::MIN), |(lo, hi), &i| (lo.min(avg(i, c)), hi.max(avg(i, c))));
            if hi - lo > widest {
                widest = hi - lo;
                axis = c;
            }
        }
        part.sort_unstable_by(|&a, &b| avg(a, axis).total_cmp(&avg(b, axis)));
        let total: u64 = part.iter().map(|&i| count[i] as u64).sum();
        let mut acc = 0u64;
        let mut cut = 1;
        for (j, &i) in part.iter().enumerate() {
            acc += count[i] as u64;
            if acc * 2 >= total {
                cut = (j + 1).clamp(1, part.len() - 1);
                break;
            }
        }
        let (a, b) = (r.start..r.start + cut, r.start + cut..r.end);
        let (ea, eb) = (sse(&bins[a.clone()]), sse(&bins[b.clone()]));
        boxes[k] = (a, ea);
        boxes.push((b, eb));
    }
    boxes.iter().map(|(r, _)| mean(&bins[r.clone()]).map(|x| x.round().clamp(0.0, 255.0) as u8)).collect()
}

impl Filter for PaletteGen {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vin(inputs, 0, "palettegen")?;
        self.info = Some(v.clone());
        Ok(vec![PadInfo::V(rgb_info(v, 16, 16))])
    }
    fn push(&mut self, _pad: usize, f: Frame, _ctx: &mut Ctx) -> Result<()> {
        let f = vframe(f, "palettegen")?;
        let info = self.info.as_ref().unwrap();
        let rgb = to_rgb(&f.img, info.full_range, info.matrix);
        if self.count.is_empty() {
            self.count = vec![0; BINS];
            self.sum = vec![[0; 3]; BINS];
        }
        let alpha = alpha_of(&f.img);
        for (k, p) in rgb.chunks_exact(3).enumerate() {
            if alpha.as_ref().is_some_and(|a| a[k] < 128) && self.reserve {
                self.clear = true;
                continue;
            }
            if self.diff && self.prev.get(k * 3..k * 3 + 3) == Some(p) {
                continue;
            }
            let i = bin(p[0], p[1], p[2]);
            self.count[i] += 1;
            for c in 0..3 {
                self.sum[i][c] += p[c] as u64;
            }
        }
        if self.diff {
            self.prev = rgb;
        }
        Ok(())
    }
    fn eof(&mut self, _pad: usize, ctx: &mut Ctx) -> Result<()> {
        if self.count.is_empty() {
            return Ok(());
        }
        let pal = median_cut(&self.count, &self.sum, self.colors);
        let mut data = vec![0u8; 16 * 16 * 3];
        for (k, c) in pal.iter().enumerate().take(256) {
            data[k * 3..k * 3 + 3].copy_from_slice(c);
        }
        // Unused entries repeat the first colour (never a closer match than it).
        for k in pal.len()..256 {
            data.copy_within(0..3, k * 3);
        }
        ctx.emit(
            0,
            Frame::V(VFrame { pts: 0, dur: 1, img: Img::Packed { pix: Pix::Rgb24, w: 16, h: 16, data }, key: true, meta: vec![], sei: vec![], mafd: None }),
        );
        Ok(())
    }
}

// ------------------------------------------------------------------ paletteuse

#[derive(Clone, Copy, PartialEq)]
enum Dither {
    None,
    Bayer(u32),
    /// Error diffusion: where the error goes (columns right, rows down) and how much of it, over
    /// a common divisor. The published kernels of each method.
    Error(&'static [(i32, usize, i32)], i32),
}

const FLOYD_STEINBERG: Dither = Dither::Error(&[(1, 0, 7), (-1, 1, 3), (0, 1, 5), (1, 1, 1)], 16);
const HECKBERT: Dither = Dither::Error(&[(1, 0, 3), (0, 1, 3), (1, 1, 2)], 8);
const SIERRA2: Dither = Dither::Error(&[(1, 0, 4), (2, 0, 3), (-2, 1, 1), (-1, 1, 2), (0, 1, 3), (1, 1, 2), (2, 1, 1)], 16);
const SIERRA2_4A: Dither = Dither::Error(&[(1, 0, 2), (-1, 1, 1), (0, 1, 1)], 4);
const SIERRA3: Dither = Dither::Error(&[(1, 0, 5), (2, 0, 3), (-2, 1, 2), (-1, 1, 4), (0, 1, 5), (1, 1, 4), (2, 1, 2), (-1, 2, 2), (0, 2, 3), (1, 2, 2)], 32);
const BURKES: Dither = Dither::Error(&[(1, 0, 8), (2, 0, 4), (-2, 1, 2), (-1, 1, 4), (0, 1, 8), (1, 1, 4), (2, 1, 2)], 32);
const ATKINSON: Dither = Dither::Error(&[(1, 0, 1), (2, 0, 1), (-1, 1, 1), (0, 1, 1), (1, 1, 1), (0, 2, 1)], 8);

struct PaletteUse {
    info: Option<VInfo>,
    dither: Dither,
    palette: Option<Vec<[u8; 3]>>,
    held: Vec<VFrame>,
    /// Pixels less opaque than this are transparent (RGBA input).
    threshold: u8,
    /// `diff_mode=rectangle`: only the rectangle that changed is mapped again. The last input
    /// and output.
    rectangle: bool,
    last: Option<(Vec<u8>, Vec<u8>)>,
    /// Nearest palette index + 1 per 24-bit colour (0: not looked up yet).
    cache: Vec<u16>,
}

impl PaletteUse {
    fn nearest(&mut self, r: i32, g: i32, b: i32) -> usize {
        let (r, g, b) = (r.clamp(0, 255), g.clamp(0, 255), b.clamp(0, 255));
        let key = ((r as usize) << 16) | ((g as usize) << 8) | b as usize;
        if self.cache.is_empty() {
            self.cache = vec![0; 1 << 24];
        }
        let c = self.cache[key];
        if c > 0 {
            return c as usize - 1;
        }
        let pal = self.palette.as_ref().unwrap();
        let mut best = (i32::MAX, 0);
        for (k, p) in pal.iter().enumerate() {
            let d = (p[0] as i32 - r).pow(2) + (p[1] as i32 - g).pow(2) + (p[2] as i32 - b).pow(2);
            if d < best.0 {
                best = (d, k);
            }
        }
        self.cache[key] = best.1 as u16 + 1;
        best.1
    }

    fn apply(&mut self, mut f: VFrame) -> VFrame {
        let info = self.info.as_ref().unwrap();
        let (w, h) = (f.img.w(), f.img.h());
        let rgb = to_rgb(&f.img, info.full_range, info.matrix);
        let alpha = alpha_of(&f.img);
        // The part to map: all of it, or what changed since the last picture.
        let (mut x0, mut y0, mut x1, mut y1) = (0, 0, w, h);
        let mut out = vec![0u8; w * h * 3];
        if let (true, Some((before, shown))) = (self.rectangle && alpha.is_none(), &self.last) {
            out.copy_from_slice(shown);
            let changed = |i: usize| rgb[i * 3..i * 3 + 3] != before[i * 3..i * 3 + 3];
            let rows: Vec<usize> = (0..h).filter(|y| rgb[y * w * 3..(y + 1) * w * 3] != before[y * w * 3..(y + 1) * w * 3]).collect();
            match (rows.first(), rows.last()) {
                (Some(&a), Some(&b)) => {
                    (y0, y1) = (a, b + 1);
                    x0 = (0..w).find(|x| (y0..y1).any(|y| changed(y * w + x))).unwrap_or(0);
                    x1 = (0..w).rev().find(|x| (y0..y1).any(|y| changed(y * w + x))).map_or(w, |x| x + 1);
                }
                _ => (x1, y1) = (0, 0),
            }
        }
        // Error rows: the current one and the two below, two pixels wider on each side.
        let wide = w + 4;
        let mut err = vec![[0i32; 3]; wide * 3];
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * w + x) * 3;
                if alpha.as_ref().is_some_and(|a| a[y * w + x] < self.threshold) {
                    continue;
                }
                let mut c = [rgb[i] as i32, rgb[i + 1] as i32, rgb[i + 2] as i32];
                match self.dither {
                    Dither::None => {}
                    Dither::Bayer(scale) => {
                        // 8x8 ordered dither as FFmpeg builds it (bayer_scale, default 2).
                        let p = (((y & 7) << 3) | (x & 7)) as i32;
                        let q = p ^ (p >> 3);
                        let v = (q & 1) << 5 | (p & 1) << 4 | (q & 2) << 2 | (p & 2) << 1 | (q & 4) >> 1 | (p & 4) >> 2;
                        let d = (v >> scale) - (1 << (5 - scale));
                        for ch in &mut c {
                            *ch += d;
                        }
                    }
                    Dither::Error(..) => {
                        let e = err[y % 3 * wide + x + 2];
                        for k in 0..3 {
                            c[k] = (c[k] + e[k]).clamp(0, 255);
                        }
                    }
                }
                let k = self.nearest(c[0], c[1], c[2]);
                let p = self.palette.as_ref().unwrap()[k];
                out[i..i + 3].copy_from_slice(&p);
                if let Dither::Error(to, over) = self.dither {
                    let q = [c[0] - p[0] as i32, c[1] - p[1] as i32, c[2] - p[2] as i32];
                    for &(dx, dy, part) in to {
                        // Nothing is carried out of the part that is mapped.
                        let (tx, ty) = (x as i32 + dx, y + dy);
                        if tx < x0 as i32 || tx >= x1 as i32 || ty >= y1 {
                            continue;
                        }
                        let e = &mut err[ty % 3 * wide + tx as usize + 2];
                        for k in 0..3 {
                            e[k] += q[k] * part / over;
                        }
                    }
                }
            }
            err[y % 3 * wide..(y % 3 + 1) * wide].fill([0; 3]);
        }
        if self.rectangle {
            self.last = Some((rgb, out.clone()));
        }
        f.img = match alpha {
            Some(a) => {
                let data = out.chunks_exact(3).zip(a).flat_map(|(p, a)| if a < self.threshold { [0; 4] } else { [p[0], p[1], p[2], 255] }).collect();
                Img::Packed { pix: Pix::Rgba, w, h, data }
            }
            None => Img::Packed { pix: Pix::Rgb24, w, h, data: out },
        };
        f
    }
}

impl Filter for PaletteUse {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video, Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let v = vin(inputs, 0, "paletteuse")?;
        vin(inputs, 1, "paletteuse")?;
        self.info = Some(v.clone());
        let (w, h, clear) = (v.w, v.h, v.pix == Pix::Rgba);
        let mut o = rgb_info(v, w, h);
        if clear {
            o.pix = Pix::Rgba;
            o.named = Some(("pal8", Pix::Rgba));
        }
        Ok(vec![PadInfo::V(o)])
    }
    fn push(&mut self, pad: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let f = vframe(f, "paletteuse")?;
        if pad == 1 {
            if self.palette.is_none() {
                let rgb = to_rgb(&f.img, true, 1);
                // The transparent entry is not a colour to draw with.
                let clear = alpha_of(&f.img);
                let shown = |i: &usize| clear.as_ref().is_none_or(|a| a[*i] >= 128);
                let mut pal: Vec<[u8; 3]> = rgb.chunks_exact(3).take(256).enumerate().filter(|(i, _)| shown(i)).map(|(_, p)| [p[0], p[1], p[2]]).collect();
                pal.dedup();
                self.palette = Some(pal);
                for f in std::mem::take(&mut self.held) {
                    let o = self.apply(f);
                    ctx.emit(0, Frame::V(o));
                }
            }
            return Ok(());
        }
        if self.palette.is_none() {
            self.held.push(f);
        } else {
            let o = self.apply(f);
            ctx.emit(0, Frame::V(o));
        }
        Ok(())
    }
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        ends[0]
    }
    fn eof(&mut self, pad: usize, ctx: &mut Ctx) -> Result<()> {
        if pad == 1 && self.palette.is_none() && !self.held.is_empty() {
            ctx.warn("paletteuse: no palette received; frames dropped");
            self.held.clear();
        }
        Ok(())
    }
}

fn make_palettegen(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let max = super::ranged_opt(o, &["max_colors"], 256, 2, 256)? as usize;
    let reserve = bool_opt(o, &["reserve_transparent"], true)?;
    if reserve && max == 2 {
        bail!("max_colors=2 is only allowed without reserving a transparent color slot");
    }
    let diff = match o.get("stats_mode").unwrap_or("full") {
        "full" | "0" => false,
        "diff" | "1" => true,
        _ => return Err(super::super::args::unsupported("palettegen: stats_mode=single (a palette for each frame) is not supported (full and diff are)")),
    };
    let colors = if reserve { max - 1 } else { max };
    Ok(Box::new(PaletteGen { info: None, colors, count: vec![], sum: vec![], diff, prev: vec![], reserve, clear: false }))
}

fn make_paletteuse(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let scale = super::ranged_opt(o, &["bayer_scale"], 2, 0, 5)? as u32;
    let dither = match o.get("dither").unwrap_or("sierra2_4a") {
        "none" | "0" => Dither::None,
        "bayer" | "1" => Dither::Bayer(scale),
        "heckbert" | "2" => HECKBERT,
        "floyd_steinberg" | "3" => FLOYD_STEINBERG,
        "sierra2" | "4" => SIERRA2,
        "sierra2_4a" | "5" => SIERRA2_4A,
        "sierra3" | "6" => SIERRA3,
        "burkes" | "7" => BURKES,
        "atkinson" | "8" => ATKINSON,
        other => bail!("paletteuse: unknown dither mode '{other}'"),
    };
    super::only(o, &["new"], &["0", "false"], "paletteuse: one palette serves the whole stream")?;
    let rectangle = match o.get("diff_mode").unwrap_or("none") {
        "none" | "0" => false,
        "rectangle" | "1" => true,
        v => bail!("paletteuse: invalid diff_mode '{v}'"),
    };
    let threshold = super::ranged_opt(o, &["alpha_threshold"], 128, 0, 255)? as u8;
    Ok(Box::new(PaletteUse { info: None, dither, palette: None, held: vec![], threshold, rectangle, last: None, cache: vec![] }))
}

pub static FILTERS: &[FilterDef] = &[
    FilterDef {
        name: "palettegen",
        help: "one 256-colour palette for the whole stream (16x16 picture at the end), for paletteuse",
        shorthand: &[],
        options: &["max_colors", "reserve_transparent", "transparency_color", "stats_mode"],
        pads: "V->V",
        make: make_palettegen,
    },
    FilterDef {
        name: "paletteuse",
        help: "map frames to a palette from palettegen (2nd input), dither=sierra2_4a|floyd_steinberg|bayer|none",
        shorthand: &["dither"],
        options: &["dither", "bayer_scale", "diff_mode", "new", "alpha_threshold"],
        pads: "VV->V",
        make: make_paletteuse,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_cut_keeps_few_colours_exact() {
        let mut count = vec![0u32; BINS];
        let mut sum = vec![[0u64; 3]; BINS];
        for (c, n) in [([255u8, 0, 0], 10u32), ([0, 0, 255], 5), ([20, 200, 20], 1)] {
            let i = bin(c[0], c[1], c[2]);
            count[i] += n;
            for k in 0..3 {
                sum[i][k] += c[k] as u64 * n as u64;
            }
        }
        let mut p = median_cut(&count, &sum, 255);
        p.sort();
        assert_eq!(p, vec![[0, 0, 255], [20, 200, 20], [255, 0, 0]]);
        assert_eq!(median_cut(&count, &sum, 2).len(), 2);
    }
}
