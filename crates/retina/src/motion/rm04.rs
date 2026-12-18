//! Synthetic controls for RM-04 (`retina gen --scenario motion-rm04 --seed 1`): a fixed-step 2-D
//! compositor that draws each scene, and, separately, the truth of what it drew. Nothing is
//! recorded from a real application, and the scenes are test controls, not demonstrations.
//!
//! Conventions (the same as RM-03's renderer):
//!
//! - **Screen space** is media pixels: origin at the top-left corner, x right, y down; pixel
//!   `(i, j)` covers `[i, i+1) x [j, j+1)` and averages 2x2 samples at `i + 0.25` and `i + 0.75`.
//! - A **layer** is a textured rectangle `|u| <= hx, |v| <= hy` in local units, placed by its
//!   centre and a uniform scale: `screen = scale * local + centre`. A world layer's centre moves
//!   with the camera (`centre = pos - cam`); a screen layer's does not. Layers are composited in
//!   `z` order with their opacity: `out = alpha * layer + (1 - alpha) * below`.
//! - A **shot** is a background, a camera and layers. A frame shows a weighted mix of shots: one
//!   shot, a hard cut from one to the next, or a dissolve (linear weights).
//! - Frame `k` shows the state at its presentation time `t_k`, after animation and before
//!   rendering. Faults that belong to one sample (a missing layer, a flash) are given per frame.
//!
//! What a scene's session gets: its pictures and timestamps, a `motion/0.1` manifest with neutral
//! region boxes (`r1`, `r2`: each layer's box at the first frame, rounded inward), optionally the
//! object each region shows (`target`, the trace's object name, never an expected event), and for
//! some scenes a trace of what the engine did (`events.jsonl`) with anchors. The truth goes to
//! `labels/<case>.json` and `labels/index.json`, which no session references and no command reads.

use super::rm03::Tex;
use crate::gen::repeats as vp9;
use crate::media::frame::Yuv;
use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{json, Value};
use std::path::Path;

pub const SCENARIO: &str = "motion-rm04";

type FP = Box<dyn Fn(usize, f64) -> [f64; 2] + Sync + Send>;
type FS = Box<dyn Fn(usize, f64) -> f64 + Sync + Send>;
type FB = Box<dyn Fn(usize) -> bool + Sync + Send>;

/// A textured rectangle.
pub struct Layer {
    pub id: &'static str,
    pub tex: Tex,
    /// From this frame on, another texture (a content change, such as a new title).
    pub tex2: Option<(usize, Tex)>,
    /// Instead of the texture: a title, a flat dark panel with bright glyph columns laid out from
    /// a seed, short (the middle third of the panel's height and more) or tall (to 3 units from
    /// its top and bottom edges); from a frame on, another layout.
    pub glyphs: Option<(Glyphs, Option<(usize, Glyphs)>)>,
    pub half: [f64; 2],
    /// Centre at (frame, time): screen pixels, or world pixels for a world layer.
    pub pos: FP,
    pub scale: FS,
    pub alpha: FS,
    /// Luma added to the layer's own pixels (a flash of this layer only).
    pub flash: FS,
    /// Whether the layer is drawn at this frame (a missing or removed layer is not).
    pub shown: FB,
    pub world: bool,
    pub z: i32,
}

/// A title's glyph layout: its seed and whether its columns are tall.
#[derive(Clone, Copy)]
pub struct Glyphs {
    pub seed: u64,
    pub tall: bool,
}

pub struct Shot {
    pub bg: Tex,
    /// Camera offset at (frame, time): world point (0, 0) is at screen `-cam`.
    pub cam: FP,
    pub layers: Vec<Layer>,
}

/// A region the session declares: its id, the shot and layer it shows, its role on the command
/// line, and the trace object it shows (declared in the manifest, or not).
pub struct Reg {
    pub id: &'static str,
    pub shot: usize,
    pub layer: &'static str,
    pub role: &'static str,
    pub target: Option<&'static str>,
}

/// The trace a session carries: rows of `events.jsonl`, the animation catalog, and anchors
/// (`[engine_f, uncertainty_s]`, placed at that frame's presentation time).
#[derive(Default)]
pub struct TraceSpec {
    pub rows: Vec<Value>,
    pub animations: Vec<&'static str>,
    pub anchors: Vec<(usize, f64)>,
}

pub struct Case {
    pub name: &'static str,
    /// The false-alarm category (bench/motion/rm04/README.md): what the scene tempts a detector
    /// to report, or `positive` when it holds a discontinuity.
    pub category: &'static str,
    pub w: usize,
    pub h: usize,
    /// Nominal rate of the WebM header.
    pub fps: f64,
    /// Presentation times, seconds.
    pub times: Vec<f64>,
    pub shots: Vec<Shot>,
    /// Shot weights at frame k.
    pub mix: Box<dyn Fn(usize) -> Vec<(usize, f64)> + Sync + Send>,
    /// Picture gain and offset at frame k (a global fade or flash).
    pub light: Box<dyn Fn(usize, f64) -> (f64, f64) + Sync + Send>,
    pub regions: Vec<Reg>,
    pub trace: Option<TraceSpec>,
    /// Truth: events (as defined in the README), release responses and trace claims.
    pub events: Vec<Value>,
    pub releases: Vec<Value>,
    pub claims: Vec<Value>,
    /// From a frame on, a rectangle `[x0, y0, x1, y1]` (media pixels, even) whose chroma is set to
    /// `[u, v]`: a change of colour only, the luma unchanged.
    pub chroma: Option<(usize, [usize; 4], [u8; 2])>,
    /// Pixel noise: a deterministic, roughly Gaussian luma perturbation of this standard
    /// deviation added to every pixel of every frame (0: none).
    pub noise: f64,
}

/// Seed parameters: the development set (1) and a held-out variant (2) with every texture drawn
/// again, a different sub-pixel start and speeds 10 % higher. Event frames are the same. Seed 3
/// is a separate development set of review regression controls (its own scenes and truth).
#[derive(Clone, Copy)]
struct P {
    tex_off: u64,
    dx: f64,
    speed: f64,
}

const W: usize = 320;
const H: usize = 180;

fn tx(p: P, seed: u64, base: f64, amp: f64, cell: f64) -> Tex {
    Tex { seed: seed + p.tex_off, base, amp, cell, spot: 0.0, band: [0.0, 0.0] }
}
fn bg_tex(p: P, seed: u64) -> Tex {
    tx(p, seed, 110.0, 55.0, 5.0)
}
fn obj_tex(p: P, seed: u64) -> Tex {
    tx(p, seed, 150.0, 90.0, 4.0)
}

fn steady(n: usize, fps: f64) -> Vec<f64> {
    (0..n).map(|k| k as f64 / fps).collect()
}

