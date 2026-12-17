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
    Tex { seed, base: 128.0, amp: 90.0, cell, spot: 0.0 }
}

fn flat(v: f64) -> Tex {
    Tex { seed: 0, base: v, amp: 0.0, cell: 1.0, spot: 0.0 }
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
    Sprite { id, attach, tex, half, pos, scale: constant(1.0), z, flicker: false, scene: 2 }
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
        [(q[0] - pos[0]) / sc, (q[1] - pos[1]) / sc]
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
/// `root/labels/<name>.json`. Returns the index entry.
pub fn write_case(root: &Path, case: &Case) -> Result<Value> {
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
            let (bw, bh) = (2.0 * sp.half[0] * sigma, 2.0 * sp.half[1] * sigma);
            let bx = [o[0] - bw / 2.0, o[1] - bh / 2.0, bw, bh];
            // Area inside the picture, and visible (on top), as shares of the whole sprite.
            let ix = (bx[0] + bx[2]).min(case.w as f64) - bx[0].max(0.0);
            let iy = (bx[1] + bx[3]).min(case.h as f64) - bx[1].max(0.0);
            let in_frame = (ix.max(0.0) * iy.max(0.0)) / (bw * bh);
            let visible = seen[i] as f64 / 4.0 / (bw * bh);
            objs.insert(sp.id.into(), json!({"sigma": sigma, "o": o, "box": bx, "in_frame": in_frame, "visible": visible.min(1.0), "textured": sp.tex.amp > 0.0, "flicker": sp.flicker}));
        }
        frames.push(json!({"pos": k, "t": case.times[k], "scene_t": st.t, "after_cut": st.after_cut, "camera": {"zoom": st.zoom, "c": st.c, "pivot": case.cam.pivot, "roll": st.roll}, "objects": objs}));
        pics.push(px);
    }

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
            let t = [o1[0] - s * o0[0], o1[1] - s * o0[1]];
            let fa = &frames[k]["objects"][sp.id];
            let fb = &frames[k + 1]["objects"][sp.id];
            let vis = fa["visible"].as_f64().unwrap().min(fb["visible"].as_f64().unwrap());
            objs.insert(sp.id.into(), json!({"s": s, "t": t, "visible_min": vis}));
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
                    if sp.tex.amp == 0.0 || sp.flicker || vis < 0.2 {
                        "abstain"
                    } else if vis < 0.6 {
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
        let b = &frames[0]["objects"][*sid]["box"];
        let (x0, y0) = (b[0].as_f64().unwrap().ceil(), b[1].as_f64().unwrap().ceil());
        let (x1, y1) = ((b[0].as_f64().unwrap() + b[2].as_f64().unwrap()).floor(), (b[1].as_f64().unwrap() + b[3].as_f64().unwrap()).floor());
        regions.push(json!({"id": rid, "bbox_px": [x0, y0, x1 - x0, y1 - y0]}));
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
    Ok(
        json!({"case": case.name, "input": case.name, "labels": format!("labels/{}.json", case.name), "cli": truth["cli"], "large": case.large, "size": [case.w, case.h], "frames": n}),
    )
}

/// The scenes of a seed: 1 is the development set; 2 is a held-out variant with every texture
/// drawn again and the scenes running 15 % faster (the same layouts, other pictures and speeds).
pub fn cases_for(seed: u64) -> Result<Vec<Case>> {
    anyhow::ensure!(seed == 1 || seed == 2, "the {SCENARIO} set has seeds 1 (development) and 2 (held out)");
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
        index.push(write_case(root, c)?);
    }
    let v = json!({"scenario": SCENARIO, "seed": seed, "cases": index});
    write(&root.join("labels").join("index.json"), (serde_json::to_string_pretty(&v)? + "\n").as_bytes())?;
    Ok(v)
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
        let spot = Tex { seed: 0, base: 0.0, amp: 250.0, cell: 1.0, spot: 1.5 };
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
