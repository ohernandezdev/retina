//! Synthetic scenes for RM-03 (`retina gen --scenario motion-rm03 --seed 1`): an instrumented
//! fixed-step 2-D renderer that draws each scene and, separately, exports the true transforms it
//! used. Nothing is recorded from a real application.
//!
//! The renderer's conventions, which the exported transforms follow:
//!
//! - **Screen space** is media pixels: origin at the top-left corner of the picture, x right,
//!   y down; pixel `(i, j)` covers `[i, i+1) x [j, j+1)`. Each pixel averages 2x2 samples at
//!   `(i + 0.25 | 0.75, j + 0.25 | 0.75)`.
//! - **Camera projection**: `screen = zoom * R(roll) * (world - c) + pivot`, where `c` is the
//!   world point shown at the screen point `pivot`. A zoom about the pivot keeps that world
//!   point still.
//! - **Sprites** are rectangles `|u| <= hx, |v| <= hy` in local units, placed by their centre
//!   (their pivot) and a uniform scale: `world = scale * local + pos` (world-attached) or
//!   `screen = scale * local + pos` (screen-attached, like UI). A sprite's screen transform is
//!   then `screen = sigma * local + o`.
//! - **Sampling phase**: frame `k` shows the state at its presentation time `t_k` (the media
//!   timestamp), after animation and before rendering. Frames are written in presentation order.
//!
//! The truth goes to `labels/<case>.json` and `labels/index.json`, which no session references
//! and no command reads. A session gets only its pictures, its timing and neutral region boxes
//! (`r1`, `r2`: each sprite's box at the first frame), so an estimator never sees an expected
//! trajectory, a mask or a design label.

use crate::gen::repeats as vp9;
use crate::media::encode::{EncodeOpts, H264Writer};
use crate::media::frame::Yuv;
use crate::media::mux;
use crate::util::Rgb;
use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{json, Value};
use std::path::Path;

pub const SCENARIO: &str = "motion-rm03";

type F1 = Box<dyn Fn(f64) -> f64 + Sync>;
type F2 = Box<dyn Fn(f64) -> [f64; 2] + Sync>;

/// A procedural texture: value noise at three lattice spacings, continuous in (u, v).
#[derive(Clone, Copy, Debug)]
pub struct Tex {
    pub seed: u64,
    /// Mean luma (0-255) and amplitude; amplitude 0 is a flat colour.
    pub base: f64,
    pub amp: f64,
    /// The finest lattice spacing, texture units (the others are 2x and 4x).
    pub cell: f64,
    /// When positive: a Gaussian spot of this standard deviation (texture units) instead of
    /// noise, for the renderer's own checks.
    pub spot: f64,
    /// When `band[1] > 0`: a sum of 24 cosines with frequencies spread over `band` (cycles per
    /// texture unit), random orientations and phases, instead of value noise (expanded set).
    pub band: [f64; 2],
}

