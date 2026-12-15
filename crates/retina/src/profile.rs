//! Image cost profiles and the payload description.
//!
//! The three profiles are stylised families, not a claim about any
//! current model. They exist because they rank payloads differently.

use crate::util::Rect;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    /// ⌈w·h/750⌉ after downscaling to ≤ 1568 px on the long edge (Claude-like).
    Pixel,
    /// 258 tokens per image, downscaled to ≤ 768 px on the long edge (Gemini-like image input).
    Fixed,
    /// ⌈w/28⌉·⌈h/28⌉ + 2, at most 1280 patches (Qwen-like).
    Patch,
    /// The rule measured on a Qwen4-35B-A3B server: 32 px patches,
    /// round(w/32)·round(h/32) + 2, no downscale up to at least 2880×1620; an image below
    /// 256×256 px in area is enlarged to 64 patches. Not part of `ALL`: it contains only the three
    /// stylised profiles.
    Qwen4,
}

impl Profile {
    pub const ALL: [Profile; 3] = [Profile::Pixel, Profile::Fixed, Profile::Patch];

    pub fn name(&self) -> &'static str {
        match self {
            Profile::Pixel => "pixel",
            Profile::Fixed => "fixed",
            Profile::Patch => "patch",
            Profile::Qwen4 => "qwen4",
        }
    }

    pub fn parse(s: &str) -> Option<Profile> {
        Profile::ALL.into_iter().chain([Profile::Qwen4]).find(|p| p.name() == s)
    }

    /// Provider-side resize and cost of an image sent at `w × h`: (delivered w, delivered h, tokens).
    pub fn deliver(&self, w: u32, h: u32) -> (u32, u32, u32) {
        let (w, h) = (w.max(1) as f64, h.max(1) as f64);
        let shrink = |s: f64| ((w * s).round().max(1.0) as u32, (h * s).round().max(1.0) as u32);
        match self {
            Profile::Pixel => {
                let (dw, dh) = shrink((1568.0 / w.max(h)).min(1.0));
                (dw, dh, (dw as f64 * dh as f64 / 750.0).ceil() as u32)
            }
            Profile::Fixed => {
                let (dw, dh) = shrink((768.0 / w.max(h)).min(1.0));
                (dw, dh, 258)
            }
            Profile::Patch => {
                let patches = |dw: u32, dh: u32| dw.div_ceil(28) * dh.div_ceil(28);
                let mut s = 1.0f64;
                let (mut dw, mut dh) = shrink(s);
                while patches(dw, dh) > 1280 {
                    s *= 0.97;
                    (dw, dh) = shrink(s);
                }
                (dw, dh, patches(dw, dh) + 2)
            }
            Profile::Qwen4 => {
                // Round half to even, as the server's resize does.
                let rnd = |v: f64| {
                    let (f, r) = (v.floor(), v - v.floor());
                    (if r > 0.5 || (r == 0.5 && f as u64 % 2 == 1) { f + 1.0 } else { f }).max(1.0) as u32
                };
                let (pw, ph) = if w * h < 65536.0 {
                    let beta = (65536.0 / (w * h)).sqrt();
                    (((w * beta / 32.0).ceil()) as u32, ((h * beta / 32.0).ceil()) as u32)
                } else {
                    (rnd(w / 32.0), rnd(h / 32.0))
                };
                // Nothing is reduced, and enlarging a small crop adds no detail: the delivered
                // size is taken as the sent size.
                (w as u32, h as u32, pw * ph + 2)
            }
        }
    }

    /// Largest scale ≤ 1 at which a `w × h` region costs at most `tokens`.
    pub fn fit_scale(&self, w: u32, h: u32, tokens: u32) -> Option<f64> {
        let cost = |s: f64| self.deliver((w as f64 * s).round() as u32, (h as f64 * s).round() as u32).2;
        if cost(1.0) <= tokens {
            return Some(1.0);
        }
        if cost(16.0 / w.max(h) as f64) > tokens {
            return None;
        }
        let (mut lo, mut hi) = (16.0 / w.max(h) as f64, 1.0);
        for _ in 0..40 {
            let mid = 0.5 * (lo + hi);
            if cost(mid) <= tokens {
                lo = mid
            } else {
                hi = mid
            }
        }
        Some(lo)
    }

    /// Tile edge for sending a frame at native resolution as several images.
    pub fn tile_edge(&self) -> u32 {
        match self {
            Profile::Pixel => 1024,
            Profile::Fixed => 768,
            Profile::Patch => 980,
            Profile::Qwen4 => 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageKind {
    Context,
    DeltaCrop,
    Uniform,
    Scored,
    DiffCrop,
    Tile,
}

#[derive(Clone, Debug, Serialize)]
pub struct PayloadImage {
    pub frame: u32,
    /// Region in native pixels; `None` is the whole frame.
    pub roi: Option<Rect>,
    /// Size as sent.
    pub out_w: u32,
    pub out_h: u32,
    /// Delivered pixels per native pixel, after the provider's resize.
    pub scale: f64,
    pub tokens: u32,
    pub kind: ImageKind,
    /// Chosen because of content (not uniform fill or context).
    pub pick: bool,
    pub event: Option<usize>,
}

impl PayloadImage {
    /// Describe `roi` (or the whole `w × h` frame) sent at `send_scale`.
    pub fn new(p: Profile, frame: u32, roi: Option<Rect>, w: u32, h: u32, send_scale: f64, kind: ImageKind, pick: bool) -> Self {
        let (rw, rh) = roi.map(|r| (r.w() as u32, r.h() as u32)).unwrap_or((w, h));
        let (ow, oh) = (((rw as f64 * send_scale).round() as u32).max(1), ((rh as f64 * send_scale).round() as u32).max(1));
        let (dw, _dh, tokens) = p.deliver(ow, oh);
        PayloadImage { frame, roi, out_w: ow, out_h: oh, scale: dw as f64 / rw.max(1) as f64, tokens, kind, pick, event: None }
    }
    pub fn region(&self, w: u32, h: u32) -> Rect {
        self.roi.unwrap_or(Rect::new(0, 0, w as i32, h as i32))
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Payload {
    pub images: Vec<PayloadImage>,
    pub tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeline: Option<serde_json::Value>,
}

impl Payload {
    pub fn push(&mut self, img: PayloadImage) {
        self.tokens += img.tokens;
        self.images.push(img);
    }
    pub fn sort(&mut self) {
        self.images.sort_by_key(|i| (i.frame, i.roi.map(|r| (r.y0, r.x0))));
    }
}

/// A whole frame at native resolution as a grid of tiles.
pub fn tiles(p: Profile, frame: u32, w: u32, h: u32, kind: ImageKind, pick: bool) -> Vec<PayloadImage> {
    let te = p.tile_edge();
    let (nx, ny) = (w.div_ceil(te), h.div_ceil(te));
    let mut out = vec![];
    for j in 0..ny {
        for i in 0..nx {
            let r = Rect::new((i * w / nx) as i32, (j * h / ny) as i32, ((i + 1) * w / nx) as i32, ((j + 1) * h / ny) as i32);
            out.push(PayloadImage::new(p, frame, Some(r), w, h, 1.0, kind, pick));
        }
    }
    out
}
