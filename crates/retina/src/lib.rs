//! Retina: content-aware video preprocessing for vision-language models.
//!
//! `fast` finds changes and `novelty` detects appearances. `digest` and `product` prepare
//! the agent's views. `cpu` estimates motion for `analyze --motion`; `events` and `compiler`
//! turn the backend's measurements into a selection. `gen` supplies test fixtures. `motion`
//! reads Retina Motion sessions (motion/0.1, development preview).

pub mod backend;
pub mod compiler;
mod continuity;
pub mod cpu;
pub mod digest;
pub mod edit;
pub mod events;
pub mod fast;
pub mod ff;
pub mod gen;
pub mod media;
pub mod motion;
pub mod novelty;
pub mod product;
pub mod profile;
pub mod qa;
pub mod repeats;
pub mod sheet;
pub mod talk;
pub mod util;
pub mod video;
pub mod watch;

use anyhow::Result;
use backend::{AnalysisConfig, AnalysisTimings, ComputeBackend, Grid, VideoSource};
use events::{Params, Tracker, TrackerOutput};

/// Run a backend over a video and build events with the shared stages.
pub fn analyze(backend: &mut dyn ComputeBackend, src: &VideoSource, cfg: &AnalysisConfig, params: &Params) -> Result<(TrackerOutput, AnalysisTimings)> {
    let mut tracker = Tracker::new(Grid::for_source(src, cfg), src.fps, params.clone());
    let timings = backend.analyze(src, cfg, &mut tracker)?;
    Ok((tracker.finish(), timings))
}