fn hash(seed: u64, x: i64, y: i64) -> f64 {
    let mut h = seed ^ (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    h = h.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    h ^= h >> 33;
    (h >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
}

fn value_noise(seed: u64, x: f64, y: f64) -> f64 {
    let (xf, yf) = (x.floor(), y.floor());
    let (xi, yi) = (xf as i64, yf as i64);
    let fade = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (u, v) = (fade(x - xf), fade(y - yf));
    let a = hash(seed, xi, yi);
    let b = hash(seed, xi + 1, yi);
    let c = hash(seed, xi, yi + 1);
    let d = hash(seed, xi + 1, yi + 1);
    let top = a + (b - a) * u;
    let bot = c + (d - c) * u;
    top + (bot - top) * v
}

impl Tex {
    pub fn eval(&self, u: f64, v: f64) -> f64 {
        if self.amp == 0.0 {
            return self.base;
        }
        if self.spot > 0.0 {
            return self.base + self.amp * (-(u * u + v * v) / (2.0 * self.spot * self.spot)).exp();
        }
        if self.band[1] > 0.0 {
            const N: i64 = 24;
            let mut s = 0.0;
            for i in 0..N {
                let (r0, r1, r2) = ((hash(self.seed, i, 1) + 1.0) / 2.0, (hash(self.seed, i, 2) + 1.0) / 2.0, (hash(self.seed, i, 3) + 1.0) / 2.0);
                let f = self.band[0] * (self.band[1] / self.band[0]).powf(r0);
                let th = std::f64::consts::TAU * r1;
                s += (std::f64::consts::TAU * f * (u * th.cos() + v * th.sin()) + std::f64::consts::TAU * r2).cos();
            }
            // Unit variance, about +-2.5 at most; stretched to fill the amplitude.
            let s = s * (2.0 / N as f64).sqrt();
            return self.base + self.amp * (s / 2.2).clamp(-1.0, 1.0);
        }
        let mut s = 0.0;
        for (o, w) in [(0u64, 0.45), (1, 0.33), (2, 0.22)] {
            let c = self.cell * (1u64 << o) as f64;
            s += w * value_noise(self.seed.wrapping_add(o * 7919), u / c, v / c);
        }
        // About +-1 at most; stretched so that the texture fills the amplitude.
        self.base + self.amp * (s * 1.8).clamp(-1.0, 1.0)
    }
}

fn tex(seed: u64, cell: f64) -> Tex {
    Tex { seed, base: 128.0, amp: 90.0, cell, spot: 0.0, band: [0.0, 0.0] }
}

/// A band-limited texture: wavelengths from 1/hi to 1/lo texture units.
fn band(seed: u64, lo: f64, hi: f64) -> Tex {
    Tex { seed, base: 128.0, amp: 90.0, cell: 1.0, spot: 0.0, band: [lo, hi] }
}

/// Wavelengths of 10 to 24 px (narrow band), and of 4 to 60 px (broadband).
const NARROW: [f64; 2] = [1.0 / 24.0, 1.0 / 10.0];
const BROAD: [f64; 2] = [1.0 / 60.0, 1.0 / 4.0];

fn flat(v: f64) -> Tex {
    Tex { seed: 0, base: v, amp: 0.0, cell: 1.0, spot: 0.0, band: [0.0, 0.0] }
}

pub enum Bg {
    Tex(Tex),
    /// Rows above `split` (screen y) show a far layer that moves `factor` times as fast.
    Parallax {
        far: Tex,
        near: Tex,
        split: f64,
        factor: f64,
    },
    /// A tilted ground plane under a camera moving along x: image speed grows with the row.
    Ground(Tex),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Attach {
    World,
    Screen,
}

pub struct Sprite {
    pub id: &'static str,
    pub attach: Attach,
    pub tex: Tex,
    pub half: [f64; 2],
    pub pos: F2,
    pub scale: F1,
    pub z: i32,
    /// A new texture every frame: an appearance that never repeats.
    pub flicker: bool,
    /// 0: before a cut, 1: after it, 2: in both.
    pub scene: u8,
    /// Rotation about the centre at time t, radians, clockwise on screen (expanded set).
    pub rot: F1,
}

pub struct Cam {
    pub c: F2,
    pub zoom: F1,
    pub pivot: [f64; 2],
    pub roll: F1,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Container {
    /// Lossless VP9 in WebM, 1 ms ticks: decoded luma equals the rendered luma.
    Webm,
    /// H.264 in MP4 at this QP, 90 kHz ticks.
    H264(u8),
}

pub struct Case {
    pub name: &'static str,
    pub w: usize,
    pub h: usize,
    /// Presentation times, seconds (frame k shows the state at times[k]).
    pub times: Vec<f64>,
    pub bg: Bg,
    /// The scene after a cut.
    pub bg2: Option<Tex>,
    pub cut: Option<usize>,
    pub cam: Cam,
    pub sprites: Vec<Sprite>,
    /// Luma gain and offset at time t.
    pub light: Box<dyn Fn(f64) -> (f64, f64) + Sync>,
    /// Standard deviation of per-pixel noise, luma.
    pub noise: f64,
    pub container: Container,
    /// Neutral region id -> sprite id, and the role each region is given on the command line.
    pub regions: Vec<(&'static str, &'static str, &'static str)>,
    /// Large scenes are left out of the test set (`write_set` with `large: false`).
    pub large: bool,
    /// Scene time per presentation second (1 for the development set).
    pub warp: f64,
    /// Region boxes given explicitly instead of the sprite's box (media pixels at frame 0).
    pub boxes: Vec<(&'static str, [f64; 4])>,
    /// Index entries for this one scene, each with extra command-line options (`--max-side`).
    pub variants: Vec<(&'static str, Vec<&'static str>)>,
}

const FPS: f64 = 30.0;

fn steady(n: usize) -> Vec<f64> {
    (0..n).map(|k| k as f64 / FPS).collect()
}

fn still_cam(w: usize, h: usize) -> Cam {
    Cam { c: Box::new(move |_| [0.0, 0.0]), zoom: Box::new(|_| 1.0), pivot: [w as f64 / 2.0, h as f64 / 2.0], roll: Box::new(|_| 0.0) }
}

/// A camera panning at `v` world units per second.
fn pan_cam(w: usize, h: usize, v: [f64; 2]) -> Cam {
    Cam { c: Box::new(move |t| [v[0] * t, v[1] * t]), zoom: Box::new(|_| 1.0), pivot: [w as f64 / 2.0, h as f64 / 2.0], roll: Box::new(|_| 0.0) }
}

fn constant(v: f64) -> F1 {
    Box::new(move |_| v)
}

fn fixed(p: [f64; 2]) -> F2 {
    Box::new(move |_| p)
}

fn moving(p: [f64; 2], v: [f64; 2]) -> F2 {
    Box::new(move |t| [p[0] + v[0] * t, p[1] + v[1] * t])
}

/// Smooth 0..1 between t0 and t1.
fn ease(t: f64, t0: f64, t1: f64) -> f64 {
    let x = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

fn no_light() -> Box<dyn Fn(f64) -> (f64, f64) + Sync> {
    Box::new(|_| (1.0, 0.0))
}

fn sprite(id: &'static str, attach: Attach, tex: Tex, half: [f64; 2], pos: F2, z: i32) -> Sprite {
    Sprite { id, attach, tex, half, pos, scale: constant(1.0), z, flicker: false, scene: 2, rot: constant(0.0) }
}

fn base_case(name: &'static str, w: usize, h: usize, n: usize, cam: Cam) -> Case {
    Case {
        name,
        w,
        h,
        times: steady(n),
        bg: Bg::Tex(tex(11, 6.0)),
        bg2: None,
        cut: None,
        cam,
        sprites: vec![],
        light: no_light(),
        noise: 0.0,
        container: Container::Webm,
        regions: vec![],
        large: false,
        warp: 1.0,
        boxes: vec![],
        variants: vec![],
    }
}

/// Every scene. Speeds are in pixels per second at 30 fps unless said otherwise.
pub fn cases() -> Vec<Case> {
    let mut v = vec![];
    let (lw, lh) = (320usize, 180usize);
    let (pw, ph) = (180usize, 320usize);

    // Camera pans; the target is attached to the world (it moves with the camera).
    let mut c = base_case("pan", lw, lh, 36, pan_cam(lw, lh, [93.0, 36.0]));
    c.sprites.push(sprite("card", Attach::World, tex(21, 3.0), [20.0, 14.0], fixed([-60.0, 10.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    let mut c = base_case("pan-portrait", pw, ph, 36, pan_cam(pw, ph, [-45.0, 120.0]));
    c.sprites.push(sprite("card", Attach::World, tex(22, 3.0), [24.0, 16.0], fixed([0.0, -40.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // Zoom in about the centre, 1.5 % per frame.
    let mut c = base_case("zoom-centre", lw, lh, 30, still_cam(lw, lh));
    c.cam.zoom = Box::new(|t| (0.015f64 * FPS * t).exp());
    c.sprites.push(sprite("card", Attach::World, tex(23, 3.0), [18.0, 12.0], fixed([50.0, -20.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // Zoom out about an off-centre pivot: the world point under (90, 60) stays still.
    let mut c = base_case("zoom-offcentre", lw, lh, 30, still_cam(lw, lh));
    c.cam.pivot = [90.0, 60.0];
    c.cam.c = Box::new(|_| [-70.0, -30.0]);
    c.cam.zoom = Box::new(|t| (-0.012f64 * FPS * t).exp() * 1.3);
    c.sprites.push(sprite("card", Attach::World, tex(24, 3.0), [16.0, 12.0], fixed([20.0, 40.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // A page scrolls under a fixed header (screen-attached, 20 px of 180).
    let mut c = base_case("scroll", lw, lh, 36, pan_cam(lw, lh, [0.0, 180.0]));
    c.sprites.push(sprite("header", Attach::Screen, tex(25, 4.0), [160.0, 10.0], fixed([160.0, 10.0]), 5));
    c.sprites.push(sprite("card", Attach::World, tex(26, 3.0), [40.0, 16.0], fixed([0.0, 10.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    let mut c = base_case("scroll-portrait", pw, ph, 36, pan_cam(pw, ph, [0.0, 240.0]));
    c.sprites.push(sprite("header", Attach::Screen, tex(27, 4.0), [90.0, 14.0], fixed([90.0, 14.0]), 5));
    c.sprites.push(sprite("card", Attach::World, tex(28, 3.0), [60.0, 20.0], fixed([0.0, 20.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // Nothing moves.
    let mut c = base_case("still", lw, lh, 24, still_cam(lw, lh));
    c.sprites.push(sprite("card", Attach::Screen, tex(29, 3.0), [20.0, 14.0], fixed([200.0, 90.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // Still camera; only the target moves.
    let mut c = base_case("target-only", lw, lh, 36, still_cam(lw, lh));
    c.sprites.push(sprite("card", Attach::Screen, tex(30, 3.0), [18.0, 14.0], moving([80.0, 100.0], [75.0, -30.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // A small object (16 x 16) moves against a panning background.
    let mut c = base_case("small-on-moving", lw, lh, 36, pan_cam(lw, lh, [-120.0, 0.0]));
    c.sprites.push(sprite("dot", Attach::World, tex(31, 2.0), [8.0, 8.0], moving([-40.0, -10.0], [-30.0, 60.0]), 1));
    c.regions = vec![("r1", "dot", "target")];
    v.push(c);

    // A target and a reference that move differently (still camera).
    let mut c = base_case("distinct-reference", lw, lh, 30, still_cam(lw, lh));
    c.sprites.push(sprite("a", Attach::Screen, tex(32, 3.0), [18.0, 14.0], moving([70.0, 60.0], [90.0, 0.0]), 1));
    c.sprites.push(sprite("b", Attach::Screen, tex(33, 3.0), [18.0, 14.0], moving([230.0, 50.0], [0.0, 45.0]), 1));
    c.regions = vec![("r1", "a", "target"), ("r2", "b", "reference")];
    v.push(c);

    // The reference is covered by a still panel for a while.
    let mut c = base_case("reference-hidden", lw, lh, 36, pan_cam(lw, lh, [60.0, 0.0]));
    c.sprites.push(sprite("a", Attach::World, tex(34, 3.0), [18.0, 14.0], fixed([-80.0, 0.0]), 1));
    c.sprites.push(sprite("b", Attach::Screen, tex(35, 3.0), [18.0, 14.0], fixed([240.0, 120.0]), 1));
    c.sprites.push(Sprite {
        id: "cover",
        attach: Attach::Screen,
        tex: tex(36, 4.0),
        half: [40.0, 30.0],
        pos: Box::new(|t| [240.0, 120.0 + 100.0 * (1.0 - ease(t, 0.3, 0.5)) + 100.0 * ease(t, 0.8, 1.0)]),
        scale: constant(1.0),
        z: 4,
        flicker: false,
        scene: 2,
        rot: constant(0.0),
    });
    c.regions = vec![("r1", "a", "target"), ("r2", "b", "reference")];
    v.push(c);

    // The reference changes its appearance every frame.
    let mut c = base_case("reference-unstable", lw, lh, 24, pan_cam(lw, lh, [60.0, 0.0]));
    c.sprites.push(sprite("a", Attach::World, tex(37, 3.0), [18.0, 14.0], fixed([-80.0, 0.0]), 1));
    let mut b = sprite("b", Attach::Screen, tex(38, 3.0), [18.0, 14.0], fixed([240.0, 120.0]), 1);
    b.flicker = true;
    c.sprites.push(b);
    c.regions = vec![("r1", "a", "target"), ("r2", "b", "reference")];
    v.push(c);

    // A still occluder covers part of a moving target.
    let mut c = base_case("occlusion-partial", lw, lh, 36, still_cam(lw, lh));
    c.sprites.push(sprite("card", Attach::Screen, tex(39, 3.0), [20.0, 16.0], moving([70.0, 90.0], [60.0, 0.0]), 1));
    c.sprites.push(sprite("post", Attach::Screen, tex(40, 4.0), [14.0, 60.0], fixed([150.0, 140.0]), 4));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // A panel slides over a still target and away again.
    let mut c = base_case("occlusion-full", lw, lh, 40, still_cam(lw, lh));
    c.sprites.push(sprite("card", Attach::Screen, tex(41, 3.0), [18.0, 14.0], fixed([160.0, 90.0]), 1));
    c.sprites.push(Sprite {
        id: "panel",
        attach: Attach::Screen,
        tex: tex(42, 4.0),
        half: [40.0, 50.0],
        pos: Box::new(|t| [-60.0 + 460.0 * ease(t, 0.1, 1.2), 90.0]),
        scale: constant(1.0),
        z: 4,
        flicker: false,
        scene: 2,
        rot: constant(0.0),
    });
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // A moving target passes behind a still panel and comes out elsewhere.
    let mut c = base_case("occlusion-full-moving", lw, lh, 40, still_cam(lw, lh));
    c.sprites.push(sprite("card", Attach::Screen, tex(43, 3.0), [14.0, 12.0], moving([40.0, 90.0], [180.0, 0.0]), 1));
    c.sprites.push(sprite("panel", Attach::Screen, tex(44, 4.0), [36.0, 40.0], fixed([150.0, 90.0]), 4));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // Flat colours: a flat card moves over a flat background.
    let mut c = base_case("textureless", lw, lh, 24, pan_cam(lw, lh, [90.0, 0.0]));
    c.bg = Bg::Tex(flat(90.0));
    c.sprites.push(sprite("card", Attach::Screen, flat(170.0), [24.0, 18.0], moving([100.0, 90.0], [60.0, 0.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // A hard cut to another scene halfway; the target exists before it only.
    let mut c = base_case("cut", lw, lh, 36, pan_cam(lw, lh, [90.0, 0.0]));
    c.bg2 = Some(tex(77, 5.0));
    c.cut = Some(18);
    let mut s = sprite("card", Attach::World, tex(45, 3.0), [20.0, 14.0], fixed([-40.0, 0.0]), 1);
    s.scene = 0;
    c.sprites.push(s);
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // A large panel slides in (40 % of the width) while a small button scales up; and each alone.
    for (name, panel, button) in [("panel-button", true, true), ("panel-only", true, false), ("button-only", false, true)] {
        let mut c = base_case(name, lw, lh, 36, still_cam(lw, lh));
        if panel {
            c.sprites.push(Sprite {
                id: "panel",
                attach: Attach::Screen,
                tex: tex(46, 4.0),
                half: [64.0, 90.0],
                pos: Box::new(|t| [320.0 + 64.0 - 128.0 * ease(t, 0.2, 0.8), 90.0]),
                scale: constant(1.0),
                z: 3,
                flicker: false,
                scene: 2,
                rot: constant(0.0),
            });
        }
        let mut b = sprite("button", Attach::Screen, tex(47, 2.0), [12.0, 12.0], fixed([60.0, 120.0]), 2);
        if button {
            b.scale = Box::new(|t| 1.0 + 0.25 * ease(t, 0.27, 0.67));
        }
        c.sprites.push(b);
        c.regions = vec![("r1", "button", "target")];
        v.push(c);
    }

    // Still pictures that dim to 60 % with an offset.
    let mut c = base_case("fade", lw, lh, 24, still_cam(lw, lh));
    c.sprites.push(sprite("card", Attach::Screen, tex(48, 3.0), [20.0, 14.0], fixed([100.0, 80.0]), 1));
    c.light = Box::new(|t| (1.0 - 0.4 * ease(t, 0.0, 0.7), 12.0 * ease(t, 0.0, 0.7)));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // Two layers at different depths: the far one (top half) moves at 0.4 of the near one.
    let mut c = base_case("parallax", lw, lh, 30, pan_cam(lw, lh, [120.0, 0.0]));
    c.bg = Bg::Parallax { far: tex(49, 6.0), near: tex(50, 5.0), split: 90.0, factor: 0.4 };
    c.sprites.push(sprite("card", Attach::World, tex(51, 3.0), [16.0, 12.0], fixed([-40.0, 40.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // The camera rolls 1 degree per frame about the centre.
    let mut c = base_case("roll", lw, lh, 24, still_cam(lw, lh));
    c.cam.roll = Box::new(|t| (1.0f64).to_radians() * FPS * t);
    v.push(c);

    // A camera moving along a tilted ground plane: the image speed grows with the row.
    let mut c = base_case("perspective", lw, lh, 24, pan_cam(lw, lh, [90.0, 0.0]));
    c.bg = Bg::Ground(tex(52, 5.0));
    v.push(c);

    // Lossy H.264 with sensor-like noise.
    let mut c = base_case("pan-h264", lw, lh, 36, pan_cam(lw, lh, [93.0, 36.0]));
    c.sprites.push(sprite("dot", Attach::World, tex(53, 2.0), [10.0, 10.0], moving([-50.0, 0.0], [45.0, -30.0]), 1));
    c.noise = 1.5;
    c.container = Container::H264(22);
    c.regions = vec![("r1", "dot", "target")];
    v.push(c);

    let mut c = base_case("zoom-h264-portrait", pw, ph, 30, still_cam(pw, ph));
    c.cam.pivot = [60.0, 200.0];
    c.cam.zoom = Box::new(|t| (0.01f64 * FPS * t).exp());
    c.sprites.push(sprite("card", Attach::World, tex(54, 3.0), [20.0, 14.0], fixed([20.0, -90.0]), 1));
    c.noise = 1.5;
    c.container = Container::H264(22);
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // Variable frame spacing (20-60 ms), a first timestamp of 1 s and one 100 ms interval; a
    // constant pan of 150 px/s.
    let mut c = base_case("vfr-offset", lw, lh, 30, pan_cam(lw, lh, [150.0, 0.0]));
    let ivs = [0.033, 0.020, 0.047, 0.060, 0.025, 0.033, 0.040, 0.100, 0.020, 0.033];
    let mut t = 1.0;
    c.times = (0..30)
        .map(|k| {
            let now = t;
            t += ivs[k % ivs.len()];
            now
        })
        .collect();
    c.sprites.push(sprite("card", Attach::Screen, tex(55, 3.0), [18.0, 14.0], moving([60.0, 50.0], [0.0, 40.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // Representative sizes for timing (left out of the test set).
    let mut c = base_case("pan-720p", 1280, 720, 20, pan_cam(1280, 720, [270.0, 90.0]));
    c.bg = Bg::Tex(tex(56, 9.0));
    c.sprites.push(sprite("dot", Attach::World, tex(57, 3.0), [20.0, 20.0], moving([-100.0, 50.0], [120.0, -60.0]), 1));
    c.regions = vec![("r1", "dot", "target")];
    c.large = true;
    v.push(c);

    let mut c = base_case("scroll-720x1280", 720, 1280, 20, pan_cam(720, 1280, [0.0, 420.0]));
    c.bg = Bg::Tex(tex(58, 9.0));
    c.sprites.push(sprite("header", Attach::Screen, tex(59, 5.0), [360.0, 40.0], fixed([360.0, 40.0]), 5));
    c.sprites.push(sprite("card", Attach::World, tex(60, 4.0), [200.0, 60.0], fixed([0.0, 100.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    c.container = Container::H264(22);
    c.noise = 1.0;
    c.large = true;
    v.push(c);
    v
}

/// The expanded set (seed 3), frozen before the review fixes were evaluated: other textures
/// (band-limited cosine sums, narrow band and broadband) and layouts, fast UI speeds, small
/// objects, fast pans, one 1080p scene measured at five working sizes, and negative controls.
/// Speeds are in pixels per pair at 30 fps.
pub fn expanded() -> Vec<Case> {
    let mut v = vec![];
    let (lw, lh) = (320usize, 180usize);
    let per_s = |px_per_pair: f64| px_per_pair * FPS;
    let dir15 = [15f64.to_radians().cos(), 15f64.to_radians().sin()];
    // Objects of 16, 32 and 48 px moving 6, 9 and 12 px per pair over a still background.
    let mut i = 0u64;
    for (texname, b) in [("", NARROW), ("-broad", BROAD)] {
        for size in [16.0, 32.0, 48.0] {
            if !texname.is_empty() && size != 32.0 {
                continue;
            }
            for speed in [6.0, 9.0, 12.0] {
                i += 1;
                let name: &'static str = Box::leak(format!("x-reg{}-v{}{texname}", size as u32, speed as u32).into_boxed_str());
                let mut c = base_case(name, lw, lh, 12, still_cam(lw, lh));
                c.bg = Bg::Tex(band(300 + i, b[0], b[1]));
                let start = [24.0 + size / 2.0, 40.0 + size / 2.0];
                c.sprites.push(sprite(
                    "obj",
                    Attach::Screen,
                    band(400 + i, b[0], b[1]),
                    [size / 2.0, size / 2.0],
                    moving(start, [per_s(speed) * dir15[0], per_s(speed) * dir15[1]]),
                    1,
                ));
                c.regions = vec![("r1", "obj", "target")];
                v.push(c);
            }
        }
    }
    // Pans of 16, 24 and 32 px per pair with a world card.
    for (texname, b) in [("", NARROW), ("-broad", BROAD)] {
        for speed in [16.0, 24.0, 32.0] {
            i += 1;
            let name: &'static str = Box::leak(format!("x-pan{}{texname}", speed as u32).into_boxed_str());
            let mut c = base_case(name, lw, lh, 8, pan_cam(lw, lh, [per_s(speed), per_s(speed) * 0.25]));
            c.bg = Bg::Tex(band(300 + i, b[0], b[1]));
            c.sprites.push(sprite("card", Attach::World, band(400 + i, b[0], b[1]), [16.0, 16.0], fixed([110.0, 0.0]), 1));
            c.regions = vec![("r1", "card", "target")];
            v.push(c);
        }
    }
    // One 1080p scene (a smooth pan of 7.2 px per pair and a 48 px object moving across it),
    // measured at five working sizes.
    let mut c = base_case("x-hd", 1920, 1080, 12, pan_cam(1920, 1080, [per_s(7.2), 0.0]));
    c.bg = Bg::Tex(band(351, 1.0 / 72.0, 1.0 / 30.0));
    c.sprites.push(sprite("obj", Attach::World, band(451, NARROW[0], NARROW[1]), [24.0, 24.0], moving([-300.0, -120.0], [0.0, per_s(7.2)]), 1));
    c.regions = vec![("r1", "obj", "target")];
    c.variants = ["1920", "1280", "960", "900", "640"].iter().map(|m| (*m, vec!["--max-side", *m])).collect();
    c.large = true;
    v.push(c);
    // A portrait object at 9 px per pair, mostly downwards; a fast portrait scroll under a header.
    let (pw, ph) = (180usize, 320usize);
    let mut c = base_case("x-portrait-reg32-v9", pw, ph, 12, still_cam(pw, ph));
    c.bg = Bg::Tex(band(352, NARROW[0], NARROW[1]));
    let d75 = [75f64.to_radians().cos(), 75f64.to_radians().sin()];
    c.sprites.push(sprite(
        "obj",
        Attach::Screen,
        band(452, NARROW[0], NARROW[1]),
        [16.0, 16.0],
        moving([50.0, 40.0], [per_s(9.0) * d75[0], per_s(9.0) * d75[1]]),
        1,
    ));
    c.regions = vec![("r1", "obj", "target")];
    v.push(c);
    let mut c = base_case("x-scroll-fast", pw, ph, 10, pan_cam(pw, ph, [0.0, per_s(24.0)]));
    c.bg = Bg::Tex(band(353, BROAD[0], BROAD[1]));
    c.sprites.push(sprite("header", Attach::Screen, band(453, NARROW[0], NARROW[1]), [90.0, 14.0], fixed([90.0, 14.0]), 5));
    c.sprites.push(sprite("card", Attach::World, band(454, NARROW[0], NARROW[1]), [50.0, 20.0], fixed([0.0, 60.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);
    // A variable interval: a 120 px/s pan with 33 ms intervals and one of 233 ms (28 px).
    let mut c = base_case("x-vfr-gap", lw, lh, 14, pan_cam(lw, lh, [120.0, 0.0]));
    c.bg = Bg::Tex(band(354, NARROW[0], NARROW[1]));
    c.times = (0..14).map(|k| k as f64 * 0.033 + if k > 6 { 0.2 } else { 0.0 }).collect();
    c.sprites.push(sprite("card", Attach::World, band(455, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([60.0, 10.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);

    // Negative controls and edge cases.
    let mut c = base_case("x-still", lw, lh, 12, still_cam(lw, lh));
    c.bg = Bg::Tex(band(360, NARROW[0], NARROW[1]));
    c.sprites.push(sprite("card", Attach::Screen, band(460, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([160.0, 90.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);
    let mut c = base_case("x-flicker-h264", lw, lh, 16, still_cam(lw, lh));
    c.bg = Bg::Tex(band(361, BROAD[0], BROAD[1]));
    c.sprites.push(sprite("card", Attach::Screen, band(461, BROAD[0], BROAD[1]), [16.0, 16.0], fixed([120.0, 80.0]), 1));
    c.light = Box::new(|t| (1.0, 15.0 * hash(77, (t * 1000.0).round() as i64, 0)));
    c.noise = 1.5;
    c.container = Container::H264(22);
    c.regions = vec![("r1", "card", "target")];
    v.push(c);
    let mut c = base_case("x-fade", lw, lh, 16, still_cam(lw, lh));
    c.bg = Bg::Tex(band(362, NARROW[0], NARROW[1]));
    c.sprites.push(sprite("card", Attach::Screen, band(462, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([200.0, 100.0]), 1));
    c.light = Box::new(|t| (1.0 - 0.5 * ease(t, 0.0, 0.5), 0.0));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);
    let mut c = base_case("x-textureless-edges", lw, lh, 12, still_cam(lw, lh));
    c.bg = Bg::Tex(flat(70.0));
    c.sprites.push(sprite("bar", Attach::Screen, flat(150.0), [140.0, 6.0], fixed([160.0, 30.0]), 1));
    c.sprites.push(sprite("card", Attach::Screen, flat(200.0), [24.0, 18.0], moving([80.0, 110.0], [per_s(4.0), 0.0]), 2));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);
    for (name, deg) in [("x-rotate2", 2.0), ("x-rotate8", 8.0)] {
        let mut c = base_case(name, lw, lh, 12, still_cam(lw, lh));
        c.bg = Bg::Tex(band(363, NARROW[0], NARROW[1]));
        let mut s = sprite("card", Attach::Screen, band(463, NARROW[0], NARROW[1]), [20.0, 20.0], fixed([160.0, 90.0]), 1);
        s.rot = Box::new(move |t| f64::to_radians(deg) * FPS * t);
        c.sprites.push(s);
        c.regions = vec![("r1", "card", "target")];
        v.push(c);
    }
    // A box that holds a moving card and as much still background beside it.
    let mut c = base_case("x-mixed-box", lw, lh, 12, still_cam(lw, lh));
    c.bg = Bg::Tex(band(364, NARROW[0], NARROW[1]));
    c.sprites.push(sprite("card", Attach::Screen, band(464, NARROW[0], NARROW[1]), [12.0, 12.0], moving([120.0, 90.0], [per_s(3.0), 0.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    c.boxes = vec![("r1", [84.0, 78.0, 48.0, 24.0])];
    v.push(c);
    // A panel covering 55 % of the width eases to rest over a still background; a still button.
    let mut c = base_case("x-panel-rest", lw, lh, 36, still_cam(lw, lh));
    c.bg = Bg::Tex(band(365, NARROW[0], NARROW[1]));
    c.sprites.push(Sprite {
        id: "panel",
        attach: Attach::Screen,
        tex: band(465, BROAD[0], BROAD[1]),
        half: [88.0, 90.0],
        pos: Box::new(|t| [320.0 + 88.0 - 176.0 * ease(t, 0.0, 1.0), 90.0]),
        scale: constant(1.0),
        z: 3,
        flicker: false,
        scene: 2,
        rot: constant(0.0),
    });
    c.sprites.push(sprite("button", Attach::Screen, band(466, NARROW[0], NARROW[1]), [12.0, 12.0], fixed([50.0, 120.0]), 2));
    c.regions = vec![("r1", "button", "target")];
    v.push(c);
    // A 2 % per frame zoom about (300, 20) with a 12x12 world card; and with a 14x14 reference.
    for (name, with_ref) in [("x-zoom-tiny", false), ("x-zoom-tiny-ref", true)] {
        let mut c = base_case(name, lw, lh, 20, still_cam(lw, lh));
        c.bg = Bg::Tex(band(366, NARROW[0], NARROW[1]));
        c.cam.pivot = [300.0, 20.0];
        c.cam.zoom = Box::new(|t| (0.02 * FPS * t).exp());
        c.sprites.push(sprite("card", Attach::World, band(467, NARROW[0], NARROW[1]), [6.0, 6.0], fixed([-100.0, 80.0]), 1));
        c.regions = vec![("r1", "card", "target")];
        if with_ref {
            c.sprites.push(sprite("ref", Attach::World, band(468, NARROW[0], NARROW[1]), [7.0, 7.0], fixed([-180.0, 120.0]), 1));
            c.regions.push(("r2", "ref", "reference"));
        }
        v.push(c);
    }
    // A genuine small zoom (0.3 % per pair about the centre) with a 40 px world card.
    let mut c = base_case("x-small-zoom", lw, lh, 24, still_cam(lw, lh));
    c.bg = Bg::Tex(band(367, BROAD[0], BROAD[1]));
    c.cam.zoom = Box::new(|t| (0.003 * FPS * t).exp());
    c.sprites.push(sprite("card", Attach::World, band(469, NARROW[0], NARROW[1]), [20.0, 20.0], fixed([50.0, 20.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);
    // A genuine local scale: a 40 px button growing 3 % per pair on a still background.
    let mut c = base_case("x-local-scale", lw, lh, 11, still_cam(lw, lh));
    c.bg = Bg::Tex(band(368, NARROW[0], NARROW[1]));
    let mut s = sprite("button", Attach::Screen, band(470, NARROW[0], NARROW[1]), [20.0, 20.0], fixed([160.0, 90.0]), 1);
    s.scale = Box::new(|t| (0.03 * FPS * t).exp());
    c.sprites.push(s);
    c.regions = vec![("r1", "button", "target")];
    v.push(c);
    // A moving target and a reference whose appearance changes every frame.
    let mut c = base_case("x-unstable-ref", lw, lh, 12, still_cam(lw, lh));
    c.bg = Bg::Tex(band(369, NARROW[0], NARROW[1]));
    c.sprites.push(sprite("a", Attach::Screen, band(471, NARROW[0], NARROW[1]), [16.0, 16.0], moving([60.0, 60.0], [per_s(4.0), 0.0]), 1));
    let mut b = sprite("b", Attach::Screen, band(472, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([250.0, 120.0]), 1);
    b.flicker = true;
    c.sprites.push(b);
    c.regions = vec![("r1", "a", "target"), ("r2", "b", "reference")];
    v.push(c);
    v
}

/// The state of a case at a frame.
struct State<'a> {
    case: &'a Case,
    t: f64,
    after_cut: bool,
    zoom: f64,
    c: [f64; 2],
    roll: f64,
    flick: u64,
}

impl<'a> State<'a> {
    fn new(case: &'a Case, k: usize) -> State<'a> {
        let t = case.times[k] * case.warp;
        State { case, t, after_cut: case.cut.is_some_and(|c| k >= c), zoom: (case.cam.zoom)(t), c: (case.cam.c)(t), roll: (case.cam.roll)(t), flick: k as u64 }
    }

    fn to_world(&self, s: [f64; 2]) -> [f64; 2] {
        let p = self.case.cam.pivot;
        let (dx, dy) = ((s[0] - p[0]) / self.zoom, (s[1] - p[1]) / self.zoom);
        let (cr, sr) = (self.roll.cos(), self.roll.sin());
        // R(-roll) * d
        [cr * dx + sr * dy + self.c[0], -sr * dx + cr * dy + self.c[1]]
    }

    fn live(&self, sp: &Sprite) -> bool {
        match sp.scene {
            0 => !self.after_cut,
            1 => self.after_cut,
            _ => true,
        }
    }

    /// The sprite's screen transform `screen = sigma * local + o` (no roll).
    fn sprite_screen(&self, sp: &Sprite) -> (f64, [f64; 2]) {
        let (sc, pos) = ((sp.scale)(self.t), (sp.pos)(self.t));
        match sp.attach {
            Attach::Screen => (sc, pos),
            Attach::World => {
                let p = self.case.cam.pivot;
                (self.zoom * sc, [self.zoom * (pos[0] - self.c[0]) + p[0], self.zoom * (pos[1] - self.c[1]) + p[1]])
            }
        }
    }

    fn sprite_local(&self, sp: &Sprite, s: [f64; 2]) -> [f64; 2] {
        let (sc, pos) = ((sp.scale)(self.t), (sp.pos)(self.t));
        let q = match sp.attach {
            Attach::Screen => s,
            Attach::World => self.to_world(s),
        };
        let d = [(q[0] - pos[0]) / sc, (q[1] - pos[1]) / sc];
        let r = (sp.rot)(self.t);
        if r == 0.0 {
            return d;
        }
        // R(-r) * d
        let (c, sn) = (r.cos(), r.sin());
        [c * d[0] + sn * d[1], -sn * d[0] + c * d[1]]
    }

    fn background(&self, s: [f64; 2]) -> f64 {
        if self.after_cut {
            if let Some(t2) = &self.case.bg2 {
                let w = self.to_world(s);
                return t2.eval(w[0], w[1]);
            }
        }
        match &self.case.bg {
            Bg::Tex(t) => {
                let w = self.to_world(s);
                t.eval(w[0], w[1])
            }
            Bg::Parallax { far, near, split, factor } => {
                let p = self.case.cam.pivot;
                if s[1] < *split {
                    far.eval((s[0] - p[0]) / self.zoom + factor * self.c[0], (s[1] - p[1]) / self.zoom + factor * self.c[1])
                } else {
                    let w = self.to_world(s);
                    near.eval(w[0], w[1])
                }
            }
            Bg::Ground(t) => {
                let k = self.ground_k(s[1]);
                t.eval((s[0] - self.case.w as f64 / 2.0) / k + self.c[0], s[1] / k * 3.0)
            }
        }
    }

    fn ground_k(&self, y: f64) -> f64 {
        0.4 + 1.2 * y / self.case.h as f64
    }

    /// The topmost sprite at screen point `s` (index), and the value there.
    fn top(&self, order: &[usize], s: [f64; 2]) -> (Option<usize>, f64) {
        for &i in order {
            let sp = &self.case.sprites[i];
            if !self.live(sp) {
                continue;
            }
            let l = self.sprite_local(sp, s);
            if l[0].abs() <= sp.half[0] && l[1].abs() <= sp.half[1] {
                let mut t = sp.tex;
                if sp.flicker {
                    t.seed = t.seed.wrapping_add(self.flick.wrapping_mul(1_000_003));
                }
                return (Some(i), t.eval(l[0], l[1]));
            }
        }
        (None, self.background(s))
    }
}

/// Draws frame `k`: full-range luma 0-255 (unrounded), and per sprite the count of 2x2 samples
/// where it is on top.
fn draw(case: &Case, k: usize) -> (Vec<f64>, Vec<u64>) {
    let st = State::new(case, k);
    let mut order: Vec<usize> = (0..case.sprites.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(case.sprites[i].z));
    let (gain, off) = (case.light)(st.t);
    let rows: Vec<(Vec<f64>, Vec<u64>)> = (0..case.h)
        .into_par_iter()
        .map(|y| {
            let mut row = vec![0f64; case.w];
            let mut seen = vec![0u64; case.sprites.len()];
            for (x, out) in row.iter_mut().enumerate() {
                let mut acc = 0.0;
                for (ox, oy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                    let (top, v) = st.top(&order, [x as f64 + ox, y as f64 + oy]);
                    if let Some(i) = top {
                        seen[i] += 1;
                    }
                    acc += v;
                }
                let mut v = acc / 4.0 * gain + off;
                if case.noise > 0.0 {
                    // Deterministic, roughly Gaussian (sum of uniforms).
                    let n: f64 = (0..4).map(|j| hash(0xA015E ^ (k as u64) << 20, (y * case.w + x) as i64, j)).sum::<f64>() * 0.5;
                    v += n * case.noise * 1.22;
                }
                *out = v.clamp(0.0, 255.0);
            }
            (row, seen)
        })
        .collect();
    let mut px = Vec::with_capacity(case.w * case.h);
    let mut seen = vec![0u64; case.sprites.len()];
    for (r, s) in rows {
        px.extend(r);
        for (a, b) in seen.iter_mut().zip(s) {
            *a += b;
        }
    }
    (px, seen)
}

/// Similarity `q = s p + t` as JSON.
fn sim(s: f64, t: [f64; 2]) -> Value {
    json!({"s": s, "t": t})
}

/// The background's screen motion from frame a to b, when it is one translation and scale.
fn bg_pair(case: &Case, a: &State, b: &State) -> (Value, &'static str) {
    if a.after_cut != b.after_cut {
        return (Value::Null, "cut");
    }
    match case.bg {
        Bg::Parallax { .. } => return (Value::Null, "parallax"),
        Bg::Ground(_) => return (Value::Null, "perspective"),
        Bg::Tex(_) => {}
    }
    if a.roll != 0.0 || b.roll != 0.0 {
        return (Value::Null, "roll");
    }
    // world = (p - pv)/z0 + c0;  p' = z1 (world - c1) + pv.
    let pv = case.cam.pivot;
    let s = b.zoom / a.zoom;
    let t = [-s * pv[0] + b.zoom * (a.c[0] - b.c[0]) + pv[0], -s * pv[1] + b.zoom * (a.c[1] - b.c[1]) + pv[1]];
    (sim(s, t), "similarity")
}

/// The largest error of `m` against `n` over a box, pixels.
fn sim_gap(m: (f64, [f64; 2]), n: (f64, [f64; 2]), bx: [f64; 4]) -> f64 {
    let mut worst: f64 = 0.0;
    for (x, y) in [(bx[0], bx[1]), (bx[0] + bx[2], bx[1]), (bx[0], bx[1] + bx[3]), (bx[0] + bx[2], bx[1] + bx[3])] {
        let a = [m.0 * x + m.1[0], m.0 * y + m.1[1]];
        let b = [n.0 * x + n.1[0], n.0 * y + n.1[1]];
        worst = worst.max(((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt());
    }
    worst
}

fn yuv_of(px: &[f64], w: usize, h: usize) -> Yuv {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    // Limited range: luma 16-235.
    let y = px.iter().map(|&v| (16.0 + v * 219.0 / 255.0).round().clamp(16.0, 235.0) as u8).collect();
    Yuv { w, h, y, u: vec![128; cw * ch], v: vec![128; cw * ch] }
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

/// Renders one case: its media and session under `root/<name>/`, its truth in
/// `root/labels/<name>.json`. Returns its index entries (one per variant).
pub fn write_case(root: &Path, case: &Case) -> Result<Vec<Value>> {
    let n = case.times.len();
    let dir = root.join(case.name);
    std::fs::create_dir_all(&dir)?;
    let mut pics = Vec::with_capacity(n);
    let mut frames = vec![];
    let states: Vec<State> = (0..n).map(|k| State::new(case, k)).collect();
    for (k, st) in states.iter().enumerate() {
        let (px, seen) = draw(case, k);
        let mut objs = serde_json::Map::new();
        for (i, sp) in case.sprites.iter().enumerate() {
            if !st.live(sp) {
                continue;
            }
            let (sigma, o) = st.sprite_screen(sp);
            let rot = (sp.rot)(st.t);
            let area = (2.0 * sp.half[0] * sigma) * (2.0 * sp.half[1] * sigma);
            // The box that holds the (possibly rotated) rectangle.
            let (c, sn) = (rot.cos().abs(), rot.sin().abs());
            let (bw, bh) = (2.0 * sigma * (c * sp.half[0] + sn * sp.half[1]), 2.0 * sigma * (sn * sp.half[0] + c * sp.half[1]));
            let bx = [o[0] - bw / 2.0, o[1] - bh / 2.0, bw, bh];
            // Area inside the picture, and visible (on top), as shares of the whole sprite.
            let ix = (bx[0] + bx[2]).min(case.w as f64) - bx[0].max(0.0);
            let iy = (bx[1] + bx[3]).min(case.h as f64) - bx[1].max(0.0);
            let in_frame = ((ix.max(0.0) * iy.max(0.0)) / (bw * bh)).min(1.0);
            let visible = seen[i] as f64 / 4.0 / area;
            let mut ob = json!({"sigma": sigma, "o": o, "box": bx, "in_frame": in_frame, "visible": visible.min(1.0), "textured": sp.tex.amp > 0.0, "flicker": sp.flicker});
            if rot != 0.0 {
                ob["rot"] = json!(rot);
            }
            objs.insert(sp.id.into(), ob);
        }
        frames.push(json!({"pos": k, "t": case.times[k], "scene_t": st.t, "after_cut": st.after_cut, "camera": {"zoom": st.zoom, "c": st.c, "pivot": case.cam.pivot, "roll": st.roll}, "objects": objs}));
        pics.push(px);
    }

    // Each region's box at frame 0: the sprite's box rounded inward, or the box given.
    let region_box = |rid: &str, sid: &str| -> [f64; 4] {
        if let Some((_, b)) = case.boxes.iter().find(|(r, _)| *r == rid) {
            return *b;
        }
        let b = &frames[0]["objects"][sid]["box"];
        let (x0, y0) = (b[0].as_f64().unwrap().ceil(), b[1].as_f64().unwrap().ceil());
        let (x1, y1) = ((b[0].as_f64().unwrap() + b[2].as_f64().unwrap()).floor(), (b[1].as_f64().unwrap() + b[3].as_f64().unwrap()).floor());
        [x0, y0, x1 - x0, y1 - y0]
    };
    // The share of a region's box that its sprite's box covers at frame 0: under 0.75 the box
    // mixes the object with what surrounds it.
    let coverage = |rid: &str| -> f64 {
        let Some((_, sid, _)) = case.regions.iter().find(|r| r.0 == rid) else { return 0.0 };
        let Some(ob) = frames[0]["objects"].get(*sid) else { return 0.0 };
        let r = region_box(rid, sid);
        let o: Vec<f64> = ob["box"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        let ix = (r[0] + r[2]).min(o[0] + o[2]) - r[0].max(o[0]);
        let iy = (r[1] + r[3]).min(o[1] + o[3]) - r[1].max(o[1]);
        (ix.max(0.0) * iy.max(0.0)) / (r[2] * r[3])
    };
    // Pairs: the true screen motion of the background and of each sprite.
    let targets: Vec<&str> = case.regions.iter().filter(|r| r.2 == "target").map(|r| r.1).collect();
    let mut pairs = vec![];
    for k in 0..n.saturating_sub(1) {
        let (a, b) = (&states[k], &states[k + 1]);
        let (g, kind) = bg_pair(case, a, b);
        let textured_bg = match &case.bg {
            Bg::Tex(t) => t.amp > 0.0,
            _ => true,
        };
        let mut objs = serde_json::Map::new();
        let mut moving_other = 0.0;
        for sp in &case.sprites {
            if !(a.live(sp) && b.live(sp)) {
                continue;
            }
            let (s0, o0) = a.sprite_screen(sp);
            let (s1, o1) = b.sprite_screen(sp);
            let s = s1 / s0;
            let (r0, r1) = ((sp.rot)(a.t), (sp.rot)(b.t));
            let fa = &frames[k]["objects"][sp.id];
            let fb = &frames[k + 1]["objects"][sp.id];
            let vis = fa["visible"].as_f64().unwrap().min(fb["visible"].as_f64().unwrap());
            let t;
            if r0 == 0.0 && r1 == 0.0 {
                t = [o1[0] - s * o0[0], o1[1] - s * o0[1]];
                objs.insert(sp.id.into(), json!({"s": s, "t": t, "visible_min": vis}));
            } else {
                // p' = s R(r1 - r0) (p - o0) + o1.
                let (c, sn) = ((r1 - r0).cos(), (r1 - r0).sin());
                let m = [[s * c, -s * sn], [s * sn, s * c]];
                t = [o1[0] - m[0][0] * o0[0] - m[0][1] * o0[1], o1[1] - m[1][0] * o0[0] - m[1][1] * o0[1]];
                objs.insert(sp.id.into(), json!({"s": s, "t": t, "a": m, "rot_deg": (r1 - r0).to_degrees(), "visible_min": vis}));
            }
            // Non-target content that moves unlike the background (share of the picture).
            if !targets.contains(&sp.id) {
                let bx: Vec<f64> = fa["box"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
                let differs = match g.as_object() {
                    Some(gm) => {
                        sim_gap((s, t), (gm["s"].as_f64().unwrap(), [gm["t"][0].as_f64().unwrap(), gm["t"][1].as_f64().unwrap()]), [bx[0], bx[1], bx[2], bx[3]])
                            > 0.5
                    }
                    None => true,
                };
                if differs {
                    moving_other += fa["visible"].as_f64().unwrap() * bx[2] * bx[3] / (case.w * case.h) as f64;
                }
            }
        }
        // What an honest estimator should do (label-side policy, fixed before evaluation).
        let global_expect = if g.is_null() || !textured_bg || moving_other >= 0.5 {
            "abstain"
        } else if moving_other >= 0.2 {
            "either"
        } else {
            "measurable"
        };
        let mut expect = serde_json::Map::new();
        expect.insert("global".into(), json!(global_expect));
        for (rid, sid, _) in &case.regions {
            let e = match objs.get(*sid) {
                None => "abstain",
                Some(o) => {
                    let sp = case.sprites.iter().find(|s| s.id == *sid).unwrap();
                    let vis = o["visible_min"].as_f64().unwrap();
                    let turn = o["rot_deg"].as_f64().unwrap_or(0.0).abs();
                    if sp.tex.amp == 0.0 || sp.flicker || vis < 0.2 || turn >= 3.0 || coverage(rid) < 0.75 {
                        "abstain"
                    } else if vis < 0.6 || turn >= 0.5 {
                        "either"
                    } else {
                        "measurable"
                    }
                }
            };
            expect.insert((*rid).into(), json!(e));
        }
        pairs.push(json!({"pos": k, "next": k + 1, "global": g, "global_kind": kind, "moving_other_share": moving_other, "objects": objs, "expect": expect}));
    }

    // Media.
    let (media, ms): (&str, Vec<i64>) = match case.container {
        Container::Webm => {
            let ms: Vec<i64> = case.times.iter().map(|t| (t * 1000.0).round() as i64).collect();
            let yuv: Vec<Yuv> = pics.iter().map(|p| yuv_of(p, case.w, case.h)).collect();
            vp9::write_webm_at(&dir.join("clip.webm"), &yuv, &ms, FPS as u32, None, None)?;
            ("clip.webm", ms)
        }
        Container::H264(qp) => {
            let mut enc = H264Writer::new(case.w, case.h, FPS, &EncodeOpts { qp, keyint: 600, screen: false, bt709: false })?;
            let mut img = Rgb::new(case.w, case.h);
            for p in &pics {
                for (i, v) in p.iter().enumerate() {
                    let g = v.round().clamp(0.0, 255.0) as u8;
                    img.data[i * 3..i * 3 + 3].copy_from_slice(&[g, g, g]);
                }
                enc.push_rgb(&img)?;
            }
            let mut t = enc.into_track()?;
            t.timescale = 90_000;
            for s in t.samples.iter_mut() {
                s.duration = 3000;
            }
            mux::write(&dir.join("clip.mp4"), &[t], &[]).with_context(|| format!("write {}", dir.display()))?;
            ("clip.mp4", (0..n).map(|k| (k as f64 * 1000.0 / FPS).round() as i64).collect())
        }
    };
    let steady = case.times.windows(2).all(|w| ((w[1] - w[0]) - 1.0 / FPS).abs() < 1e-9) && case.times[0] == 0.0;
    // Neutral region boxes: each sprite's box at the first frame, rounded inward.
    let mut regions = vec![];
    let mut cli = vec![];
    for (rid, sid, role) in &case.regions {
        let b = region_box(rid, sid);
        regions.push(json!({"id": rid, "bbox_px": b}));
        cli.push(if *role == "target" { "--target" } else { "--reference" }.to_string());
        cli.push(rid.to_string());
    }
    let mut session = if steady {
        json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": FPS as u64, "frames": n})
    } else {
        json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown"})
    };
    session["media"] = json!(media);
    session["viewport"] = json!({"width": case.w, "height": case.h});
    session["coordinates"] = json!({"origin": "top_left", "units": "px", "y": "down"});
    session["sample_phase"] = json!("after_animation_before_render");
    session["regions"] = Value::Array(regions);
    session["capture"] = json!({"source": "offscreen_render", "scope": "target_only", "permission": "not_required"});
    write(&dir.join("session.json"), (serde_json::to_string_pretty(&session)? + "\n").as_bytes())?;

    let truth = json!({
        "case": case.name,
        "size": [case.w, case.h],
        "media": media,
        "media_ms": ms,
        "conventions": {
            "space": "media pixels: origin at the top-left corner, x right, y down, pixel (i, j) covers [i, i+1) x [j, j+1)",
            "transform": "a point p of frame pos maps to s * p + t in frame next",
            "camera": "screen = zoom * R(roll) * (world - c) + pivot",
            "sprite": "screen = sigma * local + o (o is the sprite's centre, its pivot)",
            "sampling": "frame k shows the state at its presentation time t",
        },
        "regions": case.regions.iter().map(|(r, s, role)| json!({"id": r, "object": s, "role": role})).collect::<Vec<_>>(),
        "cli": cli,
        "frames": frames,
        "pairs": pairs,
    });
    write(&root.join("labels").join(format!("{}.json", case.name)), (serde_json::to_string(&truth)? + "\n").as_bytes())?;
    let entry = |name: String, extra: &[&str]| {
        let mut c: Vec<Value> = truth["cli"].as_array().unwrap().clone();
        c.extend(extra.iter().map(|x| json!(x)));
        json!({"case": name, "input": case.name, "labels": format!("labels/{}.json", case.name), "cli": c, "large": case.large, "size": [case.w, case.h], "frames": n})
    };
    if case.variants.is_empty() {
        return Ok(vec![entry(case.name.to_string(), &[])]);
    }
    Ok(case.variants.iter().map(|(suffix, extra)| entry(format!("{}@{suffix}", case.name), extra)).collect())
}

/// A panel `frac` of the picture wide (or tall, `from` "bottom") sliding in from `from` and easing
/// to rest over the first second, over the whole height (or width).
fn easing_panel(id: &'static str, tex: Tex, w: f64, h: f64, frac: f64, from: &'static str) -> Sprite {
    let (half, pos): ([f64; 2], F2) = match from {
        "right" => {
            let hw = frac * w / 2.0;
            ([hw, h / 2.0], Box::new(move |t| [w + hw - 2.0 * hw * ease(t, 0.0, 1.0), h / 2.0]))
        }
        "left" => {
            let hw = frac * w / 2.0;
            ([hw, h / 2.0], Box::new(move |t| [-hw + 2.0 * hw * ease(t, 0.0, 1.0), h / 2.0]))
        }
        _ => {
            let hh = frac * h / 2.0;
            ([w / 2.0, hh], Box::new(move |t| [w / 2.0, h + hh - 2.0 * hh * ease(t, 0.0, 1.0)]))
        }
    };
    Sprite { id, attach: Attach::Screen, tex, half, pos, scale: constant(1.0), z: 3, flicker: false, scene: 2, rot: constant(0.0) }
}

/// Regression controls (seed 4), frozen with the scoring definitions before the fixes for the
/// review of 13caf3f were evaluated (bench/motion/rm03/README.md, "Regression controls"):
/// dominant layers easing to rest beside still and growing buttons, small growing and pulsing
/// targets with occlusion, a cut, rotation and a mixed box, and pan, scroll, zoom and slow-motion
/// controls that must stay measured.
pub fn controls() -> Vec<Case> {
    let mut v = vec![];
    let (lw, lh) = (320usize, 180usize);
    let (wf, hf) = (lw as f64, lh as f64);
    let per_s = |px_per_pair: f64| px_per_pair * FPS;
    // Panels of 55 to 85 % of the width easing in from the right over a still narrow-band
    // background, beside a still 32 px button.
    let mut i = 0u64;
    for (pct, frac) in [("55", 0.55), ("66", 0.66), ("6675", 0.6675), ("75", 0.75), ("85", 0.85)] {
        i += 1;
        let name: &'static str = Box::leak(format!("y-panel{pct}").into_boxed_str());
        let mut c = base_case(name, lw, lh, 36, still_cam(lw, lh));
        c.bg = Bg::Tex(band(500 + i, NARROW[0], NARROW[1]));
        c.sprites.push(easing_panel("panel", band(600 + i, BROAD[0], BROAD[1]), wf, hf, frac, "right"));
        c.sprites.push(sprite("button", Attach::Screen, band(700 + i, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([30.0, 140.0]), 1));
        c.regions = vec![("r1", "button", "target")];
        v.push(c);
    }
    // Other directions and textures: from the left (button on the right), from the bottom
    // (75 % of the height, button at the top), and a broadband background under a narrow-band
    // panel.
    let mut c = base_case("y-panel75-left", lw, lh, 36, still_cam(lw, lh));
    c.bg = Bg::Tex(band(511, NARROW[0], NARROW[1]));
    c.sprites.push(easing_panel("panel", band(611, BROAD[0], BROAD[1]), wf, hf, 0.75, "left"));
    c.sprites.push(sprite("button", Attach::Screen, band(711, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([290.0, 40.0]), 1));
    c.regions = vec![("r1", "button", "target")];
    v.push(c);
    let mut c = base_case("y-panel75-up", lw, lh, 36, still_cam(lw, lh));
    c.bg = Bg::Tex(band(512, BROAD[0], BROAD[1]));
    c.sprites.push(easing_panel("panel", band(612, NARROW[0], NARROW[1]), wf, hf, 0.75, "bottom"));
    c.sprites.push(sprite("button", Attach::Screen, band(712, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([200.0, 20.0]), 1));
    c.regions = vec![("r1", "button", "target")];
    v.push(c);
    let mut c = base_case("y-panel75-broadbg", lw, lh, 36, still_cam(lw, lh));
    c.bg = Bg::Tex(band(513, BROAD[0], BROAD[1]));
    c.sprites.push(easing_panel("panel", band(613, NARROW[0], NARROW[1]), wf, hf, 0.75, "right"));
    c.sprites.push(sprite("button", Attach::Screen, band(713, BROAD[0], BROAD[1]), [16.0, 16.0], fixed([30.0, 140.0]), 1));
    c.regions = vec![("r1", "button", "target")];
    v.push(c);
    // A panel already covering 70 % that eases 9 px to the left (at most 0.45 px per pair), beside
    // a still button: layers that differ by less than half a pixel.
    let mut c = base_case("y-panel70-subpixel", lw, lh, 31, still_cam(lw, lh));
    c.bg = Bg::Tex(band(514, NARROW[0], NARROW[1]));
    let hw = 0.7 * wf / 2.0 + 10.0;
    c.sprites.push(Sprite {
        id: "panel",
        attach: Attach::Screen,
        tex: band(614, BROAD[0], BROAD[1]),
        half: [hw, hf / 2.0],
        pos: Box::new(move |t| [wf - 0.7 * wf + hw - 9.0 * ease(t, 0.0, 1.0), hf / 2.0]),
        scale: constant(1.0),
        z: 3,
        flicker: false,
        scene: 2,
        rot: constant(0.0),
    });
    c.sprites.push(sprite("button", Attach::Screen, band(714, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([30.0, 140.0]), 1));
    c.regions = vec![("r1", "button", "target")];
    v.push(c);
    // Genuinely scaling buttons beside a panel: 24 px growing to 1.25 beside a 66 % panel, and
    // 20 px growing to 1.3 beside a 55 % panel.
    for (name, frac, size, grow, seed) in [("y-panel66-grow24", 0.66, 24.0, 1.25f64, 15u64), ("y-panel55-grow20", 0.55, 20.0, 1.3, 16)] {
        let mut c = base_case(name, lw, lh, 30, still_cam(lw, lh));
        c.bg = Bg::Tex(band(500 + seed, NARROW[0], NARROW[1]));
        c.sprites.push(easing_panel("panel", band(600 + seed, BROAD[0], BROAD[1]), wf, hf, frac, "right"));
        let mut s = sprite("button", Attach::Screen, band(700 + seed, NARROW[0], NARROW[1]), [size / 2.0, size / 2.0], fixed([40.0, 120.0]), 1);
        let k = grow.ln() / (29.0 / FPS);
        s.scale = Box::new(move |t| (k * t).exp());
        c.sprites.push(s);
        c.regions = vec![("r1", "button", "target")];
        v.push(c);
    }
    // Small targets that change size on a still background: a 20 px button growing to 1.3 over
    // 29 pairs (still, and moving 3 px per pair), and pulses 1 -> 1.25 -> 1 at 16 to 32 px.
    for (name, moving_px) in [("y-grow20", 0.0), ("y-grow20-moving", 3.0)] {
        let mut c = base_case(name, lw, lh, 30, still_cam(lw, lh));
        c.bg = Bg::Tex(band(520, NARROW[0], NARROW[1]));
        let mut s = sprite("button", Attach::Screen, band(720, NARROW[0], NARROW[1]), [10.0, 10.0], moving([100.0, 90.0], [per_s(moving_px), 0.0]), 1);
        let k = 1.3f64.ln() / (29.0 / FPS);
        s.scale = Box::new(move |t| (k * t).exp());
        c.sprites.push(s);
        c.regions = vec![("r1", "button", "target")];
        v.push(c);
    }
    for (j, size) in [16.0, 20.0, 22.0, 24.0, 32.0].into_iter().enumerate() {
        let name: &'static str = Box::leak(format!("y-pulse{}", size as u32).into_boxed_str());
        let mut c = base_case(name, lw, lh, 30, still_cam(lw, lh));
        c.bg = Bg::Tex(band(521 + j as u64, NARROW[0], NARROW[1]));
        let mut s = sprite("button", Attach::Screen, band(721 + j as u64, NARROW[0], NARROW[1]), [size / 2.0, size / 2.0], fixed([160.0, 90.0]), 1);
        s.scale = Box::new(|t| 1.0 + 0.25 * (std::f64::consts::PI * t / (29.0 / FPS)).sin().max(0.0));
        c.sprites.push(s);
        c.regions = vec![("r1", "button", "target")];
        v.push(c);
    }
    // The growing 20 px button with a true occlusion (a bar slides over it and away), a cut after
    // which it is gone, a turn of 4 degrees per pair, and a box that holds as much background.
    let grow20 = |seed: u64| {
        let mut s = sprite("button", Attach::Screen, band(seed, NARROW[0], NARROW[1]), [10.0, 10.0], fixed([160.0, 90.0]), 1);
        let k = 1.3f64.ln() / (29.0 / FPS);
        s.scale = Box::new(move |t| (k * t).exp());
        s
    };
    let mut c = base_case("y-grow20-occluded", lw, lh, 30, still_cam(lw, lh));
    c.bg = Bg::Tex(band(530, NARROW[0], NARROW[1]));
    c.sprites.push(grow20(730));
    c.sprites.push(Sprite {
        id: "bar",
        attach: Attach::Screen,
        tex: band(630, BROAD[0], BROAD[1]),
        half: [20.0, 60.0],
        pos: Box::new(|t| [50.0 + 220.0 * ease(t, 0.1, 0.9), 90.0]),
        scale: constant(1.0),
        z: 4,
        flicker: false,
        scene: 2,
        rot: constant(0.0),
    });
    c.regions = vec![("r1", "button", "target")];
    v.push(c);
    let mut c = base_case("y-grow20-cut", lw, lh, 30, still_cam(lw, lh));
    c.bg = Bg::Tex(band(531, NARROW[0], NARROW[1]));
    c.bg2 = Some(band(631, NARROW[0], NARROW[1]));
    c.cut = Some(15);
    let mut s = grow20(731);
    s.scene = 0;
    c.sprites.push(s);
    c.regions = vec![("r1", "button", "target")];
    v.push(c);
    let mut c = base_case("y-grow20-rotate", lw, lh, 30, still_cam(lw, lh));
    c.bg = Bg::Tex(band(532, NARROW[0], NARROW[1]));
    let mut s = grow20(732);
    s.rot = Box::new(|t| f64::to_radians(4.0) * FPS * t);
    c.sprites.push(s);
    c.regions = vec![("r1", "button", "target")];
    v.push(c);
    let mut c = base_case("y-grow20-mixed", lw, lh, 30, still_cam(lw, lh));
    c.bg = Bg::Tex(band(533, NARROW[0], NARROW[1]));
    c.sprites.push(grow20(733));
    c.regions = vec![("r1", "button", "target")];
    c.boxes = vec![("r1", [150.0, 80.0, 40.0, 20.0])];
    v.push(c);
    // Controls that must stay measured: a pan with a world card and a small untargeted foreground
    // object of its own, a scroll of 6 px per pair under a header of 11 % of the height, a zoom
    // of 1 % per pair about the centre, and a pan of 0.3 px per pair.
    let mut c = base_case("y-pan-smallfg", lw, lh, 20, pan_cam(lw, lh, [per_s(5.0), per_s(1.0)]));
    c.bg = Bg::Tex(band(540, NARROW[0], NARROW[1]));
    c.sprites.push(sprite("card", Attach::World, band(640, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([-80.0, 20.0]), 1));
    c.sprites.push(sprite("bug", Attach::Screen, band(740, BROAD[0], BROAD[1]), [8.0, 8.0], moving([200.0, 40.0], [per_s(-6.0), per_s(2.0)]), 2));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);
    let mut c = base_case("y-scroll-header", lw, lh, 20, pan_cam(lw, lh, [0.0, per_s(6.0)]));
    c.bg = Bg::Tex(band(541, BROAD[0], BROAD[1]));
    c.sprites.push(sprite("header", Attach::Screen, band(641, NARROW[0], NARROW[1]), [160.0, 10.0], fixed([160.0, 10.0]), 5));
    c.sprites.push(sprite("card", Attach::World, band(741, NARROW[0], NARROW[1]), [40.0, 16.0], fixed([0.0, 30.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);
    let mut c = base_case("y-zoom", lw, lh, 20, still_cam(lw, lh));
    c.bg = Bg::Tex(band(542, BROAD[0], BROAD[1]));
    c.cam.zoom = Box::new(|t| (0.01 * FPS * t).exp());
    c.sprites.push(sprite("card", Attach::World, band(642, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([60.0, -30.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);
    let mut c = base_case("y-slow-pan", lw, lh, 20, pan_cam(lw, lh, [per_s(0.3), 0.0]));
    c.bg = Bg::Tex(band(543, NARROW[0], NARROW[1]));
    c.sprites.push(sprite("card", Attach::World, band(643, NARROW[0], NARROW[1]), [16.0, 16.0], fixed([40.0, 10.0]), 1));
    c.regions = vec![("r1", "card", "target")];
    v.push(c);
    v
}

/// The scenes of a seed: 1 is the development set; 2 is a held-out variant with every texture
/// drawn again and the scenes running 15 % faster (the same layouts, other pictures and speeds);
/// 3 is the expanded set ([`expanded`]); 4 the regression controls ([`controls`]).
pub fn cases_for(seed: u64) -> Result<Vec<Case>> {
    anyhow::ensure!((1..=4).contains(&seed), "the {SCENARIO} set has seeds 1 (development), 2 (held out), 3 (expanded) and 4 (regression controls)");
    if seed == 3 {
        return Ok(expanded());
    }
    if seed == 4 {
        return Ok(controls());
    }
    let mut v = cases();
    if seed == 2 {
        let shift = |t: &mut Tex| {
            if t.amp > 0.0 && t.spot == 0.0 {
                t.seed = t.seed.wrapping_add(1000);
            }
        };
        for c in v.iter_mut() {
            c.warp = 1.15;
            match &mut c.bg {
                Bg::Tex(t) | Bg::Ground(t) => shift(t),
                Bg::Parallax { far, near, .. } => {
                    shift(far);
                    shift(near);
                }
            }
            if let Some(t) = c.bg2.as_mut() {
                shift(t);
            }
            for sp in c.sprites.iter_mut() {
                shift(&mut sp.tex);
            }
        }
    }
    Ok(v)
}

/// Writes the cases of `seed` that `keep` selects under `root`, and `labels/index.json`.
pub fn write_some_seed(root: &Path, seed: u64, keep: impl Fn(&Case) -> bool) -> Result<Value> {
    let all = cases_for(seed)?;
    std::fs::create_dir_all(root.join("labels"))?;
    let mut index = vec![];
    for c in all.iter().filter(|c| keep(c)) {
        index.extend(write_case(root, c)?);
    }
    let v = json!({"scenario": SCENARIO, "seed": seed, "cases": index});
    write(&root.join("labels").join("index.json"), (serde_json::to_string_pretty(&v)? + "\n").as_bytes())?;
    Ok(v)
}

/// `retina gen --scenario motion-rm03`: writes the set of `seed` to `out`, a path that must not
/// exist yet. Anything at `out` (a directory, empty or not, a file, a symbolic link, even a dangling
/// one) is refused before anything is written (exit status 2), and left exactly as it was: its
/// data, mode, owner and inode. The set is generated in a fresh hidden directory beside `out`
/// (`.NAME.retina-gen-PID-K`, private to this run while it is built) and published only when
/// complete ([`publish`]), by one move of the whole directory that refuses to replace anything,
/// even something another writer creates at `out` meanwhile. Where the system or the file system
/// has no such move, nothing is published (exit status 1). On a failure only the hidden directory
/// is removed, and nothing is created or changed at `out`. A process killed outright (SIGKILL)
/// cannot remove it: the hidden directory then stays beside `out`, and is never reused or cleaned
/// up by later runs. In builds with debug assertions (the tests'), `RETINA_RM03_GEN_FAIL_AFTER=N`
/// fails the run after N cases; release builds ignore it.
pub fn generate(out: &Path, seed: u64) -> Result<Value> {
    let usage = |m: String| -> anyhow::Error { super::validate::UsageError(m).into() };
    let all = cases_for(seed).map_err(|e| usage(format!("{e:#}")))?;
    match std::fs::symlink_metadata(out) {
        Ok(m) => {
            let what = if m.file_type().is_symlink() {
                "a symbolic link"
            } else if m.is_dir() {
                "a directory"
            } else {
                "a file"
            };
            return Err(usage(format!(
                "--out {} exists ({what}): give a new path; the set is published there only when complete, never over anything",
                out.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(anyhow::anyhow!("--out {}: {e}", out.display())),
    }
    let name = out
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .ok_or_else(|| usage(format!("--out {}: give a directory name", out.display())))?;
    let parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).with_context(|| format!("--out {}", out.display()))?;
    // A fresh staging directory, created exclusively (never one that exists) and private.
    let mut k = 0u32;
    let stage = loop {
        let p = parent.join(format!(".{name}.retina-gen-{}-{k}", std::process::id()));
        match create_private_dir(&p) {
            Ok(()) => break p,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && k < 1000 => k += 1,
            Err(e) => return Err(anyhow::anyhow!("{}: {e}", p.display())),
        }
    };
    let fail_after: Option<usize> = if cfg!(debug_assertions) { std::env::var("RETINA_RM03_GEN_FAIL_AFTER").ok().and_then(|v| v.parse().ok()) } else { None };
    let built = (|| -> Result<Value> {
        std::fs::create_dir_all(stage.join("labels"))?;
        let mut index = vec![];
        for (i, c) in all.iter().enumerate() {
            if fail_after == Some(i) {
                anyhow::bail!("failure injected after {i} cases (RETINA_RM03_GEN_FAIL_AFTER)");
            }
            index.extend(write_case(&stage, c)?);
        }
        let v = json!({"scenario": SCENARIO, "seed": seed, "cases": index});
        write(&stage.join("labels").join("index.json"), (serde_json::to_string_pretty(&v)? + "\n").as_bytes())?;
        Ok(v)
    })();
    finish(&stage, out, built, "labels", rename_exclusive)
}

/// Publishes a set that `build` writes into a staging directory at `out`, with the guarantees of
/// [`generate`]: `out` must not exist (anything there is refused as a usage error and left as it
/// was), the set is built in a fresh private hidden directory beside it, and it is published only
/// when complete, by one move that never replaces anything. Used by later synthetic sets
/// (`motion-rm04`); [`generate`] itself is unchanged.
pub(crate) fn publish_new(out: &Path, build: impl FnOnce(&Path) -> Result<Value>) -> Result<Value> {
    publish_new_as(out, "retina-gen", "labels", build)
}

/// [`publish_new`] with the staging directory's tag (`.NAME.TAG-PID-K`) and the subdirectory
/// whose permissions (those of a new directory there) the published directory takes.
pub(crate) fn publish_new_as(out: &Path, tag: &str, mode_from: &'static str, build: impl FnOnce(&Path) -> Result<Value>) -> Result<Value> {
    let usage = |m: String| -> anyhow::Error { super::validate::UsageError(m).into() };
    match std::fs::symlink_metadata(out) {
        Ok(m) => {
            let what = if m.file_type().is_symlink() {
                "a symbolic link"
            } else if m.is_dir() {
                "a directory"
            } else {
                "a file"
            };
            return Err(usage(format!(
                "--out {} exists ({what}): give a new path; the set is published there only when complete, never over anything",
                out.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(anyhow::anyhow!("--out {}: {e}", out.display())),
    }
    let name = out
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .ok_or_else(|| usage(format!("--out {}: give a directory name", out.display())))?;
    let parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).with_context(|| format!("--out {}", out.display()))?;
    let mut k = 0u32;
    let stage = loop {
        let p = parent.join(format!(".{name}.{tag}-{}-{k}", std::process::id()));
        match create_private_dir(&p) {
            Ok(()) => break p,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && k < 1000 => k += 1,
            Err(e) => return Err(anyhow::anyhow!("{}: {e}", p.display())),
        }
    };
    let built = build(&stage);
    finish(&stage, out, built, mode_from, rename_exclusive)
}

/// Creates `p`, failing if anything is there; on Unix with mode 0700, so that while the set is
/// built no other user can add anything to it (the removal after a failure then touches only this
/// run's files). Elsewhere it gets the parent's default permissions.
fn create_private_dir(p: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(p)
}

/// Publishes the built set in `stage` at `out` with `rename` ([`publish`]), or, if building or
/// publishing failed, removes `stage` (this run's private staging directory) and nothing else:
/// never anything at `out`.
fn finish(stage: &Path, out: &Path, built: Result<Value>, mode_from: &str, rename: fn(&Path, &Path) -> std::io::Result<()>) -> Result<Value> {
    let published = built.and_then(|v| publish(stage, out, mode_from, rename).map(|_| v));
    if published.is_err() {
        let _ = std::fs::remove_dir_all(stage);
    }
    published
}

/// Publishes the complete directory `stage` at `to` with one call of `rename`
/// ([`rename_exclusive`]), which moves the whole directory and fails if anything is at `to`. There
/// is no other way of publishing: where the exclusive move is not available, nothing is
/// published, and nothing at `to` is created, replaced or changed. On Unix the moved directory
/// then gets, through a descriptor opened before the move (never by path, so never anything that
/// replaced it), the permissions a new directory gets there: those its `mode_from` subdirectory
/// (`labels`, or `images` for `motion query`) got.
fn publish(stage: &Path, to: &Path, mode_from: &str, rename: fn(&Path, &Path) -> std::io::Result<()>) -> Result<()> {
    #[cfg(unix)]
    let (dir, mode) = {
        use std::os::unix::fs::PermissionsExt;
        (std::fs::File::open(stage)?, std::fs::metadata(stage.join(mode_from))?.permissions().mode() & 0o7777)
    };
    rename(stage, to).map_err(|e| {
        let why = match e.kind() {
            std::io::ErrorKind::Unsupported => {
                "this system or file system cannot move a directory without the risk of replacing what is there, and the set is never published any other way; use a local file system on Linux, macOS or Windows"
            }
            std::io::ErrorKind::AlreadyExists => "something appeared there during the run",
            _ => "the move failed",
        };
        anyhow::anyhow!("--out {}: not published ({why}: {e}); nothing there was created or changed", to.display())
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = dir.set_permissions(std::fs::Permissions::from_mode(mode)) {
            eprintln!("warning: --out {}: published, but its permissions stay private (0700): {e}", to.display());
        }
    }
    Ok(())
}

/// Moves the directory `from` to `to` in one step, atomically, and only when nothing is at `to`
/// (the file system checks that as part of the move); `Unsupported` where the system or the file
/// system has no such move.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn rename_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    let (a, b) = (c_path(from)?, c_path(to)?);
    // SAFETY: two valid C strings and the current-directory descriptor.
    let r = unsafe { libc::renameat2(libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE) };
    if r == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::EINVAL) | Some(libc::ENOSYS) => Err(std::io::ErrorKind::Unsupported.into()),
        _ => Err(e),
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn rename_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    let (a, b) = (c_path(from)?, c_path(to)?);
    // SAFETY: two valid C strings.
    let r = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) };
    if r == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::EINVAL) | Some(libc::ENOTSUP) => Err(std::io::ErrorKind::Unsupported.into()),
        _ => Err(e),
    }
}

/// Windows: `MoveFileExW` with no flags. Without MOVEFILE_REPLACE_EXISTING it fails if anything is
/// at `to` (a directory is never replaced in any case), and without MOVEFILE_COPY_ALLOWED it never
/// copies: it renames within the volume, or fails.
#[cfg(windows)]
pub(crate) fn rename_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let wide = |p: &Path| -> std::io::Result<Vec<u16>> {
        use std::os::windows::ffi::OsStrExt;
        let w: Vec<u16> = p.as_os_str().encode_wide().collect();
        if w.contains(&0) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        Ok(w.into_iter().chain([0]).collect())
    };
    let (a, b) = (wide(from)?, wide(to)?);
    // SAFETY: two valid NUL-terminated UTF-16 strings that outlive the call.
    if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0) } != 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    // ERROR_NOT_SUPPORTED: a file system without this rename.
    match e.raw_os_error() {
        Some(50) => Err(std::io::ErrorKind::Unsupported.into()),
        _ => Err(e),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios", windows)))]
pub(crate) fn rename_exclusive(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Swaps the entries `a` and `b` in one step, atomically: `renameat2` with `RENAME_EXCHANGE` on
/// Linux, `renamex_np` with `RENAME_SWAP` on macOS. `Unsupported` elsewhere, or where the file
/// system has no such swap. Nothing is replaced: both entries still exist afterwards.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn rename_exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    let (x, y) = (c_path(a)?, c_path(b)?);
    // SAFETY: two valid C strings and the current-directory descriptor.
    let r = unsafe { libc::renameat2(libc::AT_FDCWD, x.as_ptr(), libc::AT_FDCWD, y.as_ptr(), libc::RENAME_EXCHANGE) };
    if r == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::EINVAL) | Some(libc::ENOSYS) => Err(std::io::ErrorKind::Unsupported.into()),
        _ => Err(e),
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn rename_exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    let (x, y) = (c_path(a)?, c_path(b)?);
    // SAFETY: two valid C strings.
    let r = unsafe { libc::renamex_np(x.as_ptr(), y.as_ptr(), libc::RENAME_SWAP) };
    if r == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::EINVAL) | Some(libc::ENOTSUP) => Err(std::io::ErrorKind::Unsupported.into()),
        _ => Err(e),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios")))]
pub(crate) fn rename_exchange(_a: &Path, _b: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios"))]
fn c_path(p: &Path) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| std::io::ErrorKind::InvalidInput.into())
}

/// Writes the development cases that `keep` selects.
pub fn write_some(root: &Path, keep: impl Fn(&Case) -> bool) -> Result<Value> {
    write_some_seed(root, 1, keep)
}

/// Writes every case of `seed`.
pub fn write_set(root: &Path, seed: u64) -> Result<Value> {
    write_some_seed(root, seed, |_| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory under the temporary directory (TMPDIR), for one test.
    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("retina-rm03-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A staged set as `generate` leaves it before publication: a private directory with a scene
    /// and `labels/index.json`, marked with `tag`.
    fn staged(d: &Path, tag: &str) -> std::path::PathBuf {
        let stage = d.join(format!(".set.stage-{tag}"));
        create_private_dir(&stage).unwrap();
        std::fs::create_dir_all(stage.join("labels")).unwrap();
        std::fs::create_dir_all(stage.join("pan")).unwrap();
        std::fs::write(stage.join("pan").join("clip.webm"), tag).unwrap();
        std::fs::write(stage.join("labels").join("index.json"), b"{}").unwrap();
        stage
    }

    /// Every entry under `p` (not following symbolic links), with its kind, contents and, on
    /// Unix, mode, owner, inode and modification time.
    fn snapshot(p: &Path) -> Vec<String> {
        let mut out = vec![];
        let mut todo = vec![p.to_path_buf()];
        while let Some(q) = todo.pop() {
            let m = std::fs::symlink_metadata(&q).unwrap();
            let what = if m.file_type().is_symlink() {
                format!("link {}", std::fs::read_link(&q).unwrap().display())
            } else if m.is_dir() {
                let mut kids: Vec<_> = std::fs::read_dir(&q).unwrap().map(|e| e.unwrap().path()).collect();
                kids.sort();
                todo.extend(kids);
                "dir".to_string()
            } else {
                format!("file {:?}", std::fs::read(&q).unwrap())
            };
            #[cfg(unix)]
            let what = {
                use std::os::unix::fs::MetadataExt;
                format!("{what} mode {:o} uid {} gid {} ino {} mtime {}.{}", m.mode(), m.uid(), m.gid(), m.ino(), m.mtime(), m.mtime_nsec())
            };
            out.push(format!("{}: {what}", q.strip_prefix(p).unwrap().display()));
        }
        out.sort();
        out
    }

    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    }

    fn built() -> Result<Value> {
        Ok(json!({"cases": []}))
    }

    /// Publication is one move of the whole staged set that refuses whatever is at the
    /// destination, including what appears there after the set was staged (a late writer): an
    /// empty private setgid directory (2750), a directory with another writer's file, a file, a
    /// symbolic link to a directory and a dangling one all keep their contents, mode, owner,
    /// inode and modification time; only the staging directory is removed, and a foreign file
    /// beside them is kept. A new path gets the whole set, with the permissions of a new
    /// directory there, and no staging is left. The staging directory is private (0700).
    #[test]
    fn publication_moves_the_whole_set_and_never_replaces_anything() {
        let d = scratch("publish");
        std::fs::write(d.join("foreign.txt"), "not ours").unwrap();
        let mut occupied = vec![];
        let empty = d.join("empty");
        std::fs::create_dir(&empty).unwrap();
        occupied.push(empty.clone());
        let theirs = d.join("theirs");
        std::fs::create_dir_all(theirs.join("labels")).unwrap();
        std::fs::write(theirs.join("labels").join("index.json"), "their set").unwrap();
        occupied.push(theirs);
        let file = d.join("file");
        std::fs::write(&file, "data").unwrap();
        occupied.push(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&empty, std::fs::Permissions::from_mode(0o2750)).unwrap();
            let link = d.join("link");
            std::os::unix::fs::symlink(&empty, &link).unwrap();
            let dangling = d.join("dangling");
            std::os::unix::fs::symlink(d.join("nowhere"), &dangling).unwrap();
            occupied.extend([link, dangling]);
        }
        for (i, to) in occupied.iter().enumerate() {
            // Staged first, then the destination is (already) taken: the late writer's case.
            let stage = staged(&d, &format!("o{i}"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(std::fs::metadata(&stage).unwrap().permissions().mode() & 0o777, 0o700);
            }
            let before = (snapshot(&d.join("foreign.txt")), snapshot(to));
            let e = finish(&stage, to, built(), "labels", rename_exclusive).unwrap_err();
            assert!(format!("{e:#}").contains("something appeared there during the run"), "{e:#}");
            assert_eq!((snapshot(&d.join("foreign.txt")), snapshot(to)), before, "{}", to.display());
            assert!(!stage.exists() && !d.join("nowhere").exists());
        }
        let out = d.join("set");
        let stage = staged(&d, "new");
        finish(&stage, &out, built(), "labels", rename_exclusive).unwrap();
        assert!(!stage.exists());
        assert_eq!(std::fs::read(out.join("pan").join("clip.webm")).unwrap(), b"new");
        assert!(out.join("labels").join("index.json").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let plain = d.join("plain");
            std::fs::create_dir(&plain).unwrap();
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode(&out), mode(&plain));
            std::fs::set_permissions(&empty, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(!names(&d).iter().any(|n| n.starts_with(".set.stage")), "{:?}", names(&d));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Where the exclusive move is not available, or fails, or the set could not be built,
    /// nothing is published and nothing is created at the destination: the staging directory is
    /// removed and everything else is kept. The unsupported case is a stand-in move that reports
    /// `Unsupported`, as `rename_exclusive` does on such a system; the failing move is the real
    /// one into a read-only directory.
    #[test]
    fn unsupported_or_failing_publication_publishes_nothing() {
        let d = scratch("unsupported");
        std::fs::write(d.join("foreign.txt"), "not ours").unwrap();
        let foreign = snapshot(&d.join("foreign.txt"));
        let out = d.join("set");
        let stage = staged(&d, "u");
        let e = finish(&stage, &out, built(), "labels", |_, _| Err(std::io::ErrorKind::Unsupported.into())).unwrap_err();
        assert!(format!("{e:#}").contains("never published any other way"), "{e:#}");
        assert!(!out.exists() && !stage.exists());
        let stage = staged(&d, "b");
        assert!(finish(&stage, &out, Err(anyhow::anyhow!("build failed")), "labels", rename_exclusive).is_err());
        assert!(!out.exists() && !stage.exists());
        #[cfg(unix)]
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let ro = d.join("ro");
            std::fs::create_dir(&ro).unwrap();
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
            let stage = staged(&d, "r");
            let e = finish(&stage, &ro.join("set"), built(), "labels", rename_exclusive).unwrap_err();
            assert!(format!("{e:#}").contains("the move failed"), "{e:#}");
            assert!(!stage.exists() && names(&ro).is_empty());
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(snapshot(&d.join("foreign.txt")), foreign);
        assert_eq!(names(&d), ["foreign.txt", "ro"][..if cfg!(unix) { 2 } else { 1 }]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Concurrent writers publishing to one new path: exactly one set is published, whole (its
    /// own marker in every file), and every other writer's staging directory is removed.
    #[test]
    fn concurrent_publishers_leave_exactly_one_whole_set() {
        let d = scratch("concurrent");
        let out = d.join("set");
        let n = 8;
        let stages: Vec<_> = (0..n).map(|i| staged(&d, &format!("w{i}"))).collect();
        let gate = std::sync::Barrier::new(n);
        let ok: Vec<bool> = std::thread::scope(|s| {
            let hs: Vec<_> = stages
                .iter()
                .map(|st| {
                    s.spawn(|| {
                        gate.wait();
                        finish(st, &out, built(), "labels", rename_exclusive).is_ok()
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(ok.iter().filter(|o| **o).count(), 1, "{ok:?}");
        let w = ok.iter().position(|o| *o).unwrap();
        assert_eq!(std::fs::read(out.join("pan").join("clip.webm")).unwrap(), format!("w{w}").as_bytes());
        assert_eq!(names(&out), ["labels", "pan"]);
        assert_eq!(names(&out.join("labels")), ["index.json"]);
        assert_eq!(names(&d), ["set"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The renderer's own check of its conventions: the luma-weighted centroid of a Gaussian spot
    /// on black, under an off-centre zoom and a pan, sits at the exported screen position (pixel
    /// (i, j) centred at (i + 0.5, j + 0.5)); its spread follows the exported scale; and each
    /// frame shows the state at its own time.
    #[test]
    fn exported_transforms_match_the_pictures() {
        let (w, h) = (96usize, 64usize);
        let mut c = base_case("check", w, h, 6, still_cam(w, h));
        c.bg = Bg::Tex(flat(0.0));
        c.cam.pivot = [30.0, 20.0];
        c.cam.c = Box::new(|t| [5.0 + 60.0 * t, -3.0]);
        c.cam.zoom = Box::new(|t| 1.2 + 1.5 * t);
        let spot = Tex { seed: 0, base: 0.0, amp: 250.0, cell: 1.0, spot: 1.5, band: [0.0, 0.0] };
        c.sprites.push(sprite("blob", Attach::World, spot, [8.0, 8.0], moving([12.0, 4.0], [-30.0, 15.0]), 1));
        for k in 0..6 {
            let (px, _) = draw(&c, k);
            let (mut sx, mut sy, mut sw) = (0.0, 0.0, 0.0);
            for y in 0..h {
                for x in 0..w {
                    let v = px[y * w + x];
                    sx += v * (x as f64 + 0.5);
                    sy += v * (y as f64 + 0.5);
                    sw += v;
                }
            }
            let (cx, cy) = (sx / sw, sy / sw);
            let mut var = 0.0;
            for y in 0..h {
                for x in 0..w {
                    var += px[y * w + x] * ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)) / 2.0;
                }
            }
            var /= sw;
            let st = State::new(&c, k);
            let (sigma, o) = st.sprite_screen(&c.sprites[0]);
            assert!((cx - o[0]).abs() < 0.02 && (cy - o[1]).abs() < 0.02, "frame {k}: centroid ({cx}, {cy}) vs exported {o:?}");
            // Pixel averaging of 2x2 samples adds 1/16 px^2 of variance per axis.
            let want = (1.5 * sigma).powi(2) + 1.0 / 16.0;
            assert!((var / want - 1.0).abs() < 0.03, "frame {k}: spread {var} vs {want}");
            // Sampling phase: not the neighbours' states.
            for j in [k.wrapping_sub(1), k + 1] {
                if j < 6 {
                    let (_, oj) = State::new(&c, j).sprite_screen(&c.sprites[0]);
                    assert!((cx - oj[0]).abs() + (cy - oj[1]).abs() > 0.5);
                }
            }
        }
        // A rotated sprite: the exported pair transform takes a local point's screen position on
        // one frame to its screen position on the next (rotation clockwise on screen, y down).
        let mut r = base_case("r", w, h, 2, still_cam(w, h));
        let mut s = sprite("card", Attach::Screen, flat(200.0), [10.0, 10.0], moving([40.0, 30.0], [30.0, 0.0]), 1);
        s.rot = Box::new(|t| (90.0 * FPS * t).to_radians());
        s.scale = Box::new(|t| 1.0 + t);
        r.sprites.push(s);
        let (a, b) = (State::new(&r, 0), State::new(&r, 1));
        let sp = &r.sprites[0];
        let local = [3.0, -2.0];
        let screen = |st: &State| {
            let (sigma, o) = st.sprite_screen(sp);
            let th = (sp.rot)(st.t);
            [o[0] + sigma * (th.cos() * local[0] - th.sin() * local[1]), o[1] + sigma * (th.sin() * local[0] + th.cos() * local[1])]
        };
        let (p0, p1) = (screen(&a), screen(&b));
        for (st, p) in [(&a, p0), (&b, p1)] {
            let l = st.sprite_local(sp, p);
            assert!((l[0] - local[0]).abs() < 1e-9 && (l[1] - local[1]).abs() < 1e-9);
        }
        // 90 degrees clockwise on screen: right becomes down.
        let l = b.sprite_local(sp, [b.sprite_screen(sp).1[0], b.sprite_screen(sp).1[1] + 1.0]);
        assert!(l[0] > 0.0 && l[1].abs() < 1e-9, "{l:?}");
        // The camera's pivot is the fixed point of a pure zoom.
        let mut z = base_case("z", w, h, 2, still_cam(w, h));
        z.cam.pivot = [30.0, 20.0];
        z.cam.zoom = Box::new(|t| 1.0 + t);
        let (a, b) = (State::new(&z, 0), State::new(&z, 1));
        let (g, _) = bg_pair(&z, &a, &b);
        let (s, t) = (g["s"].as_f64().unwrap(), [g["t"][0].as_f64().unwrap(), g["t"][1].as_f64().unwrap()]);
        assert!((s * 30.0 + t[0] - 30.0).abs() < 1e-9 && (s * 20.0 + t[1] - 20.0).abs() < 1e-9);
    }
}