fn smooth(u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

fn still_cam() -> FP {
    Box::new(|_, _| [0.0, 0.0])
}

fn layer(id: &'static str, tex: Tex, half: [f64; 2], pos: FP) -> Layer {
    Layer {
        id,
        tex,
        tex2: None,
        glyphs: None,
        half,
        pos,
        scale: Box::new(|_, _| 1.0),
        alpha: Box::new(|_, _| 1.0),
        flash: Box::new(|_, _| 0.0),
        shown: Box::new(|_| true),
        world: false,
        z: 1,
    }
}

fn at(p: [f64; 2]) -> FP {
    Box::new(move |_, _| p)
}

/// Moving at `v` pixels per second from `p` (at time 0).
fn mover(p: [f64; 2], v: [f64; 2]) -> FP {
    Box::new(move |_, t| [p[0] + v[0] * t, p[1] + v[1] * t])
}

fn one_shot(bg: Tex, layers: Vec<Layer>) -> Vec<Shot> {
    vec![Shot { bg, cam: still_cam(), layers }]
}

fn reg(id: &'static str, layer: &'static str) -> Reg {
    Reg { id, shot: 0, layer, role: "target", target: None }
}

fn base(name: &'static str, category: &'static str, shots: Vec<Shot>, regions: Vec<Reg>) -> Case {
    Case {
        name,
        category,
        w: W,
        h: H,
        fps: 30.0,
        times: steady(48, 30.0),
        shots,
        mix: Box::new(|_| vec![(0, 1.0)]),
        light: Box::new(|_, _| (1.0, 0.0)),
        regions,
        trace: None,
        events: vec![],
        releases: vec![],
        claims: vec![],
        chroma: None,
        noise: 0.0,
    }
}

fn ev(class: &str, region: Option<&str>, first: usize, end: usize) -> Value {
    json!({"class": class, "scope": if region.is_some() { "region" } else { "global" }, "region": region, "first": first, "end": end})
}

/// A global gain ramp from 1 to `to` between frames `a` and `b`.
fn fade(a: usize, b: usize, to: f64) -> Box<dyn Fn(usize, f64) -> (f64, f64) + Sync + Send> {
    Box::new(move |k, _| {
        let u = ((k as f64 - a as f64) / (b - a) as f64).clamp(0.0, 1.0);
        (1.0 + (to - 1.0) * u, 0.0)
    })
}

/// Every scene of a seed.
pub fn cases_for(seed: u64) -> Result<Vec<Case>> {
    anyhow::ensure!((1..=3).contains(&seed), "the {SCENARIO} set has seeds 1 (development), 2 (held out) and 3 (review regression controls, development)");
    if seed == 3 {
        return Ok(review_controls(P { tex_off: 9000, dx: 0.21, speed: 1.0 }));
    }
    let p = if seed == 1 { P { tex_off: 0, dx: 0.0, speed: 1.0 } } else { P { tex_off: 5000, dx: 0.37, speed: 1.1 } };
    let mut v = vec![];
    v.extend(clean_and_distractors(p));
    v.extend(positives(p));
    v.extend(transitions(p));
    v.extend(timing(p));
    v.extend(traces(p));
    v.extend(releases(p));
    Ok(v)
}

/// Clean scenes and scenes that tempt a detector without holding a discontinuity.
fn clean_and_distractors(p: P) -> Vec<Case> {
    let (dx, sp) = (p.dx, p.speed);
    let mut v = vec![];
    v.push(base(
        "clean-still",
        "clean",
        one_shot(bg_tex(p, 11), vec![layer("card", obj_tex(p, 12), [20.0, 20.0], at([160.0 + dx, 90.0]))]),
        vec![reg("r1", "card")],
    ));
    v.push(base(
        "clean-ease",
        "clean",
        one_shot(bg_tex(p, 13), vec![layer("card", obj_tex(p, 14), [20.0, 20.0], Box::new(move |_, t| [70.0 + dx + 180.0 * smooth((t - 0.2) / 1.2), 90.0]))]),
        vec![reg("r1", "card")],
    ));
    // The camera pans 3 px per frame; the card belongs to the world.
    let mut card = layer("card", obj_tex(p, 16), [20.0, 20.0], at([150.0 + dx, 90.0]));
    card.world = true;
    let mut c = base(
        "clean-pan",
        "camera",
        vec![Shot { bg: bg_tex(p, 15), cam: Box::new(move |_, t| [90.0 * sp * t, 0.0]), layers: vec![card] }],
        vec![reg("r1", "card")],
    );
    c.name = "camera-pan";
    v.push(c);
    v.push(base(
        "title-still",
        "still_title",
        one_shot(bg_tex(p, 17), vec![layer("title", obj_tex(p, 18), [60.0, 14.0], at([160.0 + dx, 50.0]))]),
        vec![reg("r1", "title")],
    ));
    let mut c = base(
        "fade-global",
        "fade",
        one_shot(bg_tex(p, 19), vec![layer("card", obj_tex(p, 20), [20.0, 20.0], mover([80.0 + dx, 90.0], [60.0 * sp, 0.0]))]),
        vec![reg("r1", "card")],
    );
    c.light = fade(12, 36, 0.5);
    v.push(c);
    // Moves, holds still for 16 frames, moves again.
    v.push(base(
        "hold-planned",
        "hold",
        one_shot(
            bg_tex(p, 21),
            vec![layer(
                "card",
                obj_tex(p, 22),
                [20.0, 20.0],
                Box::new(move |k, _| {
                    let k = k as f64;
                    let x = if k <= 16.0 {
                        60.0 + 3.75 * k
                    } else if k <= 32.0 {
                        120.0
                    } else {
                        120.0 + 3.75 * (k - 32.0)
                    };
                    [x + dx, 90.0]
                }),
            )],
        ),
        vec![reg("r1", "card")],
    ));
    // Ease-out-back: overshoots about 10 % and settles.
    v.push(base(
        "overshoot",
        "overshoot",
        one_shot(
            bg_tex(p, 23),
            vec![layer(
                "card",
                obj_tex(p, 24),
                [20.0, 20.0],
                Box::new(move |_, t| {
                    let u = ((t - 0.1) / 0.8).clamp(0.0, 1.0);
                    let (c1, c3) = (1.70158, 2.70158);
                    let e = 1.0 + c3 * (u - 1.0).powi(3) + c1 * (u - 1.0).powi(2);
                    [60.0 + dx + 140.0 * e, 90.0]
                }),
            )],
        ),
        vec![reg("r1", "card")],
    ));
    v.push(base(
        "reversal-smooth",
        "reversal",
        one_shot(
            bg_tex(p, 25),
            vec![layer("card", obj_tex(p, 26), [20.0, 20.0], Box::new(move |_, t| [160.0 + dx + 70.0 * (std::f64::consts::TAU * t * sp / 1.2).sin(), 90.0]))],
        ),
        vec![reg("r1", "card")],
    ));
    // An interrupted reversal: right 4 px per frame until frame 20, the same place at frame 21
    // (one sample of pause), then left.
    v.push(base(
        "reversal-pause",
        "reversal",
        one_shot(
            bg_tex(p, 27),
            vec![layer(
                "card",
                obj_tex(p, 28),
                [20.0, 20.0],
                Box::new(move |k, _| {
                    let k = k as f64;
                    [80.0 + dx + 4.0 * k.min(20.0) - 4.0 * (k - 21.0).max(0.0), 90.0]
                }),
            )],
        ),
        vec![reg("r1", "card")],
    ));
    // A ball dropped from rest, bouncing on a floor (restitution 0.75), drifting right.
    v.push(base(
        "bounce",
        "reversal",
        one_shot(
            bg_tex(p, 29),
            vec![layer(
                "ball",
                obj_tex(p, 30),
                [18.0, 18.0],
                Box::new(move |_, t| {
                    let (g, floor, top, e) = (900.0 * sp * sp, 140.0, 40.0, 0.75);
                    // Fall from rest, then bounces.
                    let mut t0 = 0.0;
                    let mut v0: f64 = 0.0;
                    let mut y0 = top;
                    let mut y = top;
                    for _ in 0..12 {
                        // Time to reach the floor from y0 with speed v0 (down positive).
                        let d = floor - y0;
                        let tf = (-v0 + (v0 * v0 + 2.0 * g * d).sqrt()) / g;
                        if t <= t0 + tf {
                            let s = t - t0;
                            y = y0 + v0 * s + 0.5 * g * s * s;
                            break;
                        }
                        let vin = v0 + g * tf;
                        t0 += tf;
                        v0 = -e * vin;
                        y0 = floor;
                        y = floor;
                    }
                    [140.0 + dx + 30.0 * t, y]
                }),
            )],
        ),
        vec![reg("r1", "ball")],
    ));
    // A bar slides over the top 40 % of a still card.
    let mut bar = layer("bar", obj_tex(p, 33), [25.0, 12.0], Box::new(move |_, t| [40.0 + 180.0 * sp * t, 84.0]));
    bar.z = 2;
    let mut c = base(
        "occlusion-partial",
        "occlusion",
        one_shot(bg_tex(p, 31), vec![layer("card", obj_tex(p, 32), [20.0, 20.0], at([160.0 + dx, 100.0])), bar]),
        vec![reg("r1", "card")],
    );
    occlusion_truth(&mut c, "r1");
    v.push(c);
    // A panel larger than the card slides over it and away.
    let mut panel = layer("panel", obj_tex(p, 36), [35.0, 35.0], Box::new(move |_, t| [10.0 + 240.0 * t, 90.0]));
    panel.z = 2;
    let mut c = base(
        "occlusion-full",
        "occlusion",
        one_shot(bg_tex(p, 34), vec![layer("card", obj_tex(p, 35), [20.0, 20.0], at([160.0 + dx, 90.0])), panel]),
        vec![reg("r1", "card")],
    );
    occlusion_truth(&mut c, "r1");
    v.push(c);
    // A panel appears over the card at frame 20 and goes at frame 28 (it covers more than the card).
    let mut panel = layer("panel", obj_tex(p, 39), [35.0, 35.0], at([162.0, 92.0]));
    panel.z = 2;
    panel.shown = Box::new(|k| (20..28).contains(&k));
    let mut c = base(
        "occlusion-pop",
        "occlusion",
        one_shot(bg_tex(p, 37), vec![layer("card", obj_tex(p, 38), [20.0, 20.0], at([160.0 + dx, 90.0])), panel]),
        vec![reg("r1", "card")],
    );
    occlusion_truth(&mut c, "r1");
    v.push(c);
    // Overlay kept during a global fade.
    let mut c = base(
        "overlay-fade-ok",
        "fade",
        one_shot(bg_tex(p, 40), vec![layer("card", obj_tex(p, 41), [20.0, 20.0], mover([70.0 + dx, 90.0], [90.0 * sp, 0.0]))]),
        vec![reg("r1", "card")],
    );
    c.light = fade(12, 36, 0.5);
    v.push(c);
    // A smooth growth from 1 to 1.3.
    let mut card = layer("card", obj_tex(p, 43), [24.0, 24.0], at([160.0 + dx, 90.0]));
    card.scale = Box::new(|_, t| 1.0 + 0.3 * smooth((t - 0.3) / 0.6));
    v.push(base("scale-smooth", "smooth_scale", one_shot(bg_tex(p, 42), vec![card]), vec![reg("r1", "card")]));
    // Two layers moving together (a card and its label).
    let card_x = move |t: f64| 160.0 + dx + 60.0 * (std::f64::consts::TAU * t * sp / 1.0).sin();
    v.push(base(
        "layer-sync",
        "layer_sync",
        one_shot(
            bg_tex(p, 44),
            vec![
                layer("card", obj_tex(p, 45), [20.0, 20.0], Box::new(move |_, t| [card_x(t), 70.0])),
                layer("label", obj_tex(p, 46), [30.0, 10.0], Box::new(move |_, t| [card_x(t), 120.0])),
            ],
        ),
        vec![reg("r1", "card"), reg("r2", "label")],
    ));
    // A panel covering 60 % of the width slides in while the target moves down.
    let mut panel = layer("panel", obj_tex(p, 48), [96.0, 90.0], Box::new(move |_, t| [416.0 - 192.0 * smooth(t / 1.0), 90.0]));
    panel.z = 0;
    v.push(base(
        "competing-panel",
        "composition",
        one_shot(bg_tex(p, 47), vec![layer("card", obj_tex(p, 49), [20.0, 20.0], mover([60.0 + dx, 50.0], [0.0, 60.0 * sp])), panel]),
        vec![reg("r1", "card")],
    ));
    // Hidden at frame 16, it comes back elsewhere at frame 30, where an identical card is already
    // in view: the identity of what returns is not observable.
    let tex = obj_tex(p, 51);
    let mut a = layer("card", tex, [20.0, 20.0], Box::new(move |k, _| if k < 30 { [100.0 + dx, 60.0] } else { [170.0 + dx, 100.0] }));
    a.shown = Box::new(|k| !(16..30).contains(&k));
    let twin = layer("twin", tex, [20.0, 20.0], at([250.0, 130.0]));
    let mut c = base("competing-twin", "identity", one_shot(bg_tex(p, 50), vec![a, twin]), vec![reg("r1", "card")]);
    c.events.push(ev("disappearance", Some("r1"), 16, 30));
    let mut e = ev("reappearance", Some("r1"), 30, 31);
    e["abstain"] = json!(true);
    e["why"] = json!("an identical card is in view: the identity of what returns is not observable");
    c.events.push(e);
    v.push(c);
    v
}

/// Occlusion truth from the drawn visibility: filled in by `write_case` (frames where the
/// region's layer is less than 75 % visible).
fn occlusion_truth(c: &mut Case, region: &'static str) {
    c.events.push(json!({"class": "occlusion", "scope": "region", "region": region, "from_visibility": true}));
}

/// Scenes with one discontinuity each.
fn positives(p: P) -> Vec<Case> {
    let (dx, sp) = (p.dx, p.speed);
    let mut v = vec![];
    // A title whose content changes at frame 24.
    let mut title = layer("title", obj_tex(p, 61), [60.0, 14.0], at([160.0 + dx, 50.0]));
    title.tex2 = Some((24, obj_tex(p, 62)));
    let mut c = base("title-change", "positive", one_shot(bg_tex(p, 60), vec![title]), vec![reg("r1", "title")]);
    c.events.push(ev("content_change", Some("r1"), 24, 25));
    v.push(c);
    // An interrupted reversal that restarts 28 px further back.
    let mut c = base(
        "reversal-jump",
        "positive",
        one_shot(
            bg_tex(p, 63),
            vec![layer(
                "card",
                obj_tex(p, 64),
                [20.0, 20.0],
                Box::new(move |k, _| {
                    let k = k as f64;
                    let x = if k <= 20.0 { 80.0 + 4.0 * k } else { 160.0 - 28.0 - 4.0 * (k - 21.0) };
                    [x + dx, 90.0]
                }),
            )],
        ),
        vec![reg("r1", "card")],
    );
    c.events.push(ev("position_jump", Some("r1"), 21, 22));
    v.push(c);
    // Missing layers: one frame, two frames, one frame during a global fade.
    for (name, miss, fadeit) in [("gap-1f", 24..25, false), ("gap-2f", 24..26, false), ("gap-1f-fade", 24..25, true)] {
        let m = miss.clone();
        let mut card = layer("card", obj_tex(p, 66), [20.0, 20.0], mover([70.0 + dx, 90.0], [90.0 * sp, 0.0]));
        card.shown = Box::new(move |k| !m.contains(&k));
        let mut c = base(name, "positive", one_shot(bg_tex(p, 65), vec![card]), vec![reg("r1", "card")]);
        if fadeit {
            c.light = fade(12, 36, 0.5);
        }
        c.events.push(ev("transient_gap", Some("r1"), miss.start, miss.end));
        v.push(c);
    }
    let mut card = layer("card", obj_tex(p, 68), [20.0, 20.0], mover([80.0 + dx, 90.0], [60.0 * sp, 0.0]));
    card.shown = Box::new(|k| k < 30);
    let mut c = base("disappear", "positive", one_shot(bg_tex(p, 67), vec![card]), vec![reg("r1", "card")]);
    c.events.push(ev("disappearance", Some("r1"), 30, 48));
    v.push(c);
    let mut card = layer("card", obj_tex(p, 70), [20.0, 20.0], at([160.0 + dx, 90.0]));
    card.shown = Box::new(|k| !(16..30).contains(&k));
    let mut c = base("disappear-reappear", "positive", one_shot(bg_tex(p, 69), vec![card]), vec![reg("r1", "card")]);
    c.events.push(ev("disappearance", Some("r1"), 16, 30));
    c.events.push(ev("reappearance", Some("r1"), 30, 31));
    v.push(c);
    let mut card = layer("card", obj_tex(p, 72), [20.0, 20.0], Box::new(move |k, _| if k < 30 { [110.0 + dx, 90.0] } else { [210.0 + dx, 90.0] }));
    card.shown = Box::new(|k| !(16..30).contains(&k));
    let mut c = base("reappear-elsewhere", "positive", one_shot(bg_tex(p, 71), vec![card]), vec![reg("r1", "card")]);
    c.events.push(ev("disappearance", Some("r1"), 16, 30));
    c.events.push(ev("reappearance", Some("r1"), 30, 31));
    v.push(c);
    // Flashes of the card alone, brighter (one frame) and darker (two frames).
    for (name, amount, frames, dir) in [("flash-region-bright", 70.0, 24..25, "brighter"), ("flash-region-dark", -70.0, 24..26, "darker")] {
        let fr = frames.clone();
        let mut card = layer("card", obj_tex(p, 74), [20.0, 20.0], mover([80.0 + dx, 90.0], [60.0 * sp, 0.0]));
        card.flash = Box::new(move |k, _| if fr.contains(&k) { amount } else { 0.0 });
        let mut c = base(name, "positive", one_shot(bg_tex(p, 73), vec![card]), vec![reg("r1", "card")]);
        let mut e = ev("flash", Some("r1"), frames.start, frames.end);
        e["direction"] = json!(dir);
        c.events.push(e);
        v.push(c);
    }
    // Flashes of the whole picture: no object is at fault.
    for (name, light, dir) in [("flash-global-bright", (1.0, 60.0), "brighter"), ("flash-global-dark", (0.45, 0.0), "darker")] {
        let mut c = base(
            name,
            "positive",
            one_shot(bg_tex(p, 75), vec![layer("card", obj_tex(p, 76), [20.0, 20.0], mover([80.0 + dx, 90.0], [60.0 * sp, 0.0]))]),
            vec![reg("r1", "card")],
        );
        c.light = Box::new(move |k, _| if k == 24 { light } else { (1.0, 0.0) });
        let mut e = ev("flash", None, 24, 25);
        e["direction"] = json!(dir);
        c.events.push(e);
        v.push(c);
    }
    // A position jump of 30 px in steady motion.
    let mut c = base(
        "pos-jump",
        "positive",
        one_shot(
            bg_tex(p, 77),
            vec![layer("card", obj_tex(p, 78), [20.0, 20.0], Box::new(move |k, t| [70.0 + dx + 90.0 * sp * t + if k >= 24 { 30.0 } else { 0.0 }, 90.0]))],
        ),
        vec![reg("r1", "card")],
    );
    c.events.push(ev("position_jump", Some("r1"), 24, 25));
    v.push(c);
    // A scale step from 1 to 1.3: alone, under a global fade (dimming), and while the layer fades.
    for (name, how) in [("scale-step", 0), ("scale-step-dim", 1), ("scale-step-fade", 2)] {
        let mut card = layer("card", obj_tex(p, 80), [24.0, 24.0], at([160.0 + dx, 90.0]));
        card.scale = Box::new(|k, _| if k >= 24 { 1.3 } else { 1.0 });
        if how == 2 {
            card.alpha = Box::new(|k, _| 1.0 - 0.4 * ((k as f64 - 12.0) / 24.0).clamp(0.0, 1.0));
        }
        let mut c = base(name, "positive", one_shot(bg_tex(p, 79), vec![card]), vec![reg("r1", "card")]);
        if how == 1 {
            c.light = fade(12, 36, 0.55);
        }
        c.events.push(ev("scale_jump", Some("r1"), 24, 25));
        v.push(c);
    }
    // A label that follows its card two frames late, at 30 and at 60 frames per second.
    for (name, fps) in [("layer-delay", 30.0), ("layer-delay-60", 60.0)] {
        let card_x = move |t: f64| 160.0 + dx + 60.0 * (std::f64::consts::TAU * t * sp / 1.0).sin();
        let lag = 2.0 / fps;
        let mut c = base(
            name,
            "positive",
            one_shot(
                bg_tex(p, 81),
                vec![
                    layer("card", obj_tex(p, 82), [20.0, 20.0], Box::new(move |_, t| [card_x(t), 70.0])),
                    layer("label", obj_tex(p, 83), [30.0, 10.0], Box::new(move |_, t| [card_x(t - lag), 120.0])),
                ],
            ),
            vec![reg("r1", "card"), reg("r2", "label")],
        );
        if fps == 60.0 {
            c.fps = 60.0;
            c.times = steady(96, 60.0);
        }
        c.events.push(json!({"class": "layer_lag", "scope": "region", "region": "r2", "leader": "r1", "follower": "r2", "lag_frames": 2}));
        v.push(c);
    }
    // At 60 frames per second: a clean ease and a jump.
    let mut c = base(
        "rate60-clean",
        "clean",
        one_shot(bg_tex(p, 84), vec![layer("card", obj_tex(p, 85), [20.0, 20.0], Box::new(move |_, t| [70.0 + dx + 180.0 * smooth((t - 0.2) / 1.2), 90.0]))]),
        vec![reg("r1", "card")],
    );
    c.fps = 60.0;
    c.times = steady(96, 60.0);
    v.push(c);
    let mut c = base(
        "rate60-jump",
        "positive",
        one_shot(
            bg_tex(p, 86),
            vec![layer("card", obj_tex(p, 87), [20.0, 20.0], Box::new(move |k, t| [70.0 + dx + 90.0 * sp * t + if k >= 48 { 30.0 } else { 0.0 }, 90.0]))],
        ),
        vec![reg("r1", "card")],
    );
    c.fps = 60.0;
    c.times = steady(96, 60.0);
    c.events.push(ev("position_jump", Some("r1"), 48, 49));
    v.push(c);
    // Under a pan of 3 px per frame: the world card jumps 24 px (the card's fault), or the whole
    // picture jumps 30 px (the camera's or the capture's: no object is at fault).
    let mut card = layer("card", obj_tex(p, 89), [20.0, 20.0], Box::new(move |k, _| [150.0 + dx + if k >= 24 { 24.0 } else { 0.0 }, 90.0]));
    card.world = true;
    let mut c = base(
        "camera-pan-jump",
        "positive",
        vec![Shot { bg: bg_tex(p, 88), cam: Box::new(move |_, t| [90.0 * sp * t, 0.0]), layers: vec![card] }],
        vec![reg("r1", "card")],
    );
    c.events.push(ev("position_jump", Some("r1"), 24, 25));
    v.push(c);
    let mut card = layer("card", obj_tex(p, 91), [20.0, 20.0], at([150.0 + dx, 90.0]));
    card.world = true;
    let mut c = base(
        "camera-jump",
        "positive",
        vec![Shot { bg: bg_tex(p, 90), cam: Box::new(move |k, t| [90.0 * sp * t + if k >= 24 { 30.0 } else { 0.0 }, 0.0]), layers: vec![card] }],
        vec![reg("r1", "card")],
    );
    c.events.push(ev("position_jump", None, 24, 25));
    v.push(c);
    v
}

/// Cuts and dissolves.
fn transitions(p: P) -> Vec<Case> {
    let (dx, sp) = (p.dx, p.speed);
    let mut v = vec![];
    // A hard cut at frame 24 to another scene; then an identical card 60 px away after a cut.
    for (name, same) in [("cut-hard", false), ("cut-same-layout", true)] {
        let tex = obj_tex(p, 101);
        let a = Shot { bg: bg_tex(p, 100), cam: still_cam(), layers: vec![layer("card", tex, [20.0, 20.0], mover([80.0 + dx, 90.0], [90.0 * sp, 0.0]))] };
        let other = if same { tex } else { obj_tex(p, 103) };
        let b =
            Shot { bg: bg_tex(p, 102), cam: still_cam(), layers: vec![layer("card", other, [20.0, 20.0], mover([140.0 + 60.0 + dx, 90.0], [90.0 * sp, 0.0]))] };
        let mut c = base(name, "hard_cut", vec![a, b], vec![reg("r1", "card")]);
        c.mix = Box::new(|k| vec![(if k < 24 { 0 } else { 1 }, 1.0)]);
        c.events.push(ev("cut", None, 24, 25));
        v.push(c);
    }
    // A dissolve over frames 18 to 30 from a scene with a card (still, or moving) to one without.
    for (name, speed) in [("dissolve", 0.0), ("dissolve-moving", 60.0 * sp)] {
        let a =
            Shot { bg: bg_tex(p, 104), cam: still_cam(), layers: vec![layer("card", obj_tex(p, 105), [20.0, 20.0], mover([120.0 + dx, 90.0], [speed, 0.0]))] };
        let b = Shot { bg: bg_tex(p, 106), cam: still_cam(), layers: vec![] };
        let mut c = base(name, "dissolve", vec![a, b], vec![reg("r1", "card")]);
        c.mix = Box::new(|k| {
            let a = ((k as f64 - 17.0) / 13.0).clamp(0.0, 1.0);
            if a <= 0.0 {
                vec![(0, 1.0)]
            } else if a >= 1.0 {
                vec![(1, 1.0)]
            } else {
                vec![(0, 1.0 - a), (1, a)]
            }
        });
        c.events.push(ev("dissolve", None, 18, 30));
        v.push(c);
    }
    v
}

/// Irregular timing and missing frames.
fn timing(p: P) -> Vec<Case> {
    let (dx, sp) = (p.dx, p.speed);
    let mut v = vec![];
    let cycle = [0.020, 0.033, 0.045, 0.027, 0.040];
    let mut times = vec![0.0];
    for k in 1..48 {
        times.push(times[k - 1] + cycle[k % 5]);
    }
    for (name, jump) in [("vfr-smooth", false), ("vfr-jump", true)] {
        let mut c = base(
            name,
            if jump { "positive" } else { "timing" },
            one_shot(
                bg_tex(p, 110),
                vec![layer(
                    "card",
                    obj_tex(p, 111),
                    [20.0, 20.0],
                    Box::new(move |k, t| [60.0 + dx + 90.0 * sp * t + if jump && k >= 24 { 30.0 } else { 0.0 }, 90.0]),
                )],
            ),
            vec![reg("r1", "card")],
        );
        c.times = times.clone();
        if jump {
            c.events.push(ev("position_jump", Some("r1"), 24, 25));
        }
        v.push(c);
    }
    // Frames 20 to 23 of a steady 30 fps clip are missing: a timing gap, not a jump.
    let mut c = base(
        "timing-gap",
        "timing",
        one_shot(bg_tex(p, 112), vec![layer("card", obj_tex(p, 113), [20.0, 20.0], mover([60.0 + dx, 90.0], [90.0 * sp, 0.0]))]),
        vec![reg("r1", "card")],
    );
    c.times = (0..52).filter(|k| !(20..24).contains(k)).map(|k| k as f64 / 30.0).collect();
    c.events.push(ev("timing_gap", None, 20, 21));
    v.push(c);
    v
}

fn row(f: usize, ev: &str) -> Value {
    json!({"f": f, "t": crate::motion::r9(f as f64 / 30.0), "ev": ev})
}

fn anim(f: usize, start: bool, id: &str, run: i64, target: &str, dur: f64) -> Value {
    let mut r = row(f, if start { "anim_start" } else { "anim_end" });
    r["id"] = json!(id);
    r["run"] = json!(run);
    if start {
        r["target"] = json!(target);
        r["dur"] = json!(dur);
        r["ease"] = json!("linear");
    }
    r
}

fn end(f: usize, id: &str, run: i64, interrupted: bool) -> Value {
    let mut r = anim(f, false, id, run, "", 0.0);
    r["interrupted"] = json!(interrupted);
    r
}

fn gesture(f: usize, ev: &str, pointer: i64, target: &str) -> Value {
    let mut r = row(f, ev);
    r["pointer"] = json!(pointer);
    if !target.is_empty() {
        r["target"] = json!(target);
    }
    r
}

/// Scenes with a trace: association of what the pixels show with animation runs, and claims of
/// the trace checked against the pixels.
fn traces(p: P) -> Vec<Case> {
    let dx = p.dx;
    let mut v = vec![];
    let jump_x = move |k: usize| {
        let k = k as f64;
        let x = if k <= 4.0 {
            80.0
        } else if k <= 20.0 {
            80.0 + 4.0 * (k - 4.0)
        } else {
            144.0 - 28.0 - 4.0 * (k - 21.0).min(17.0)
        };
        x + dx
    };
    let jump_rows = || {
        vec![
            anim(4, true, "card.move", 1, "card", 0.8),
            end(20, "card.move", 1, true),
            anim(20, true, "card.back", 2, "card", 0.6),
            end(38, "card.back", 2, false),
        ]
    };
    for (name, anchors) in
        [("trace-jump-aligned", vec![(0, 0.002), (47, 0.002)]), ("trace-jump-unaligned", vec![]), ("trace-jump-offset-only", vec![(0, 0.002)])]
    {
        let mut c = base(
            name,
            "positive",
            one_shot(bg_tex(p, 120), vec![layer("card", obj_tex(p, 121), [20.0, 20.0], Box::new(move |k, _| [jump_x(k), 90.0]))]),
            vec![],
        );
        c.regions = vec![Reg { id: "r1", shot: 0, layer: "card", role: "target", target: Some("card") }];
        c.trace = Some(TraceSpec { rows: jump_rows(), animations: vec!["card.move", "card.back"], anchors: anchors.clone() });
        let mut e = ev("position_jump", Some("r1"), 21, 22);
        e["association"] = if anchors.len() >= 2 {
            json!({"expect": "run", "required": ["card.back#2"], "allowed": ["card.back#2", "card.move#1"]})
        } else {
            json!({"expect": "none", "why": "engine time is not aligned to the media"})
        };
        c.events.push(e);
        v.push(c);
    }
    // Two overlapping runs of one animation on the card: a jump inside both cannot be given to one.
    let mut c = base(
        "trace-overlap",
        "positive",
        one_shot(
            bg_tex(p, 122),
            vec![layer("card", obj_tex(p, 123), [20.0, 20.0], Box::new(move |k, t| [70.0 + dx + 90.0 * t + if k >= 24 { 30.0 } else { 0.0 }, 90.0]))],
        ),
        vec![],
    );
    c.regions = vec![Reg { id: "r1", shot: 0, layer: "card", role: "target", target: Some("card") }];
    c.trace = Some(TraceSpec {
        rows: vec![
            anim(8, true, "card.pulse", 1, "card", 0.8),
            anim(16, true, "card.pulse", 2, "card", 0.8),
            end(32, "card.pulse", 1, false),
            end(40, "card.pulse", 2, false),
        ],
        animations: vec!["card.pulse"],
        anchors: vec![(0, 0.002), (47, 0.002)],
    });
    let mut e = ev("position_jump", Some("r1"), 24, 25);
    e["association"] = json!({"expect": "ambiguous", "allowed": ["card.pulse#1", "card.pulse#2"]});
    c.events.push(e);
    v.push(c);
    // A declared motion of the card over frames 8 to 26: shown (live), not shown (frozen), or
    // the card removed at frame 12.
    for (name, how) in [("trace-live", 0), ("trace-frozen", 1), ("trace-removed", 2)] {
        let mut card = layer(
            "card",
            obj_tex(p, 125),
            [20.0, 20.0],
            Box::new(move |k, _| {
                let k = k as f64;
                let x = if how == 1 { 80.0 } else { 80.0 + 4.0 * (k - 8.0).clamp(0.0, 18.0) };
                [x + dx, 90.0]
            }),
        );
        if how == 2 {
            card.shown = Box::new(|k| k < 12);
        }
        let mut c = base(name, if how == 2 { "positive" } else { "trace" }, one_shot(bg_tex(p, 124), vec![card]), vec![]);
        c.regions = vec![Reg { id: "r1", shot: 0, layer: "card", role: "target", target: Some("card") }];
        c.trace = Some(TraceSpec {
            rows: vec![anim(8, true, "card.move", 1, "card", 0.6), end(26, "card.move", 1, false)],
            animations: vec!["card.move"],
            anchors: vec![(0, 0.002), (47, 0.002)],
        });
        let status = ["visible", "not_visible", "unknown"][how];
        c.claims.push(
            json!({"region": "r1", "run": "card.move#1", "status": status, "declared_s": 0.6, "visible_s": if how == 0 { json!(0.6) } else { Value::Null }}),
        );
        if how == 2 {
            c.events.push(ev("disappearance", Some("r1"), 12, 48));
        }
        v.push(c);
    }
    v
}

/// The button's scale: pressed from frame 10 (to 0.85 by frame 14), released at frame 20, back to
/// 1 by frame 27 (`ret`: 0 normal, 1 never returns, 2 pauses on the way back).
fn button_scale(k: usize, ret: u8, press: usize, release: usize) -> f64 {
    let k = k as f64;
    let (p, r) = (press as f64, release as f64);
    let down = 1.0 - 0.15 * smooth((k - p) / 4.0);
    if k <= r {
        return down;
    }
    match ret {
        1 => 0.85,
        2 => {
            if k <= r + 4.0 {
                0.85 + 0.07 * smooth((k - r) / 4.0)
            } else if k <= r + 8.0 {
                0.92
            } else {
                0.92 + 0.08 * smooth((k - r - 8.0) / 4.0)
            }
        }
        _ => 0.85 + 0.15 * smooth((k - r) / 7.0),
    }
}

/// Press, release and response of a control, with traces that support, omit or confuse it.
fn releases(p: P) -> Vec<Case> {
    let dx = p.dx;
    let mut v = vec![];
    let anchors = vec![(0, 0.002), (47, 0.002)];
    let press_rows = |kind: &str, target: &str| {
        vec![
            gesture(10, "down", 0, target),
            {
                let mut r = row(11, "consume");
                r["pointer"] = json!(0);
                r["target"] = json!(target);
                r
            },
            gesture(20, kind, 0, ""),
        ]
    };
    struct R {
        name: &'static str,
        ret: u8,
        kind: &'static str,
        target: &'static str,
        removed: bool,
        two_owners: bool,
        second: bool,
        trace: bool,
        anchors: bool,
        status: &'static str,
        first: Option<usize>,
        settle: Option<usize>,
    }
    let rs = [
        R {
            name: "release-return",
            ret: 0,
            kind: "up",
            target: "button",
            removed: false,
            two_owners: false,
            second: false,
            trace: true,
            anchors: true,
            status: "returned",
            first: Some(21),
            settle: Some(27),
        },
        R {
            name: "release-second-touch",
            ret: 0,
            kind: "up",
            target: "button",
            removed: false,
            two_owners: false,
            second: true,
            trace: true,
            anchors: true,
            status: "returned",
            first: Some(21),
            settle: Some(27),
        },
        R {
            name: "release-persist",
            ret: 1,
            kind: "up",
            target: "button",
            removed: false,
            two_owners: false,
            second: false,
            trace: true,
            anchors: true,
            status: "no_return",
            first: None,
            settle: None,
        },
        R {
            name: "release-cancel",
            ret: 0,
            kind: "cancel",
            target: "button",
            removed: false,
            two_owners: false,
            second: false,
            trace: true,
            anchors: true,
            status: "returned",
            first: Some(21),
            settle: Some(27),
        },
        R {
            name: "release-removed",
            ret: 0,
            kind: "up",
            target: "button",
            removed: true,
            two_owners: false,
            second: false,
            trace: true,
            anchors: true,
            status: "not_visible",
            first: None,
            settle: None,
        },
        R {
            name: "release-wrong-target",
            ret: 0,
            kind: "up",
            target: "slider",
            removed: false,
            two_owners: false,
            second: false,
            trace: true,
            anchors: true,
            status: "no_region",
            first: None,
            settle: None,
        },
        R {
            name: "release-ambiguous-owner",
            ret: 0,
            kind: "up",
            target: "button",
            removed: false,
            two_owners: true,
            second: false,
            trace: true,
            anchors: true,
            status: "ambiguous_owner",
            first: None,
            settle: None,
        },
        R {
            name: "release-missing-trace",
            ret: 0,
            kind: "up",
            target: "button",
            removed: false,
            two_owners: false,
            second: false,
            trace: false,
            anchors: true,
            status: "no_trace",
            first: None,
            settle: None,
        },
        R {
            name: "release-pause",
            ret: 2,
            kind: "up",
            target: "button",
            removed: false,
            two_owners: false,
            second: false,
            trace: true,
            anchors: true,
            status: "returned",
            first: Some(21),
            settle: Some(32),
        },
        R {
            name: "release-unaligned",
            ret: 0,
            kind: "up",
            target: "button",
            removed: false,
            two_owners: false,
            second: false,
            trace: true,
            anchors: false,
            status: "unaligned",
            first: None,
            settle: None,
        },
    ];
    for r in rs {
        let ret = r.ret;
        let mut button = layer("button", obj_tex(p, 131), [24.0, 24.0], at([180.0 + dx, 90.0]));
        button.scale = Box::new(move |k, _| button_scale(k, ret, 10, 20));
        if r.removed {
            button.shown = Box::new(|k| k <= 20);
        }
        let mut layers = vec![button];
        let mut regions = vec![Reg { id: "r1", shot: 0, layer: "button", role: "target", target: Some("button") }];
        let mut rows = press_rows(r.kind, r.target);
        if r.second {
            let mut b2 = layer("button2", obj_tex(p, 132), [20.0, 20.0], at([70.0 + dx, 90.0]));
            b2.scale = Box::new(|k, _| button_scale(k, 0, 22, 30));
            layers.push(b2);
            regions.push(Reg { id: "r2", shot: 0, layer: "button2", role: "target", target: Some("button2") });
            rows.push(gesture(22, "down", 1, "button2"));
            rows.push(gesture(30, "up", 1, ""));
        }
        if r.two_owners {
            let label = layer("label", obj_tex(p, 133), [30.0, 10.0], at([180.0 + dx, 140.0]));
            layers.push(label);
            regions.push(Reg { id: "r2", shot: 0, layer: "label", role: "target", target: Some("button") });
        }
        let mut c = base(r.name, "release", one_shot(bg_tex(p, 130), layers), regions);
        if r.trace {
            rows.sort_by_key(|x| x["f"].as_u64().unwrap());
            c.trace = Some(TraceSpec { rows, animations: vec![], anchors: if r.anchors { anchors.clone() } else { vec![] } });
        }
        // A row is keyed by the region the gesture's target names and the gesture's pointer, as
        // far as the session shows them: without a trace there is no pointer, and a target that
        // no region (or two) declares names no region.
        let region = if matches!(r.status, "no_region" | "ambiguous_owner") { Value::Null } else { json!("r1") };
        let pointer = if r.trace { json!(0) } else { Value::Null };
        c.releases.push(
            json!({"region": region, "pointer": pointer, "status": r.status, "release_kind": r.kind, "release_frame": 20, "first_return": r.first, "settle": r.settle}),
        );
        if r.second {
            c.releases
                .push(json!({"region": "r2", "pointer": 1, "status": "returned", "release_kind": "up", "release_frame": 30, "first_return": 31, "settle": 37}));
        }
        if r.removed {
            c.events.push(ev("disappearance", Some("r1"), 21, 48));
        }
        v.push(c);
    }
    v
}

/// The value of layer `l` at screen point `s` and frame `k`, or None outside it.
/// An object sample row of the trace: its box in media pixels (or null) and its visibility.
fn obj_row(f: usize, obj: &str, bbox: Option<[f64; 4]>, vis: Option<bool>) -> Value {
    let mut r = row(f, "obj");
    r["obj"] = json!(obj);
    r["bbox_px"] = bbox.map_or(Value::Null, |b| json!([crate::motion::r9(b[0]), crate::motion::r9(b[1]), b[2], b[3]]));
    if let Some(v) = vis {
        r["vis"] = json!(v);
    }
    r
}

/// Seed 3: controls for the findings of the RM-04 review (identity with rivals anywhere in the
/// picture, scale steps between search scales, title changes, long blends, brightness and colour
/// steps, release responses, typed run ids, placement beyond the anchors, declared boxes and
/// curves, a late jump in a window with nonzero, irregular timestamps). Development only.
fn review_controls(p: P) -> Vec<Case> {
    let dx = p.dx;
    let mut v = vec![];

    // ---- identity: an identical card near (within four sides) or far (beyond), at 320x180 ----
    for (name, twin_at, back_at) in [
        ("twin-near-inplace", [200.0, 90.0], [100.0, 90.0]),
        ("twin-far-inplace", [270.0, 145.0], [60.0, 40.0]),
        ("twin-far-elsewhere", [270.0, 145.0], [150.0, 60.0]),
    ] {
        let tex = obj_tex(p, 201);
        let first = if name == "twin-near-inplace" { [100.0, 90.0] } else { [60.0, 40.0] };
        let mut a = layer("card", tex, [20.0, 20.0], Box::new(move |k, _| if k < 28 { [first[0] + dx, first[1]] } else { [back_at[0] + dx, back_at[1]] }));
        a.shown = Box::new(|k| !(14..28).contains(&k));
        let twin = layer("twin", tex, [20.0, 20.0], at(twin_at));
        let mut c = base(name, "identity", one_shot(bg_tex(p, 200), vec![a, twin]), vec![reg("r1", "card")]);
        c.events.push(ev("disappearance", Some("r1"), 14, 28));
        let mut e = ev("reappearance", Some("r1"), 28, 29);
        e["abstain"] = json!(true);
        e["why"] = json!("an identical card is in view: the identity of what returns is not observable");
        c.events.push(e);
        v.push(c);
    }
    // A visually different card in view: the return is the region's own.
    let mut a = layer("card", obj_tex(p, 203), [20.0, 20.0], Box::new(move |k, _| if k < 28 { [60.0 + dx, 40.0] } else { [150.0 + dx, 60.0] }));
    a.shown = Box::new(|k| !(14..28).contains(&k));
    let other = layer("other", obj_tex(p, 204), [20.0, 20.0], at([250.0, 130.0]));
    let mut c = base("rival-distinct", "positive", one_shot(bg_tex(p, 202), vec![a, other]), vec![reg("r1", "card")]);
    c.events.push(ev("disappearance", Some("r1"), 14, 28));
    c.events.push(ev("reappearance", Some("r1"), 28, 29));
    v.push(c);
    // An identical card arrives while the card is gone (frame 20, far away); the card returns in
    // place at 28: what returns may be the newcomer.
    let tex = obj_tex(p, 270);
    let mut a = layer("card", tex, [20.0, 20.0], at([60.0 + dx, 40.0]));
    a.shown = Box::new(|k| !(14..28).contains(&k));
    let mut twin = layer("twin", tex, [20.0, 20.0], at([270.0, 145.0]));
    twin.shown = Box::new(|k| k >= 20);
    let mut c = base("twin-arrives", "identity", one_shot(bg_tex(p, 271), vec![a, twin]), vec![reg("r1", "card")]);
    c.events.push(ev("disappearance", Some("r1"), 14, 28));
    let mut e = ev("reappearance", Some("r1"), 28, 29);
    e["abstain"] = json!(true);
    e["why"] = json!("an identical card arrived while the card was gone: the identity of what returns is not observable");
    c.events.push(e);
    v.push(c);
    // A card missing one frame in four for 1,200 frames (300 one-frame gaps): longer than any
    // fixed number of scans a run could make.
    let mut card = layer("card", obj_tex(p, 273), [20.0, 20.0], at([160.0 + dx, 90.0]));
    card.shown = Box::new(|k| k % 4 != 1);
    let mut c = base("blink-long", "positive", one_shot(bg_tex(p, 272), vec![card]), vec![reg("r1", "card")]);
    c.times = steady(1200, 30.0);
    for k in (1..1200).step_by(4) {
        c.events.push(ev("transient_gap", Some("r1"), k, k + 1));
    }
    v.push(c);
    // 1280x720: a 320x120 card hidden for 10 frames returns 400 px away; an identical card far
    // away (at two sub-pixel phases of the search grid), or none.
    for (name, twin) in [("twin-720", Some(1000.0)), ("twin-720-shift7", Some(1007.0)), ("unique-720", None)] {
        let tex = obj_tex(p, 206);
        let mut a = layer("card", tex, [160.0, 60.0], Box::new(move |k, _| if k < 25 { [328.0 + dx, 300.0] } else { [728.0 + dx, 300.0] }));
        a.shown = Box::new(|k| !(15..25).contains(&k));
        let mut layers = vec![a];
        if let Some(x) = twin {
            layers.push(layer("twin", tex, [160.0, 60.0], at([x, 600.0])));
        }
        let mut c = base(name, if twin.is_some() { "identity" } else { "positive" }, one_shot(bg_tex(p, 205), layers), vec![reg("r1", "card")]);
        (c.w, c.h) = (1280, 720);
        c.events.push(ev("disappearance", Some("r1"), 15, 25));
        let mut e = ev("reappearance", Some("r1"), 25, 26);
        if twin.is_some() {
            e["abstain"] = json!(true);
            e["why"] = json!("an identical card is in view: the identity of what returns is not observable");
        }
        c.events.push(e);
        v.push(c);
    }

    // ---- a scale step between the search's scales, without and under a fade ----
    for (name, fade_too) in [("scale-135", false), ("scale-135-fade", true)] {
        let mut card = layer("card", obj_tex(p, 208), [28.0, 22.0], Box::new(move |k, _| [70.0 + dx + 1.5 * k as f64, 62.0]));
        card.scale = Box::new(|k, _| if k >= 13 { 1.35 } else { 1.0 });
        let mut c = base(name, "positive", one_shot(bg_tex(p, 207), vec![card]), vec![reg("r1", "card")]);
        if fade_too {
            c.light = fade(6, 30, 0.55);
        }
        c.events.push(ev("scale_jump", Some("r1"), 13, 14));
        v.push(c);
    }

    // ---- a title whose glyph layout changes on its panel (a content change, not a removal) ----
    // The new layout's tall glyphs reach near the panel's edges: the edge contrast against the
    // texture just inside the box drops, though the panel stays.
    for (name, at_frame, seeds) in [("title-swap", 30, (211, 212)), ("title-swap-early", 12, (213, 214))] {
        let mut t = layer("title", obj_tex(p, 210), [75.0, 15.0], at([175.0 + dx, 40.0]));
        t.glyphs = Some((Glyphs { seed: seeds.0 + p.tex_off, tall: false }, Some((at_frame, Glyphs { seed: seeds.1 + p.tex_off, tall: true }))));
        let mut c = base(name, "positive", one_shot(tx(p, 209, 105.0, 30.0, 12.0), vec![t]), vec![reg("r1", "title")]);
        c.events.push(ev("content_change", Some("r1"), at_frame, at_frame + 1));
        v.push(c);
    }
    // And the same title removed: a disappearance.
    let mut t = layer("title", obj_tex(p, 210), [75.0, 15.0], at([175.0 + dx, 40.0]));
    t.glyphs = Some((Glyphs { seed: 215 + p.tex_off, tall: false }, None));
    t.shown = Box::new(|k| k < 30);
    let mut c = base("title-removed", "positive", one_shot(tx(p, 209, 105.0, 30.0, 12.0), vec![t]), vec![reg("r1", "title")]);
    c.events.push(ev("disappearance", Some("r1"), 30, 48));
    v.push(c);

    // ---- a 3-second dissolve (frames 20 to 109) to a scene without the card ----
    let a = Shot { bg: bg_tex(p, 216), cam: still_cam(), layers: vec![layer("card", obj_tex(p, 217), [20.0, 20.0], at([100.0 + dx, 90.0]))] };
    let b = Shot { bg: tx(p, 218, 110.0, 55.0, 10.0), cam: still_cam(), layers: vec![] };
    let mut c = base("dissolve-long", "dissolve", vec![a, b], vec![reg("r1", "card")]);
    c.times = steady(130, 30.0);
    c.mix = Box::new(|k| {
        let a = ((k as f64 - 19.0) / 91.0).clamp(0.0, 1.0);
        if a <= 0.0 {
            vec![(0, 1.0)]
        } else if a >= 1.0 {
            vec![(1, 1.0)]
        } else {
            vec![(0, 1.0 - a), (1, a)]
        }
    });
    c.events.push(ev("dissolve", None, 20, 110));
    v.push(c);

    // ---- permanent steps of brightness (whole picture, one layer) and of colour only ----
    let mut c = base(
        "luma-step-global",
        "luma_step",
        one_shot(bg_tex(p, 220), vec![layer("card", obj_tex(p, 221), [20.0, 20.0], Box::new(move |k, _| [100.0 + dx + 2.0 * k as f64, 90.0]))]),
        vec![reg("r1", "card")],
    );
    c.light = Box::new(|k, _| (if k >= 20 { 0.6 } else { 1.0 }, 0.0));
    v.push(c);
    let mut card = layer("card", obj_tex(p, 223), [20.0, 20.0], at([160.0 + dx, 90.0]));
    card.flash = Box::new(|k, _| if k >= 20 { 45.0 } else { 0.0 });
    v.push(base("luma-step-region", "luma_step", one_shot(bg_tex(p, 222), vec![card]), vec![reg("r1", "card")]));
    let mut c =
        base("chroma-step", "chroma", one_shot(bg_tex(p, 224), vec![layer("card", obj_tex(p, 225), [20.0, 20.0], at([160.0, 90.0]))]), vec![reg("r1", "card")]);
    c.chroma = Some((20, [140, 70, 180, 110], [90, 200]));
    v.push(c);

    // ---- a late jump, in a window, with nonzero and irregular timestamps ----
    let cycle = [0.020, 0.033, 0.045, 0.027, 0.040];
    let mut times = vec![0.5];
    for k in 1..50 {
        times.push(times[k - 1] + cycle[k % 5]);
    }
    let mut c = base(
        "jump-late-vfr",
        "positive",
        one_shot(
            bg_tex(p, 226),
            vec![layer("card", obj_tex(p, 227), [16.0, 16.0], Box::new(move |k, t| [40.0 + dx + 60.0 * t + if k >= 30 { 30.0 } else { 0.0 }, 60.0]))],
        ),
        vec![reg("r1", "card")],
    );
    c.times = times;
    c.events.push(ev("position_jump", Some("r1"), 30, 31));
    v.push(c);

    // ---- release responses ----
    let anchors = vec![(0, 0.002), (47, 0.002)];
    let press = |f_down: usize, f_up: usize, pointer: i64| {
        vec![
            gesture(f_down, "down", pointer, "button"),
            {
                let mut r = row(f_down + 1, "consume");
                r["pointer"] = json!(pointer);
                r["target"] = json!("button");
                r
            },
            gesture(f_up, "up", pointer, ""),
        ]
    };
    let rel = |pointer: i64, status: &str, release: usize, first: Option<usize>, settle: Option<usize>| json!({"region": "r1", "pointer": pointer, "status": status, "release_kind": "up", "release_frame": release, "first_return": first, "settle": settle});
    // Scale: pressed to 0.85, released at 20, then: farther down (0.75), or overshooting (1.06 at
    // 25, back to 1 at 29).
    for (name, after) in [("release-wrong-way-scale", 0u8), ("release-overshoot", 1u8)] {
        let mut b = layer("button", obj_tex(p, 231), [24.0, 24.0], at([180.0 + dx, 90.0]));
        b.scale = Box::new(move |k, _| {
            let kf = k as f64;
            if k <= 20 {
                return 1.0 - 0.15 * smooth((kf - 10.0) / 4.0);
            }
            if after == 0 {
                0.85 - 0.10 * smooth((kf - 20.0) / 6.0)
            } else if k <= 25 {
                0.85 + 0.21 * smooth((kf - 20.0) / 5.0)
            } else {
                1.06 - 0.06 * smooth((kf - 25.0) / 4.0)
            }
        });
        let mut c = base(name, "release", one_shot(bg_tex(p, 230), vec![b]), vec![]);
        c.regions = vec![Reg { id: "r1", shot: 0, layer: "button", role: "target", target: Some("button") }];
        c.trace = Some(TraceSpec { rows: press(10, 20, 0), animations: vec![], anchors: anchors.clone() });
        c.releases.push(if after == 0 { rel(0, "moved_away", 20, None, None) } else { rel(0, "returned", 20, Some(21), Some(29)) });
        v.push(c);
    }
    // Position: pressed 6 px down, released at 20, then 8 px farther down.
    let mut b = layer(
        "button",
        obj_tex(p, 233),
        [24.0, 24.0],
        Box::new(move |k, _| {
            let kf = k as f64;
            let y = if k <= 20 { 90.0 + 6.0 * smooth((kf - 10.0) / 4.0) } else { 96.0 + 8.0 * smooth((kf - 20.0) / 6.0) };
            [180.0 + dx, y]
        }),
    );
    b.z = 1;
    let mut c = base("release-wrong-way-pos", "release", one_shot(bg_tex(p, 232), vec![b]), vec![]);
    c.regions = vec![Reg { id: "r1", shot: 0, layer: "button", role: "target", target: Some("button") }];
    c.trace = Some(TraceSpec { rows: press(10, 20, 0), animations: vec![], anchors: anchors.clone() });
    c.releases.push(rel(0, "moved_away", 20, None, None));
    v.push(c);
    // The button stays pressed on screen while the camera pans from the release on: the picture
    // moves, the button does not return.
    let mut b = layer("button", obj_tex(p, 235), [24.0, 24.0], at([180.0 + dx, 90.0]));
    b.scale = Box::new(|k, _| button_scale(k, 1, 10, 20));
    let mut c = base(
        "release-camera-only",
        "release",
        vec![Shot { bg: bg_tex(p, 234), cam: Box::new(|k, _| [3.0 * (k as f64 - 20.0).max(0.0), 0.0]), layers: vec![b] }],
        vec![],
    );
    c.regions = vec![Reg { id: "r1", shot: 0, layer: "button", role: "target", target: Some("button") }];
    c.trace = Some(TraceSpec { rows: press(10, 20, 0), animations: vec![], anchors: anchors.clone() });
    c.releases.push(rel(0, "no_return", 20, None, None));
    v.push(c);
    // A world button under a steady pan returns normally (its picture-relative position is still).
    let mut b = layer("button", obj_tex(p, 237), [24.0, 24.0], at([180.0 + dx, 90.0]));
    b.world = true;
    b.scale = Box::new(|k, _| button_scale(k, 0, 10, 20));
    let mut c = base("release-world-pan", "release", vec![Shot { bg: bg_tex(p, 236), cam: Box::new(|k, _| [1.5 * k as f64, 0.0]), layers: vec![b] }], vec![]);
    c.regions = vec![Reg { id: "r1", shot: 0, layer: "button", role: "target", target: Some("button") }];
    c.trace = Some(TraceSpec { rows: press(10, 20, 0), animations: vec![], anchors: anchors.clone() });
    c.releases.push(rel(0, "returned", 20, Some(21), Some(27)));
    v.push(c);
    // Pressed again (another pointer) at 23 before it settled; released at 33, back by 40.
    let mut b = layer("button", obj_tex(p, 239), [24.0, 24.0], at([180.0 + dx, 90.0]));
    b.scale = Box::new(|k, _| {
        let s23 = button_scale(23, 0, 10, 20);
        let kf = k as f64;
        if k <= 23 {
            button_scale(k, 0, 10, 20)
        } else if k <= 33 {
            s23 - (s23 - 0.85) * smooth((kf - 23.0) / 4.0)
        } else {
            0.85 + 0.15 * smooth((kf - 33.0) / 7.0)
        }
    });
    let mut c = base("release-repress", "release", one_shot(bg_tex(p, 238), vec![b]), vec![]);
    c.regions = vec![Reg { id: "r1", shot: 0, layer: "button", role: "target", target: Some("button") }];
    let mut rows = press(10, 20, 0);
    rows.extend(press(23, 33, 1));
    rows.sort_by_key(|x| x["f"].as_u64().unwrap());
    c.trace = Some(TraceSpec { rows, animations: vec![], anchors: anchors.clone() });
    c.releases.push(rel(0, "not_settled", 20, None, None));
    c.releases.push(rel(1, "no_baseline", 33, None, None));
    v.push(c);

    // ---- traces ----
    // Two overlapping runs whose ids differ only by type (1 and "1"): a jump inside both.
    let mut c = base(
        "trace-typed-ids",
        "positive",
        one_shot(
            bg_tex(p, 240),
            vec![layer("card", obj_tex(p, 241), [20.0, 20.0], Box::new(move |k, t| [70.0 + dx + 90.0 * t + if k >= 24 { 30.0 } else { 0.0 }, 90.0]))],
        ),
        vec![],
    );
    c.regions = vec![Reg { id: "r1", shot: 0, layer: "card", role: "target", target: Some("card") }];
    let mut s1 = anim(16, true, "card.pulse", 0, "card", 0.8);
    s1["run"] = json!("1");
    let mut e1 = end(40, "card.pulse", 0, false);
    e1["run"] = json!("1");
    c.trace = Some(TraceSpec {
        rows: vec![anim(8, true, "card.pulse", 1, "card", 0.8), s1, end(32, "card.pulse", 1, false), e1],
        animations: vec!["card.pulse"],
        anchors: anchors.clone(),
    });
    let mut e = ev("position_jump", Some("r1"), 24, 25);
    e["association"] = json!({"expect": "ambiguous", "allowed": ["card.pulse#1", "card.pulse#\"1\""]});
    c.events.push(e);
    v.push(c);
    // Anchors over the first 12 frames only: the runs at the jump cannot be placed.
    let mut c = base(
        "trace-unplaced",
        "positive",
        one_shot(
            bg_tex(p, 242),
            vec![layer("card", obj_tex(p, 243), [20.0, 20.0], Box::new(move |k, t| [70.0 + dx + 90.0 * t + if k >= 30 { 30.0 } else { 0.0 }, 90.0]))],
        ),
        vec![],
    );
    c.regions = vec![Reg { id: "r1", shot: 0, layer: "card", role: "target", target: Some("card") }];
    c.trace = Some(TraceSpec {
        rows: vec![anim(20, true, "card.move", 1, "card", 0.6), end(38, "card.move", 1, false)],
        animations: vec!["card.move"],
        anchors: vec![(0, 0.002), (12, 0.002)],
    });
    c.events.push(ev("position_jump", Some("r1"), 30, 31));
    v.push(c);
    // A declared move over frames 8 to 26 with object boxes: the same pixels, boxes that agree, run
    // the other way, or are partial, missing and conflicting; and pixels on a smoothstep curve
    // declared linear, smoothstep, or with an ease the checks do not know.
    let lin = |k: usize| 80.0 + 4.0 * (k as f64 - 8.0).clamp(0.0, 18.0);
    let smo = |k: usize| 80.0 + 72.0 * smooth((k as f64 - 8.0) / 18.0);
    let cases: [(&'static str, u8, &'static str, u8); 6] = [
        ("trace-boxes-agree", 0, "linear", 0),
        ("trace-boxes-contradict", 0, "linear", 1),
        ("trace-boxes-partial", 0, "linear", 2),
        ("trace-curve-smooth-as-linear", 1, "linear", 3),
        ("trace-curve-smooth-declared", 1, "smoothstep", 3),
        ("trace-curve-unknown-ease", 1, "spring", 3),
    ];
    for (name, curve, ease, boxes) in cases {
        let xs = move |k: usize| if curve == 0 { lin(k) } else { smo(k) };
        let mut c = base(
            name,
            "trace",
            // The same pictures within each group: only the trace differs.
            one_shot(
                bg_tex(p, 244 + 2 * curve as u64),
                vec![layer("card", obj_tex(p, 245 + 2 * curve as u64), [20.0, 20.0], Box::new(move |k, _| [xs(k) + dx, 90.0]))],
            ),
            vec![],
        );
        c.regions = vec![Reg { id: "r1", shot: 0, layer: "card", role: "target", target: Some("card") }];
        let mut start = anim(8, true, "card.move", 1, "card", 0.6);
        start["ease"] = json!(ease);
        let mut rows = vec![start, end(26, "card.move", 1, false)];
        for k in 0..48 {
            let b = |x: f64| Some([x - 20.0 + dx, 70.0, 40.0, 40.0]);
            match boxes {
                0 => rows.push(obj_row(k, "card", b(lin(k)), Some(true))),
                1 => rows.push(obj_row(k, "card", b(232.0 - lin(k)), Some(true))),
                2 => match k % 6 {
                    0 => rows.push(obj_row(k, "card", b(lin(k)), Some(true))),
                    2 => rows.push(obj_row(k, "card", None, Some(true))),
                    4 => rows.push(obj_row(k, "card", b(lin(k)), Some(false))),
                    _ => {}
                },
                _ => {}
            }
        }
        rows.sort_by_key(|x| x["f"].as_u64().unwrap());
        c.trace = Some(TraceSpec { rows, animations: vec!["card.move"], anchors: anchors.clone() });
        c.claims.push(json!({"region": "r1", "run": "card.move#1", "status": "visible", "declared_s": 0.6, "visible_s": 0.6}));
        v.push(c);
    }
    // Declared paths over time: a detour with unchanged endpoints, one frame declared three
    // times, every frame declared twice, a frame declared with two different boxes, one frame
    // off by a little more than the tolerance; a card that goes out and back, declared the same
    // or still; and a noisy picture with rounded, jittered declarations.
    let tri = |k: usize| 80.0 + 48.0 * (1.0 - (2.0 * (k as f64 - 8.0) / 18.0 - 1.0).abs()).clamp(0.0, 1.0);
    let paths: [(&'static str, u8, u8); 8] = [
        ("trace-path-detour", 0, 0),
        ("trace-path-one-frame-thrice", 0, 1),
        ("trace-path-each-frame-twice", 0, 2),
        ("trace-path-conflicting-frame", 0, 3),
        ("trace-path-one-frame-slightly-off", 0, 4),
        ("trace-path-closed", 1, 5),
        ("trace-path-closed-declared-still", 1, 6),
        ("trace-path-noisy", 2, 7),
    ];
    for (name, pix, decl) in paths {
        let xs = move |k: usize| if pix == 1 { tri(k) } else { lin(k) };
        // The first group's pictures are those of `trace-boxes-agree`.
        let (bg, ob) = [(244, 245), (260, 261), (262, 263)][pix as usize];
        let mut c =
            base(name, "trace", one_shot(bg_tex(p, bg), vec![layer("card", obj_tex(p, ob), [20.0, 20.0], Box::new(move |k, _| [xs(k) + dx, 90.0]))]), vec![]);
        if pix == 2 {
            c.noise = 3.0;
        }
        c.regions = vec![Reg { id: "r1", shot: 0, layer: "card", role: "target", target: Some("card") }];
        let mut rows = vec![anim(8, true, "card.move", 1, "card", 0.6), end(26, "card.move", 1, false)];
        let b = |x: f64, y: f64| Some([x - 20.0 + dx, y, 40.0, 40.0]);
        for k in 0..48 {
            match decl {
                0 => rows.push(obj_row(k, "card", b(lin(k), if (14..=20).contains(&k) { 130.0 } else { 70.0 }), Some(true))),
                1 => {
                    if k == 14 {
                        for _ in 0..3 {
                            rows.push(obj_row(k, "card", b(lin(k), 70.0), Some(true)));
                        }
                    }
                }
                2 => {
                    rows.push(obj_row(k, "card", b(lin(k), 70.0), Some(true)));
                    rows.push(obj_row(k, "card", b(lin(k), 70.0), Some(true)));
                }
                3 => {
                    rows.push(obj_row(k, "card", b(lin(k), 70.0), Some(true)));
                    if k == 16 {
                        rows.push(obj_row(k, "card", b(lin(k) + 12.0, 70.0), Some(true)));
                    }
                }
                4 => rows.push(obj_row(k, "card", b(lin(k) + if k == 20 { 5.5 } else { 0.0 }, 70.0), Some(true))),
                5 => rows.push(obj_row(k, "card", b(tri(k), 70.0), Some(true))),
                6 => rows.push(obj_row(k, "card", b(80.0, 70.0), Some(true))),
                _ => {
                    // Whole pixels, and a deterministic jitter of up to one pixel either way.
                    let j = |n: u64| (noise_at(1000 + k as u64, n) / 3.0).clamp(-1.0, 1.0).round();
                    let bb = b(lin(k), 70.0).unwrap();
                    rows.push(obj_row(k, "card", Some([(bb[0] + j(1)).round(), (bb[1] + j(2)).round(), 40.0, 40.0]), Some(true)));
                }
            }
        }
        rows.sort_by_key(|x| x["f"].as_u64().unwrap());
        c.trace = Some(TraceSpec { rows, animations: vec!["card.move"], anchors: anchors.clone() });
        c.claims.push(json!({"region": "r1", "run": "card.move#1", "status": "visible", "declared_s": 0.6, "visible_s": 0.6}));
        v.push(c);
    }
    v
}

fn layer_at(l: &Layer, k: usize, t: f64, cam: [f64; 2], s: [f64; 2]) -> Option<(f64, f64)> {
    if !(l.shown)(k) {
        return None;
    }
    let a = (l.alpha)(k, t);
    if a <= 0.0 {
        return None;
    }
    let c = centre(l, k, t, cam);
    let sc = (l.scale)(k, t);
    let u = [(s[0] - c[0]) / sc, (s[1] - c[1]) / sc];
    if u[0].abs() > l.half[0] || u[1].abs() > l.half[1] {
        return None;
    }
    if let Some((g0, swap)) = l.glyphs {
        let g = match swap {
            Some((from, g1)) if k >= from => g1,
            _ => g0,
        };
        return Some((glyph_value(g, u, l.half) + (l.flash)(k, t), a));
    }
    let tex = match l.tex2 {
        Some((from, t2)) if k >= from => t2,
        _ => l.tex,
    };
    Some((tex.eval(u[0], u[1]) + (l.flash)(k, t), a))
}

/// A title's value at local point `u`: a panel of luma 60 with glyph columns of luma 210, each 3
/// to 8 units wide, 2 to 5 apart (a seeded layout); short columns span the middle of the panel's
/// height and a random part above and below, tall ones run to 3 units from its edges.
fn glyph_value(g: Glyphs, u: [f64; 2], half: [f64; 2]) -> f64 {
    let seed = g.seed;
    let rnd = |i: u64, j: u64| {
        let mut h = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ i.wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ j.wrapping_mul(0x1656_67B1_9E37_79F9);
        h ^= h >> 31;
        h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        h ^= h >> 29;
        (h >> 11) as f64 / (1u64 << 53) as f64
    };
    let (x, y) = (u[0] + half[0], u[1] + half[1]);
    let (w, h) = (2.0 * half[0], 2.0 * half[1]);
    let mut gx = 4.0;
    let mut i = 0;
    while gx < w - 6.0 {
        let gw = 3.0 + (rnd(i, 0) * 6.0).floor();
        let (top, bot) = if g.tall { (3.0, h - 3.0) } else { (h / 3.0 - (rnd(i, 1) * 3.0).floor(), 2.0 * h / 3.0 + (rnd(i, 2) * 3.0).floor()) };
        if x >= gx && x < gx + gw && y >= top && y < bot {
            return 210.0;
        }
        gx += gw + 2.0 + (rnd(i, 3) * 4.0).floor();
        i += 1;
    }
    60.0
}

fn centre(l: &Layer, k: usize, t: f64, cam: [f64; 2]) -> [f64; 2] {
    let p = (l.pos)(k, t);
    if l.world {
        [p[0] - cam[0], p[1] - cam[1]]
    } else {
        p
    }
}

/// A layer's box at frame k (where it is, or would be if it is not drawn), media pixels.
fn layer_box(l: &Layer, k: usize, t: f64, cam: [f64; 2]) -> [f64; 4] {
    let c = centre(l, k, t, cam);
    let sc = (l.scale)(k, t);
    [c[0] - l.half[0] * sc, c[1] - l.half[1] * sc, 2.0 * l.half[0] * sc, 2.0 * l.half[1] * sc]
}

/// Draws frame k: full-range luma (unrounded), and per region the share of its layer's area where
/// it is the top layer with opacity of at least 0.5 in its own shot.
fn draw(case: &Case, k: usize) -> (Vec<f64>, Vec<f64>) {
    let t = case.times[k];
    let mix = (case.mix)(k);
    let (gain, off) = (case.light)(k, t);
    let cams: Vec<[f64; 2]> = case.shots.iter().map(|s| (s.cam)(k, t)).collect();
    let orders: Vec<Vec<usize>> = case
        .shots
        .iter()
        .map(|s| {
            let mut o: Vec<usize> = (0..s.layers.len()).collect();
            o.sort_by_key(|&i| s.layers[i].z);
            o
        })
        .collect();
    let reg_layer: Vec<(usize, usize)> =
        case.regions.iter().map(|r| (r.shot, case.shots[r.shot].layers.iter().position(|l| l.id == r.layer).expect("region layer"))).collect();
    let rows: Vec<(Vec<f64>, Vec<u64>)> = (0..case.h)
        .into_par_iter()
        .map(|y| {
            let mut row = vec![0f64; case.w];
            let mut seen = vec![0u64; reg_layer.len()];
            for (x, out) in row.iter_mut().enumerate() {
                let mut acc = 0.0;
                for (ox, oy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                    let s = [x as f64 + ox, y as f64 + oy];
                    let mut v = 0.0;
                    for &(si, w) in &mix {
                        let shot = &case.shots[si];
                        let cam = cams[si];
                        let mut val = shot.bg.eval(s[0] + cam[0], s[1] + cam[1]);
                        let mut top: Option<usize> = None;
                        for &li in &orders[si] {
                            if let Some((lv, a)) = layer_at(&shot.layers[li], k, t, cam, s) {
                                val = a * lv + (1.0 - a) * val;
                                if a >= 0.5 {
                                    top = Some(li);
                                }
                            }
                        }
                        if let Some(li) = top {
                            for (ri, &(rs, rl)) in reg_layer.iter().enumerate() {
                                if rs == si && rl == li {
                                    seen[ri] += 1;
                                }
                            }
                        }
                        v += w * val;
                    }
                    acc += v;
                }
                *out = (acc / 4.0 * gain + off).clamp(0.0, 255.0);
            }
            (row, seen)
        })
        .collect();
    let mut px = Vec::with_capacity(case.w * case.h);
    let mut seen = vec![0u64; reg_layer.len()];
    for (r, s) in rows {
        px.extend(r);
        for (a, b) in seen.iter_mut().zip(s) {
            *a += b;
        }
    }
    let vis = reg_layer
        .iter()
        .enumerate()
        .map(|(i, &(si, li))| {
            let l = &case.shots[si].layers[li];
            let sc = (l.scale)(k, t);
            let area = 4.0 * l.half[0] * l.half[1] * sc * sc;
            (seen[i] as f64 / 4.0 / area).min(1.0)
        })
        .collect();
    (px, vis)
}

/// A deterministic value of about unit standard deviation for frame `k`, pixel `i` (the sum of
/// three uniform hashes, centred).
fn noise_at(k: u64, i: u64) -> f64 {
    let u = |j: u64| {
        let mut h = k.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ i.wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ j.wrapping_mul(0x1656_67B1_9E37_79F9);
        h ^= h >> 31;
        h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        h ^= h >> 29;
        (h >> 11) as f64 / (1u64 << 53) as f64
    };
    (u(1) + u(2) + u(3) - 1.5) * 2.0
}

fn yuv_of(px: &[f64], w: usize, h: usize) -> Yuv {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let y = px.iter().map(|&v| (16.0 + v * 219.0 / 255.0).round().clamp(16.0, 235.0) as u8).collect();
    Yuv { w, h, y, u: vec![128; cw * ch], v: vec![128; cw * ch] }
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

/// Renders one case: media, session (and trace) under `root/<name>/`, truth in
/// `root/labels/<name>.json`. Returns its index entry.
pub fn write_case(root: &Path, case: &Case) -> Result<Value> {
    let n = case.times.len();
    let dir = root.join(case.name);
    std::fs::create_dir_all(&dir)?;
    let mut pics = Vec::with_capacity(n);
    let mut per_frame = vec![];
    for k in 0..n {
        let (px, vis) = draw(case, k);
        let t = case.times[k];
        let mix = (case.mix)(k);
        let mut regs = serde_json::Map::new();
        for (ri, r) in case.regions.iter().enumerate() {
            let shot = &case.shots[r.shot];
            let l = shot.layers.iter().find(|l| l.id == r.layer).unwrap();
            let weight = mix.iter().find(|m| m.0 == r.shot).map_or(0.0, |m| m.1);
            let bx = layer_box(l, k, t, (shot.cam)(k, t));
            regs.insert(
                r.id.into(),
                json!({"box": bx, "visible": vis[ri] * if weight >= 0.5 { 1.0 } else { 0.0 }, "drawn": (l.shown)(k) && weight > 0.0, "shot_weight": weight, "alpha": (l.alpha)(k, t)}),
            );
        }
        per_frame.push(json!({"pos": k, "t": t, "regions": regs}));
        pics.push(px);
    }
    // Occlusion truth from the drawn visibility: maximal runs under 0.75 while the layer is drawn.
    let mut events = vec![];
    for e in &case.events {
        if e["from_visibility"] == json!(true) {
            let rid = e["region"].as_str().unwrap();
            let mut k = 0;
            while k < n {
                let r = &per_frame[k]["regions"][rid];
                if r["drawn"] == json!(true) && r["visible"].as_f64().unwrap() < 0.75 {
                    let s = k;
                    while k < n && per_frame[k]["regions"][rid]["visible"].as_f64().unwrap() < 0.75 {
                        k += 1;
                    }
                    let full = (s..k).any(|j| per_frame[j]["regions"][rid]["visible"].as_f64().unwrap() < 0.05);
                    let mut o = ev("occlusion", Some(rid), s, k);
                    o["extent"] = json!(if full { "full" } else { "partial" });
                    events.push(o);
                } else {
                    k += 1;
                }
            }
        } else {
            events.push(e.clone());
        }
    }
    // Event boxes: the region's layer at the event's first frame (where it is or would be);
    // global events: the picture.
    for e in events.iter_mut() {
        match e["region"].as_str() {
            Some(rid) => {
                let f = e["first"].as_u64().map_or(0, |x| x as usize).min(n - 1);
                e["box"] = per_frame[f]["regions"][rid]["box"].clone();
            }
            None => e["box"] = json!([0.0, 0.0, case.w as f64, case.h as f64]),
        }
    }

    let ms: Vec<i64> = case.times.iter().map(|t| (t * 1000.0).round() as i64).collect();
    if case.noise > 0.0 {
        for (k, px) in pics.iter_mut().enumerate() {
            for (i, v) in px.iter_mut().enumerate() {
                *v = (*v + case.noise * noise_at(k as u64, i as u64)).clamp(0.0, 255.0);
            }
        }
    }
    let mut yuv: Vec<Yuv> = pics.iter().map(|p| yuv_of(p, case.w, case.h)).collect();
    if let Some((from, r, uv)) = case.chroma {
        for y in yuv.iter_mut().skip(from) {
            let cw = case.w.div_ceil(2);
            for j in r[1] / 2..r[3] / 2 {
                for i in r[0] / 2..r[2] / 2 {
                    y.u[j * cw + i] = uv[0];
                    y.v[j * cw + i] = uv[1];
                }
            }
        }
    }
    vp9::write_webm_at(&dir.join("clip.webm"), &yuv, &ms, case.fps as u32, None, None)?;
    let steady = case.times.iter().enumerate().all(|(k, &t)| (t - k as f64 / case.fps).abs() < 1e-9);
    // Neutral region boxes at the first frame, rounded inward.
    let mut regions = vec![];
    let mut cli = vec![];
    for r in &case.regions {
        let b = per_frame[0]["regions"][r.id]["box"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
        let (x0, y0, x1, y1) = (b[0].ceil(), b[1].ceil(), (b[0] + b[2]).floor(), (b[1] + b[3]).floor());
        let mut j = json!({"id": r.id, "bbox_px": [x0, y0, x1 - x0, y1 - y0]});
        if let Some(t) = r.target {
            j["target"] = json!(t);
        }
        regions.push(j);
        cli.push(if r.role == "target" { "--target" } else { "--reference" }.to_string());
        cli.push(r.id.to_string());
    }
    let mut session = if steady {
        json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": case.fps as u64, "frames": n})
    } else {
        json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown"})
    };
    session["media"] = json!("clip.webm");
    session["viewport"] = json!({"width": case.w, "height": case.h});
    session["coordinates"] = json!({"origin": "top_left", "units": "px", "y": "down"});
    session["sample_phase"] = json!("after_animation_before_render");
    session["regions"] = Value::Array(regions);
    session["capture"] = json!({"source": "offscreen_render", "scope": "target_only", "permission": "not_required"});
    if let Some(tr) = &case.trace {
        session["events"] = json!("events.jsonl");
        session["inactive_policy"] = json!("omitted");
        if !tr.animations.is_empty() {
            session["animations"] = json!(tr.animations);
        }
        if !tr.anchors.is_empty() {
            session["anchors"] = Value::Array(
                tr.anchors
                    .iter()
                    .map(|&(f, u)| json!({"engine_s": crate::motion::r9(f as f64 / case.fps), "engine_f": f, "media_pts_s": ms[f] as f64 / 1000.0, "uncertainty_s": u, "reference": format!("frame {f} drawn and shown")}))
                    .collect(),
            );
        }
        let mut lines = String::new();
        for r in &tr.rows {
            lines.push_str(&serde_json::to_string(r)?);
            lines.push('\n');
        }
        write(&dir.join("events.jsonl"), lines.as_bytes())?;
    }
    write(&dir.join("session.json"), (serde_json::to_string_pretty(&session)? + "\n").as_bytes())?;

    let truth = json!({
        "case": case.name,
        "category": case.category,
        "size": [case.w, case.h],
        "media": "clip.webm",
        "media_ms": ms,
        "frames": n,
        "conventions": {
            "space": "media pixels: origin at the top-left corner, x right, y down, pixel (i, j) covers [i, i+1) x [j, j+1)",
            "first": "the first display frame that shows the event; end is exclusive",
            "box": "a region event's box is its layer's box at `first` (where it is, or would be when it is not drawn); a global event's is the picture",
        },
        "regions": case.regions.iter().map(|r| json!({"id": r.id, "layer": r.layer, "role": r.role, "target": r.target})).collect::<Vec<_>>(),
        "cli": cli,
        "per_frame": per_frame,
        "events": events,
        "releases": case.releases,
        "claims": case.claims,
    });
    write(&root.join("labels").join(format!("{}.json", case.name)), (serde_json::to_string(&truth)? + "\n").as_bytes())?;
    Ok(
        json!({"case": case.name, "input": case.name, "labels": format!("labels/{}.json", case.name), "cli": truth["cli"], "category": case.category, "size": [case.w, case.h], "frames": n}),
    )
}

/// Stress controls for the whole-picture scan allowance (tests only, no truth beyond the
/// drawing; not part of any seed): a large card that blinks every other frame at 1280x720 (its
/// scans cost more than its allowance earns) beside a smaller card that blinks every 8 frames
/// (`r1`, `r2`); a card among 23 identical ones at 640x360 (a saturated scan); a 16 px card at
/// 1920x1080 (no level fits a scan); short and long gaps of a card with a twin in view; gaps of a
/// card whose allowance runs out and recovers; global flashes on gaps with a cover between gaps;
/// a flash on a gap and a loss before a cut.
pub fn stress_controls() -> Vec<Case> {
    let p = P { tex_off: 9500, dx: 0.0, speed: 1.0 };
    let mut v = vec![];
    let mut big = layer("big", obj_tex(p, 1), [30.0, 30.0], at([300.0, 300.0]));
    big.shown = Box::new(|k| k % 2 == 0);
    let mut small = layer("small", obj_tex(p, 2), [40.0, 40.0], at([900.0, 400.0]));
    small.shown = Box::new(|k| k % 8 != 3);
    let mut c = base("scan-allowance-720", "stress", one_shot(bg_tex(p, 3), vec![big, small]), vec![reg("r1", "big"), reg("r2", "small")]);
    (c.w, c.h) = (1280, 720);
    c.times = steady(120, 30.0);
    v.push(c);
    let tex = obj_tex(p, 4);
    let mut layers = vec![];
    for (i, id) in [
        "c00", "c01", "c02", "c03", "c04", "c05", "c06", "c07", "c08", "c09", "c10", "c11", "c12", "c13", "c14", "c15", "c16", "c17", "c18", "c19", "c20",
        "c21", "c22", "c23",
    ]
    .into_iter()
    .enumerate()
    {
        let mut l = layer(id, tex, [12.0, 12.0], at([40.0 + 80.0 * (i % 8) as f64, 60.0 + 110.0 * (i / 8) as f64]));
        if i == 0 {
            l.shown = Box::new(|k| k != 20);
        }
        layers.push(l);
    }
    let mut c = base("scan-saturated", "stress", one_shot(bg_tex(p, 5), layers), vec![reg("r1", "c00")]);
    (c.w, c.h) = (640, 360);
    v.push(c);
    let mut card = layer("card", obj_tex(p, 6), [8.0, 8.0], at([960.0, 540.0]));
    card.shown = Box::new(|k| k != 20);
    let mut c = base("scan-no-template", "stress", one_shot(bg_tex(p, 7), vec![card]), vec![reg("r1", "card")]);
    (c.w, c.h) = (1920, 1080);
    v.push(c);
    // Gaps while identity is uncertain: `r1` has an identical card in view far away and is
    // missing over 30..31, 50..52, 70..73 (one frame past the gap limit), 100..119 and from 140 on;
    // `r2`, a unique card, over 40..41 and 100..119. 160 frames.
    let tex = obj_tex(p, 8);
    let mut a = layer("card", tex, [20.0, 20.0], at([60.0, 50.0]));
    a.shown = Box::new(|k| !((30..32).contains(&k) || (50..53).contains(&k) || (70..74).contains(&k) || (100..120).contains(&k) || k >= 140));
    let twin = layer("twin", tex, [20.0, 20.0], at([270.0, 140.0]));
    let mut b = layer("other", obj_tex(p, 9), [20.0, 20.0], at([170.0, 60.0]));
    b.shown = Box::new(|k| !((40..42).contains(&k) || (100..120).contains(&k)));
    let mut c = base("gaps-with-twin", "stress", one_shot(bg_tex(p, 10), vec![a, twin, b]), vec![reg("r1", "card"), reg("r2", "other")]);
    c.times = steady(160, 30.0);
    v.push(c);
    // Gaps while the scan allowance is spent, then recovered: at 1280x720 a 60 px card (`r1`)
    // missing every other frame over 21..119, then one frame in 15 from 125; an 80 px card (`r2`)
    // missing one frame in 10. 200 frames.
    let mut big = layer("big", obj_tex(p, 11), [30.0, 30.0], at([300.0, 300.0]));
    big.shown = Box::new(|k| !((21..120).contains(&k) && k % 2 == 1 || k >= 125 && (k - 125) % 15 == 0));
    let mut small = layer("small", obj_tex(p, 12), [40.0, 40.0], at([900.0, 400.0]));
    small.shown = Box::new(|k| k % 10 != 5);
    let mut c = base("gaps-starved-720", "stress", one_shot(bg_tex(p, 13), vec![big, small]), vec![reg("r1", "big"), reg("r2", "small")]);
    (c.w, c.h) = (1280, 720);
    c.times = steady(200, 30.0);
    v.push(c);
    // Global flashes on gaps, and a cover between gaps: `r1` (an identical card in view) and `r2`
    // (unique) are both missing at 30, 60..61, 90..91, 130..133, 190 and the last two frames
    // (218..219); the whole picture is dimmed to 0.55 at 30 and at 90..91; a bar passes down over
    // `r1` alone around 150..170. 220 frames at 360x200.
    let gone = |k: usize| k == 30 || (60..62).contains(&k) || (90..92).contains(&k) || (130..134).contains(&k) || k == 190 || k >= 218;
    let tex = obj_tex(p, 14);
    let mut a = layer("card", tex, [20.0, 20.0], at([60.0, 60.0]));
    a.shown = Box::new(move |k| !gone(k));
    let twin = layer("twin", tex, [20.0, 20.0], at([300.0, 160.0]));
    let mut b = layer("other", obj_tex(p, 15), [20.0, 20.0], at([200.0, 60.0]));
    b.shown = Box::new(move |k| !gone(k));
    let mut bar = layer("bar", obj_tex(p, 16), [45.0, 15.0], Box::new(|k, _| [60.0, -30.0 + 9.0 * (k as f64 - 150.0).max(0.0)]));
    bar.z = 2;
    let mut c = base("flash-intervals", "stress", one_shot(bg_tex(p, 17), vec![a, twin, b, bar]), vec![reg("r1", "card"), reg("r2", "other")]);
    (c.w, c.h) = (360, 200);
    c.times = steady(220, 30.0);
    c.light = Box::new(|k, _| (if k == 30 || (90..92).contains(&k) { 0.55 } else { 1.0 }, 0.0));
    v.push(c);
    // A flash on a gap, then a loss just before a hard cut: a unique card missing at 40 (dimmed
    // picture) and at 58..59, cut at 60 to a scene without it. 100 frames.
    let mut card = layer("card", obj_tex(p, 18), [20.0, 20.0], at([100.0, 90.0]));
    card.shown = Box::new(|k| k != 40 && !(58..60).contains(&k));
    let a = Shot { bg: bg_tex(p, 19), cam: still_cam(), layers: vec![card] };
    let b = Shot { bg: bg_tex(p, 20), cam: still_cam(), layers: vec![] };
    let mut c = base("flash-then-cut", "stress", vec![a, b], vec![reg("r1", "card")]);
    c.mix = Box::new(|k| vec![(if k < 60 { 0 } else { 1 }, 1.0)]);
    c.light = Box::new(|k, _| (if k == 40 { 0.55 } else { 1.0 }, 0.0));
    c.times = steady(100, 30.0);
    v.push(c);
    v
}

/// Writes `cases` under `root` with their labels and `labels/index.json` (`seed` is recorded).
pub fn write_cases(root: &Path, seed: u64, cases: &[Case]) -> Result<Value> {
    std::fs::create_dir_all(root.join("labels"))?;
    let mut index = vec![];
    for c in cases {
        index.push(write_case(root, c)?);
    }
    let v = json!({"scenario": SCENARIO, "seed": seed, "cases": index});
    write(&root.join("labels").join("index.json"), (serde_json::to_string_pretty(&v)? + "\n").as_bytes())?;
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

/// `retina gen --scenario motion-rm04 --seed 1|2 --out DIR`: as `motion-rm03`, `DIR` must not
/// exist; the set is built in a private hidden directory beside it and published by one move
/// that never replaces anything (see [`super::rm03::generate`]).
pub fn generate(out: &Path, seed: u64) -> Result<Value> {
    let usage = |m: String| -> anyhow::Error { super::validate::UsageError(m).into() };
    cases_for(seed).map_err(|e| usage(format!("{e:#}")))?;
    super::rm03::publish_new(out, |stage| write_some_seed(stage, seed, |_| true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_truth_is_consistent() {
        for seed in [1, 2] {
            let all = cases_for(seed).unwrap();
            let mut names: Vec<&str> = all.iter().map(|c| c.name).collect();
            names.sort();
            let n = names.len();
            names.dedup();
            assert_eq!(n, names.len(), "duplicate case names");
            for c in &all {
                assert!(c.times.len() >= 48, "{}", c.name);
                assert!(c.times.windows(2).all(|w| w[1] > w[0]), "{}", c.name);
                for r in &c.regions {
                    assert!(c.shots[r.shot].layers.iter().any(|l| l.id == r.layer), "{} {}", c.name, r.id);
                }
            }
        }
        assert!(cases_for(4).is_err());
    }

    /// Seed 3 alone (the seed-2 list is not built here): unique names, valid regions, rising
    /// times, and no fourth seed.
    #[test]
    fn review_controls_are_consistent() {
        let all = cases_for(3).unwrap();
        let mut names: Vec<&str> = all.iter().map(|c| c.name).collect();
        names.sort();
        let n = names.len();
        names.dedup();
        assert_eq!(n, names.len(), "duplicate case names");
        for c in &all {
            assert!(c.times.len() >= 48 && c.times.windows(2).all(|w| w[1] > w[0]), "{}", c.name);
            for r in &c.regions {
                assert!(c.shots[r.shot].layers.iter().any(|l| l.id == r.layer), "{} {}", c.name, r.id);
            }
            if let Some(t) = &c.trace {
                assert!(t.rows.windows(2).all(|w| w[0]["f"].as_u64() <= w[1]["f"].as_u64()), "{}", c.name);
            }
        }
        assert!(cases_for(4).is_err() && cases_for(0).is_err());
    }

    #[test]
    fn a_missing_layer_shows_the_background_and_a_flash_only_its_layer() {
        let all = cases_for(1).unwrap();
        let gap = all.iter().find(|c| c.name == "gap-1f").unwrap();
        let (a, va) = draw(gap, 23);
        let (b, vb) = draw(gap, 24);
        assert!(va[0] > 0.99 && vb[0] == 0.0);
        assert_ne!(a, b);
        let fl = all.iter().find(|c| c.name == "flash-region-bright").unwrap();
        let (p0, _) = draw(fl, 24);
        // The corner is background, unchanged by the layer's flash.
        let (q0, _) = draw(fl, 23);
        assert_eq!(p0[0], q0[0]);
    }
}
