//! Drawing primitives for the generators: rectangles, shapes, text, noise.

use crate::util::{Pcg64, Rect, Rgb};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub type Color = [u8; 3];

/// Cap height / em size of the vendored DejaVu Sans Mono.
pub const CAP_RATIO: f32 = 0.729;

static FONT_BYTES: &[u8] = include_bytes!("../../assets/DejaVuSansMono.ttf");

fn font() -> &'static fontdue::Font {
    static F: OnceLock<fontdue::Font> = OnceLock::new();
    F.get_or_init(|| fontdue::Font::from_bytes(FONT_BYTES, fontdue::FontSettings::default()).expect("vendored font"))
}

/// Whether the bundled font draws `c` (otherwise it would be drawn as an empty box). Control
/// characters never count: the font's Mac Roman table gives U+0080 to U+009F the glyphs of
/// other letters, and fontdue merges it with the Unicode ones.
pub fn has_glyph(c: char) -> bool {
    !c.is_control() && font().lookup_glyph_index(c) != 0
}

type Glyph = (fontdue::Metrics, Vec<u8>);

/// A glyph of the bundled font at `px` pixels per em: its metrics and coverage bitmap.
pub fn glyph_at(c: char, px: f32) -> (fontdue::Metrics, Vec<u8>) {
    glyph(c, px)
}

fn glyph(c: char, px: f32) -> Glyph {
    static CACHE: OnceLock<Mutex<HashMap<(char, u32), Glyph>>> = OnceLock::new();
    let mut m = CACHE.get_or_init(Default::default).lock().unwrap();
    m.entry((c, px.to_bits())).or_insert_with(|| font().rasterize(c, px)).clone()
}

pub struct Canvas<'a>(pub &'a mut Rgb);

