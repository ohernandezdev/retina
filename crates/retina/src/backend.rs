//! The backend contract.
//!
//! A backend decodes a video and emits one plain [`FrameFeatures`] record per frame. Everything
//! after that (noise normalisation, regions, events, the Token-Budget Compiler, the timeline)
//! is backend-independent and never sees a backend type. The CPU backend is the reference; a
//! GPU backend must reproduce its features within a tolerance.

use crate::util::{Rect, Rgb};
use anyhow::Result;
use serde::Serialize;
use std::path::PathBuf;

/// 2D similarity transform mapping a point of frame `t` to its source in frame `t-1`:
/// `x' = a·x − b·y + tx`, `y' = b·x + a·y + ty` (analysis-resolution pixels).
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Similarity {
    pub a: f32,
    pub b: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Similarity {
    pub const IDENTITY: Similarity = Similarity { a: 1.0, b: 0.0, tx: 0.0, ty: 0.0 };
    pub fn translation(&self) -> f32 {
        (self.tx * self.tx + self.ty * self.ty).sqrt()
    }
}

/// Which reference the cell energies were measured against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Camera static: difference against the background model.
    Static,
    /// Camera moving: min(static, camera-compensated) frame-to-frame difference.
    Moving,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowBackend {
    CpuBlockMatch,
    CodecMv,
    CpuDis,
    Nvofa,
    CudaBlockMatch,
    WgpuBlockMatch,
}

/// Backend-independent per-frame measurement. The only thing later stages consume.
#[derive(Clone, Debug)]
pub struct FrameFeatures {
    pub index: u32,
    pub pts: f64,
    pub key_frame: bool,
    pub mode: Mode,
    /// Mean absolute difference per grid cell against the mode's reference (grey levels).
    pub cell_energy: Vec<f32>,
    /// Mean gradient magnitude per cell; expected misregistration energy is proportional to it.
    pub cell_gradient: Vec<f32>,
    /// Cells whose reference is undefined this frame (warp source outside the frame).
    pub cell_invalid: Vec<bool>,
    /// 32-bin histogram of the frame-to-frame absolute difference.
    pub diff_hist: [u32; 32],
    pub global_motion: Similarity,
    /// Fraction of motion blocks that agree with the global model, 0 when not estimated.
    pub motion_confidence: f32,
    /// Mean absolute frame-to-frame difference (repeated-frame detection).
    pub frame_delta: f32,
    /// Variance of the Laplacian over the frame.
    pub sharpness: f32,
    pub sharpness_cells: Vec<f32>,
}

/// What the shared stages tell the backend after each frame.
pub struct Feedback<'a> {
    /// Cells currently flagged active; the backend freezes its background model there.
    pub active: &'a [bool],
    /// Cells active for so long that the background should absorb them.
    pub absorb: &'a [bool],
    /// Global change (cut, lighting step): restart the background from the current frame.
    pub reset: bool,
}

/// Receives features in frame order.
pub trait FeatureSink {
    fn push(&mut self, f: FrameFeatures) -> Feedback<'_>;
}

#[derive(Clone, Debug)]
pub struct VideoSource {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// Presentation timestamp of every frame, in display order, from the container.
    pub pts: Vec<f64>,
    /// Exclusive end relative to the first frame, including any clipped final sample.
    pub end_s: Option<f64>,
    pub key: Vec<bool>,
}

impl VideoSource {
    pub fn frames(&self) -> usize {
        self.pts.len()
    }
    pub fn duration(&self) -> f64 {
        self.pts.len() as f64 / self.fps
    }
}

#[derive(Clone, Debug)]
pub struct AnalysisConfig {
    /// Analysis height in pixels; the frame is area-downscaled to at most this.
    pub max_height: u32,
    /// Grid cell size in analysis pixels.
    pub cell: usize,
    /// Disable global motion estimation and compensation.
    pub no_motion_comp: bool,
    /// Background time constant, seconds.
    pub bg_tau_s: f64,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        AnalysisConfig { max_height: 540, cell: 8, no_motion_comp: false, bg_tau_s: 1.0 }
    }
}

/// Geometry of the analysis grid, shared by backend and later stages.
#[derive(Clone, Copy, Debug)]
pub struct Grid {
    pub aw: usize,
    pub ah: usize,
    pub cell: usize,
    pub gw: usize,
    pub gh: usize,
    /// Native pixels per analysis pixel.
    pub sx: f64,
    pub sy: f64,
}

impl Grid {
    pub fn for_source(src: &VideoSource, cfg: &AnalysisConfig) -> Grid {
        let (w, h) = (src.width as usize, src.height as usize);
        let (aw, ah) = if h > cfg.max_height as usize {
            let ah = cfg.max_height as usize;
            let aw = ((w * ah) as f64 / h as f64 / 2.0).round() as usize * 2;
            (aw, ah)
        } else {
            (w, h)
        };
        Grid { aw, ah, cell: cfg.cell, gw: aw.div_ceil(cfg.cell), gh: ah.div_ceil(cfg.cell), sx: w as f64 / aw as f64, sy: h as f64 / ah as f64 }
    }
    pub fn cells(&self) -> usize {
        self.gw * self.gh
    }
    /// Cell rectangle (cell units, exclusive) to native pixels.
    pub fn to_native(&self, c: &Rect) -> Rect {
        let k = self.cell as f64;
        Rect::new(
            (c.x0 as f64 * k * self.sx).floor() as i32,
            (c.y0 as f64 * k * self.sy).floor() as i32,
            (c.x1 as f64 * k * self.sx).ceil() as i32,
            (c.y1 as f64 * k * self.sy).ceil() as i32,
        )
    }
}

/// One image to fetch at native resolution and deliver at `out_w × out_h`.
#[derive(Clone, Debug)]
pub struct ExportRequest {
    pub frame: u32,
    /// Region in native pixels; `None` is the whole frame.
    pub roi: Option<Rect>,
    pub out_w: u32,
    pub out_h: u32,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct AnalysisTimings {
    pub frames: usize,
    pub wall_s: f64,
    pub frames_moving: usize,
}

pub trait ComputeBackend {
    fn name(&self) -> &'static str;
    fn flow_backend(&self) -> FlowBackend;
    /// Decode the whole stream and push one record per frame, in order.
    fn analyze(&mut self, src: &VideoSource, cfg: &AnalysisConfig, sink: &mut dyn FeatureSink) -> Result<AnalysisTimings>;
    /// Return the requested frames or regions as RGB, in request order.
    fn export(&mut self, src: &VideoSource, reqs: &[ExportRequest]) -> Result<Vec<Rgb>>;
}
