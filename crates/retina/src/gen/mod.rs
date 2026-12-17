//! Deterministic test fixture generator.
//!
//! A scene is a pure function of `(scenario, seed)`; any frame can be rendered on its own.
//! Videos are encoded with pinned OpenH264 settings (constant QP) and are not committed: they are reproduced
//! from the seed. Ground truth is exact because the generator placed every event.

mod draw;
pub mod repeats;
mod scenes;

pub use draw::{glyph_at, has_glyph, text, text_width, Canvas, CAP_RATIO};

use crate::media::encode::{EncodeOpts, H264Writer};
use crate::util::{Pcg64, Rect, Rgb};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const SCENARIOS: [&str; 5] = ["s1", "s1n", "s3", "s4short", "g1"];

/// Unambiguous alphabet for codes that are scored by exact match (no O/0, I/1, S/5, B/8, Z/2).
pub const CODE_ALPHABET: &[u8] = b"ACDEFHJKMNPRTUVWXY34679";

pub fn code(rng: &mut Pcg64, n: usize) -> String {
    (0..n).map(|_| *rng.pick(CODE_ALPHABET) as char).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Must be found and read.
    Target,
    /// Real change that is not a target.
    Distractor,
    /// Small static detail in a quiet region.
    Static,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GtEvent {
    pub id: String,
    pub role: Role,
    pub kind: String,
    /// The change stays until the end of the clip or until it leaves the frame.
    pub persistent: bool,
    /// Always-on activity (cursor, spinner, scrolling list).
    pub continuous: bool,
    /// First and last frame, inclusive.
    pub frames: [u32; 2],
    pub t_start: f64,
    pub t_end: f64,
    /// Union box of the event, native pixels.
    pub bbox_px: [i32; 4],
    /// The text or shape that must be read.
    pub detail_bbox_px: [i32; 4],
    /// Height of the detail: cap height for text, box height for shapes.
    pub detail_h_px: f32,
    /// Per-frame box when the event moves on screen (index 0 is `frames[0]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub track: Vec<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_px_s: Option<f64>,
    pub attrs: serde_json::Value,
}

impl GtEvent {
    pub fn active(&self, f: u32) -> bool {
        f >= self.frames[0] && f <= self.frames[1]
    }
    pub fn bbox_at(&self, f: u32) -> Rect {
        match self.track.get(f.saturating_sub(self.frames[0]) as usize) {
            Some(b) if self.active(f) => Rect::from_arr(*b),
            _ => Rect::from_arr(self.bbox_px),
        }
    }
    pub fn detail_at(&self, f: u32) -> Rect {
        if self.track.is_empty() {
            Rect::from_arr(self.detail_bbox_px)
        } else {
            self.bbox_at(f)
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GtAnomaly {
    pub kind: String,
    pub frames: [u32; 2],
    pub t_start: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub class: String,
    /// The answer must be read from pixels; otherwise the timeline can answer it.
    pub pixel: bool,
    pub text: String,
    pub answer: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VideoMeta {
    pub file: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u32,
    pub duration_s: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroundTruth {
    pub scenario: String,
    pub seed: u64,
    pub negative: bool,
    pub camera_moving: bool,
    pub video: VideoMeta,
    pub events: Vec<GtEvent>,
    pub anomalies: Vec<GtAnomaly>,
    pub questions: Vec<Question>,
}

impl GroundTruth {
    pub fn load(path: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(&std::fs::read(path).with_context(|| format!("read {}", path.display()))?)?)
    }
    pub fn targets(&self) -> impl Iterator<Item = &GtEvent> {
        self.events.iter().filter(|e| e.role == Role::Target)
    }
}

pub trait Scene: Send {
    fn gt(&self) -> &GroundTruth;
    /// Render display frame `f` into `out` (which has the scene's size).
    fn render(&mut self, f: u32, out: &mut Rgb) -> Result<()>;
}

pub fn is_negative(seed: u64) -> bool {
    seed % 5 == 4
}

pub fn build(scenario: &str, seed: u64) -> Result<Box<dyn Scene>> {
    Ok(match scenario {
        "s1" => Box::new(scenes::ui(scenario, seed, 0.0)),
        "s1n" => Box::new(scenes::ui(scenario, seed, 2.0)),
        "s3" => Box::new(scenes::pan(seed)),
        "s4short" => Box::new(scenes::monitor(seed)),
        "g1" => Box::new(scenes::gameplay(seed)),
        _ => bail!("unknown scenario {scenario}; known: {SCENARIOS:?}"),
    })
}

/// Render, encode and write `<scenario>_<seed>.mp4` and `.gt.json` into `dir`.
pub fn generate(scenario: &str, seed: u64, dir: &Path) -> Result<GroundTruth> {
    let mut scene = build(scenario, seed)?;
    let gt = scene.gt().clone();
    std::fs::create_dir_all(dir)?;
    let mp4 = dir.join(&gt.video.file);
    let (w, h, fps) = (gt.video.width, gt.video.height, gt.video.fps);
    // Constant QP 14 on OpenH264 Baseline matches what x264 at CRF 18 gave the analysis
    // (1196 vs 1195 of 1200 g1 frames in moving mode).
    let opts = EncodeOpts { qp: 14, keyint: 2 * fps, screen: false, bt709: false };
    let mut enc = H264Writer::new(w as usize, h as usize, fps as f64, &opts)?;
    let mut frame = Rgb::new(w as usize, h as usize);
    for f in 0..gt.video.frames {
        scene.render(f, &mut frame)?;
        enc.push_rgb(&frame)?;
    }
    enc.finish(&mp4, vec![], &[]).with_context(|| format!("encode {}", mp4.display()))?;
    let gt_path = dir.join(format!("{}_{}.gt.json", gt.scenario, gt.seed));
    crate::media::write_new(&gt_path, serde_json::to_string_pretty(&gt)?.as_bytes())?;
    Ok(gt)
}