impl Canvas<'_> {
    pub fn blend(&mut self, x: i32, y: i32, c: Color, a: f32) {
        if x < 0 || y < 0 || x >= self.0.w as i32 || y >= self.0.h as i32 || a <= 0.0 {
            return;
        }
        let i = (y as usize * self.0.w + x as usize) * 3;
        for k in 0..3 {
            let v = self.0.data[i + k] as f32;
            self.0.data[i + k] = (v + (c[k] as f32 - v) * a.min(1.0) + 0.5) as u8;
        }
    }
    pub fn rect(&mut self, r: Rect, c: Color) {
        let r = r.clamp(self.0.w as i32, self.0.h as i32);
        for y in r.y0..r.y1 {
            let row = &mut self.0.data[(y as usize * self.0.w + r.x0 as usize) * 3..(y as usize * self.0.w + r.x1 as usize) * 3];
            for p in row.chunks_exact_mut(3) {
                p.copy_from_slice(&c);
            }
        }
    }
    pub fn rect_alpha(&mut self, r: Rect, c: Color, a: f32) {
        let r = r.clamp(self.0.w as i32, self.0.h as i32);
        for y in r.y0..r.y1 {
            for x in r.x0..r.x1 {
                self.blend(x, y, c, a);
            }
        }
    }
    /// Add a constant to every channel inside `r` (brightness flicker).
    pub fn brighten(&mut self, r: Rect, d: i32) {
        let r = r.clamp(self.0.w as i32, self.0.h as i32);
        for y in r.y0..r.y1 {
            let row = &mut self.0.data[(y as usize * self.0.w + r.x0 as usize) * 3..(y as usize * self.0.w + r.x1 as usize) * 3];
            for v in row {
                *v = (*v as i32 + d).clamp(0, 255) as u8;
            }
        }
    }
    /// Filled shape centred at `(cx, cy)` with the given size; `alpha` scales coverage.
    pub fn shape(&mut self, kind: Shape, cx: f32, cy: f32, size: f32, c: Color, alpha: f32) {
        let r = size / 2.0;
        for y in (cy - r - 1.0).floor() as i32..=(cy + r + 1.0).ceil() as i32 {
            for x in (cx - r - 1.0).floor() as i32..=(cx + r + 1.0).ceil() as i32 {
                let cov = kind.coverage(x as f32 + 0.5 - cx, y as f32 + 0.5 - cy, r);
                self.blend(x, y, c, cov * alpha);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Circle,
    Square,
    Triangle,
    Diamond,
}

impl Shape {
    pub const ALL: [Shape; 4] = [Shape::Circle, Shape::Square, Shape::Triangle, Shape::Diamond];
    pub fn name(&self) -> &'static str {
        match self {
            Shape::Circle => "circle",
            Shape::Square => "square",
            Shape::Triangle => "triangle",
            Shape::Diamond => "diamond",
        }
    }
    /// Anti-aliased coverage of a pixel centre at offset `(dx, dy)` for half-size `r`.
    pub fn coverage(&self, dx: f32, dy: f32, r: f32) -> f32 {
        let d = match self {
            Shape::Circle => r - (dx * dx + dy * dy).sqrt(),
            Shape::Square => r - dx.abs().max(dy.abs()),
            Shape::Diamond => (r - (dx.abs() + dy.abs())) * 0.7071,
            // Upward triangle: base at y = +r, apex at y = −r.
            Shape::Triangle => ((dy + r) * 0.5 - dx.abs()).min(r - dy) * 0.894,
        };
        (d + 0.5).clamp(0.0, 1.0)
    }
}

/// Draw `s` with its cap top at `y` and the given cap height; returns the tight ink box.
pub fn text(img: &mut Rgb, x: i32, y: i32, cap_h: f32, c: Color, s: &str) -> Rect {
    let px = cap_h / CAP_RATIO;
    let baseline = y as f32 + cap_h;
    let mut pen = x as f32;
    let mut bb = Rect::new(i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let mut cv = Canvas(img);
    for ch in s.chars() {
        let (m, bmp) = glyph(ch, px);
        let gx = (pen + m.xmin as f32).round() as i32;
        let gy = (baseline - (m.ymin as f32 + m.height as f32)).round() as i32;
        for j in 0..m.height {
            for i in 0..m.width {
                let a = bmp[j * m.width + i];
                if a > 0 {
                    cv.blend(gx + i as i32, gy + j as i32, c, a as f32 / 255.0);
                }
            }
        }
        if m.width > 0 && ch != ' ' {
            bb = bb.union(&Rect::new(gx, gy, gx + m.width as i32, gy + m.height as i32));
        }
        pen += m.advance_width;
    }
    if bb.x1 < bb.x0 {
        Rect::new(x, y, x, y)
    } else {
        bb
    }
}

/// Width of `s` in pixels at the given cap height (monospace).
pub fn text_width(cap_h: f32, s: &str) -> i32 {
    (glyph('M', cap_h / CAP_RATIO).0.advance_width * s.chars().count() as f32).ceil() as i32
}

/// Smooth value noise in [0, 1): random lattice with period `cell`, bilinear, several octaves.
pub struct ValueNoise {
    seed: u64,
}

impl ValueNoise {
    pub fn new(seed: u64) -> Self {
        ValueNoise { seed }
    }
    fn lattice(&self, x: i64, y: i64, o: u64) -> f32 {
        let mut h = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
            ^ self.seed.wrapping_add(o.wrapping_mul(0x1656_67B1_9E37_79F9));
        h ^= h >> 29;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 32;
        (h & 0xFFFF) as f32 / 65536.0
    }
    pub fn at(&self, x: f32, y: f32, cell: f32, octaves: u32) -> f32 {
        let (mut sum, mut amp, mut norm, mut c) = (0.0, 1.0, 0.0, cell);
        for o in 0..octaves {
            let (fx, fy) = (x / c, y / c);
            let (ix, iy) = (fx.floor() as i64, fy.floor() as i64);
            let (wx, wy) = (fx - ix as f32, fy - iy as f32);
            let (wx, wy) = (wx * wx * (3.0 - 2.0 * wx), wy * wy * (3.0 - 2.0 * wy));
            let v = self.lattice(ix, iy, o as u64) * (1.0 - wx) * (1.0 - wy)
                + self.lattice(ix + 1, iy, o as u64) * wx * (1.0 - wy)
                + self.lattice(ix, iy + 1, o as u64) * (1.0 - wx) * wy
                + self.lattice(ix + 1, iy + 1, o as u64) * wx * wy;
            sum += v * amp;
            norm += amp;
            amp *= 0.5;
            c *= 0.5;
        }
        sum / norm
    }
}

/// Temporal sensor noise: a bank of Gaussian fields, one picked per frame at a random offset.
pub struct NoiseBank {
    fields: Vec<Vec<i8>>,
    fw: usize,
    seed: u64,
}

impl NoiseBank {
    const MARGIN: usize = 64;
    pub fn new(seed: u64, w: usize, h: usize, sigma: f64) -> Self {
        let (fw, fh) = (w + Self::MARGIN, h + Self::MARGIN);
        let mut rng = Pcg64::new(seed, 0x4e4f_4953);
        let fields = (0..8).map(|_| (0..fw * fh).map(|_| (rng.gauss() * sigma).round().clamp(-127.0, 127.0) as i8).collect()).collect();
        NoiseBank { fields, fw, seed }
    }
    /// Add this frame's noise (same value on all three channels) after applying `gain`.
    pub fn apply(&self, img: &mut Rgb, frame: u32, gain: f32) {
        let mut rng = Pcg64::new(self.seed ^ 0xF00D, frame as u64);
        let field = &self.fields[rng.below(self.fields.len())];
        let (ox, oy) = (rng.below(Self::MARGIN), rng.below(Self::MARGIN));
        let lut: Vec<i16> = (0..256).map(|v| (v as f32 * gain).round() as i16).collect();
        let w = img.w;
        for (y, row) in img.data.chunks_exact_mut(w * 3).enumerate() {
            let nrow = &field[(y + oy) * self.fw + ox..(y + oy) * self.fw + ox + w];
            for (p, &n) in row.chunks_exact_mut(3).zip(nrow) {
                for v in p {
                    *v = (lut[*v as usize] + n as i16).clamp(0, 255) as u8;
                }
            }
        }
    }
}
