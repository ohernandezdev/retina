//! Export filters (family C): `thumbnail` (the most representative frame of each batch) and
//! `setparams` (colour tags). `palettegen`/`paletteuse` are in `palette.rs`.
//!
//! Behaviour matches FFmpeg's thumbnail and setparams filters (used as the reference); this
//! implementation is original.

use super::int_opt;
use crate::ff::filter::*;
use crate::ff::graph::Opts;
use anyhow::{bail, Result};

// ------------------------------------------------------------------ thumbnail

struct Thumbnail {
    /// The log level that shows which frame was picked.
    log: i32,
    n: usize,
    batch: Vec<(VFrame, Vec<u32>)>,
    info: Option<VInfo>,
}

impl Thumbnail {
    fn hist(&self, img: &Img) -> Vec<u32> {
        let mut h = vec![0u32; 256 * 3];
        match img {
            Img::Yuv(y) => {
                for (p, plane) in [&y.y, &y.u, &y.v].into_iter().enumerate() {
                    for &v in plane.iter() {
                        h[p * 256 + v as usize] += 1;
                    }
                }
            }
            Img::Packed { pix, data, .. } => {
                let c = match pix {
                    Pix::Rgb24 => 3,
                    Pix::Rgba => 4,
                    _ => 1,
                };
                for px in data.chunks_exact(c) {
                    for k in 0..c.min(3) {
                        h[k * 256 + px[k] as usize] += 1;
                    }
                }
            }
        }
        h
    }

    /// The frame whose histogram is closest (sum of squared errors) to the batch average.
    fn pick(&mut self, ctx: &mut Ctx) {
        if self.batch.is_empty() {
            return;
        }
        let n = self.batch.len() as f64;
        let mut avg = vec![0f64; 256 * 3];
        for (_, h) in &self.batch {
            for (a, &v) in avg.iter_mut().zip(h) {
                *a += v as f64;
            }
        }
        for a in avg.iter_mut() {
            *a /= n;
        }
        let mut best = (f64::INFINITY, 0usize);
        for (i, (_, h)) in self.batch.iter().enumerate() {
            let e: f64 = h.iter().zip(&avg).map(|(&v, &a)| (v as f64 - a) * (v as f64 - a)).sum();
            if e < best.0 {
                best = (e, i);
            }
        }
        let tb = self.info.as_ref().map(|i| i.tb).unwrap_or(Q::new(1, 1));
        let count = self.batch.len();
        let (f, _) = self.batch.swap_remove(best.1);
        if ctx.level >= self.log {
            eprintln!("[{} @ 0x{:012x}] frame id #{} (pts_time={}) selected from a set of {count} images", ctx.label, ctx.addr, best.1, ts_str(f.pts, tb));
        }
        self.batch.clear();
        ctx.emit(0, Frame::V(f));
    }
}

impl Filter for Thumbnail {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, i: &[PadInfo]) -> Result<Vec<PadInfo>> {
        if let PadInfo::V(v) = &i[0] {
            self.info = Some(v.clone());
        }
        Ok(i.to_vec())
    }
    fn push(&mut self, _: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        let Frame::V(f) = f else { return Ok(()) };
        let h = self.hist(&f.img);
        self.batch.push((f, h));
        if self.batch.len() >= self.n {
            self.pick(ctx);
        }
        Ok(())
    }
    fn eof(&mut self, _: usize, ctx: &mut Ctx) -> Result<()> {
        self.pick(ctx);
        Ok(())
    }
}

fn make_thumbnail(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let n = int_opt(o, &["n"], 100)?;
    if n < 2 {
        bail!("thumbnail: n must be at least 2, got {n}");
    }
    let log = match o.get("log").unwrap_or("info") {
        "info" | "32" => 32,
        "verbose" | "40" => VERBOSE,
        "quiet" | "-8" => i32::MAX,
        v => bail!("thumbnail: invalid log '{v}'"),
    };
    Ok(Box::new(Thumbnail { log, n: n as usize, batch: vec![], info: None }))
}

// ------------------------------------------------------------------ setparams

/// Re-tag the colour of the frames (no conversion), as FFmpeg's setparams.
struct SetParams {
    matrix: Option<u32>,
    range: Option<bool>,
    prim_trc: (Option<u8>, Option<u8>),
}

impl Filter for SetParams {
    fn one_to_one(&self) -> bool {
        true
    }
    fn per_frame(&self) -> bool {
        true
    }
    fn commutes_with_maps(&self) -> bool {
        true
    }
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, i: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let PadInfo::V(v) = &i[0] else { bail!("setparams takes video") };
        let mut v = v.clone();
        if let Some(m) = self.matrix {
            v.matrix = m;
        }
        if let Some(r) = self.range {
            v.full_range = r;
        }
        v.prim_trc = (self.prim_trc.0.or(v.prim_trc.0), self.prim_trc.1.or(v.prim_trc.1));
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        ctx.emit(0, f);
        Ok(())
    }
}

fn make_setparams(o: &Opts, _: &Env) -> Result<Box<dyn Filter>> {
    let field = o.get("field_mode").unwrap_or("auto");
    if !matches!(field, "auto" | "prog" | "-1" | "2") {
        return Err(crate::ff::args::unsupported(format!("setparams: field_mode {field} is not supported (progressive video only)")));
    }
    let why = "setparams: the place of the chroma samples is not changed";
    super::only(o, &["chroma_location"], &["auto", "-1", "unspecified", "unknown", "left"], why)?;
    let tag = |k: &str, of: fn(&str) -> Result<u8>| o.get(k).filter(|v| !matches!(*v, "auto" | "-1")).map(of).transpose();
    Ok(Box::new(SetParams {
        prim_trc: (tag("color_primaries", crate::ff::options::primaries)?, tag("color_trc", crate::ff::options::transfer)?),
        matrix: o.get("colorspace").map(super::video::matrix_of).transpose()?.flatten(),
        range: o.get("range").map(super::video::range_of).transpose()?.flatten(),
    }))
}

pub static FILTERS: &[FilterDef] = &[
    FilterDef {
        name: "setparams",
        help: "set the colour tags (colorspace, range, color_primaries, color_trc) without converting",
        shorthand: &["field_mode"],
        options: &["field_mode", "range", "color_primaries", "color_trc", "colorspace", "chroma_location"],
        pads: "V->V",
        make: make_setparams,
    },
    FilterDef {
        name: "thumbnail",
        help: "the most representative frame of each batch of n frames (default 100)",
        shorthand: &["n", "log"],
        options: &["n", "log"],
        pads: "V->V",
        make: make_thumbnail,
    },
];
