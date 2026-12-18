//! `retina motion track` (RM-04): offline region tracks and candidate visual discontinuities,
//! from the pixels of the presented frames, in order.
//!
//! For each region given (`--target`, and an optional `--reference`) the command keeps:
//!
//! 1. **Observations**, one per frame: where the region's appearance is found (box, centre,
//!    size), how much of it (`appearance_match`, in-picture share), its state (`visible`,
//!    `partly_visible`, `hidden`, `outside`, `ambiguous_identity`, `identity_unverified`,
//!    `in_transition`, `unknown`,
//!    `ended`) and, between
//!    frames of one track piece, its velocity and acceleration from the stored timestamps.
//! 2. **Track pieces**: runs of frames where the region is observed without a break. A piece ends
//!    when the region is lost (hidden, outside the picture, identity ambiguous), at a cut (the
//!    track ends there for good: identity across a cut is never assumed) and at a timing gap. A
//!    new piece starts only when the region's appearance returns at its last place, or is found
//!    once, and only once, nearby, and a bounded scan of the whole picture finds nothing else
//!    that looks like it, at the loss and at the return (`reacquired`); without that evidence the
//!    return stays undetermined. Nothing is filled in between.
//! 3. **Events**: candidate discontinuities with the frames, timestamps, box, pixel evidence and
//!    reasons: cuts, dissolves and fades, flashes (of the picture or of one region, either
//!    direction), position and scale jumps (of the picture or of a region, judged against the
//!    region's own motion on both sides), missing layers (`transient_gap`), disappearances and
//!    reappearances, content changes, occlusions, layer lags between two regions, and timing
//!    gaps. `undetermined` entries say where the pixels cannot decide.
//! 4. With a trace and an alignment from anchors, within the anchors' span: the runs each region
//!    event overlaps, declared motions and object boxes checked against the pixels (`claims`,
//!    `declared_positions`), and the response of a control to its release against its state
//!    before the press (`releases`), in `checks`. Without an alignment, these stay unknown.
//!
//! Pixels say what changed, not why: an event is a measurement, and its `interpretations` are
//! hypotheses. Nothing here writes a file, runs a program or calls FFmpeg.

use super::estimate::{self, Frame, Method, Plane, Reference, WBox};
use super::regions::{self, Scale, Spec};
use super::validate::{self, Loaded, UsageError};
use super::SCHEMA;
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

mod checks;
use checks::Aligned;

/// Version of the track report.
pub const REPORT_VERSION: u32 = 1;
/// Frames analysed per run at most (use `--frames` for longer videos).
pub const MAX_FRAMES: usize = 18_000;
/// Observations listed per region, events, undetermined entries, releases and claims listed, at
/// most (all are counted).
pub const MAX_OBSERVATIONS: usize = 2000;
pub const MAX_EVENTS: usize = 1000;
pub const MAX_ROWS: usize = 1000;
/// Definitions: a missing layer that returns within this many frames is a transient gap; a
/// flash lasts at most this many frames.
pub const GAP_MAX_FRAMES: usize = 3;
pub const FLASH_MAX_FRAMES: usize = 3;

/// Thumbnails for whole-picture tests: longer side, and how many are kept.
const THUMB_SIDE: usize = 96;
const THUMB_RING: usize = 64;
/// Gradual transitions are also sought over frames SLOW_LAG apart (a long dissolve changes each
/// picture by less than the luma quantum); a run's thumbnails are kept, thinned to at most
/// RUN_STORE, however long it lasts.
const SLOW_LAG: usize = 8;
const RUN_STORE: usize = 256;
/// A blend's endpoints are moved in to the last frame whose weight is at most BLEND_EDGE and the
/// first whose weight is at least 1 - BLEND_EDGE (frames compared SLOW_LAG apart start and end
/// up to SLOW_LAG - 1 frames outside the blend).
const BLEND_EDGE: f64 = 0.015;
/// In a run found over frames SLOW_LAG apart, no consecutive pair of the frames fitted may carry
/// more than this share of the blend.
const BLEND_STEP_MAX: f64 = 0.5;
/// A pair whose motion-compensated thumbnail correlation is under this is a cut.
const CUT_NCC: f64 = 0.5;
/// A frame difference counts as change from this RMS (luma, thumbnails), and consecutive changes
/// are one transition when their cosine is at least BLEND_COS.
const BLEND_RMS: f64 = 0.4;
const BLEND_COS: f64 = 0.8;
/// A blend fit's residual at most this share of the change between its endpoints, and the change
/// spread over at least this share of the picture (10 luma or more).
const BLEND_RESIDUAL: f64 = 0.2;
const BLEND_SPREAD: f64 = 0.25;
/// Endpoints whose correlation is at least this differ by brightness only: a fade.
const FADE_NCC: f64 = 0.95;
/// A blend that changes at least this share of the picture (4 luma or more) is a dissolve; less is
/// a partial blend (an overlay or a part of the picture fading between two states).
const DISSOLVE_SHARE: f64 = 0.75;
/// Flashes: the excursion (luma) of the picture's mean and of a region against its ring, the
/// share of the excursion within which both sides must agree, and the share of the picture that
/// must change in the excursion's direction for a global flash.
const FLASH_GLOBAL_LUMA: f64 = 8.0;
const FLASH_REGION_LUMA: f64 = 12.0;
const FLASH_RETURN: f64 = 0.35;
const FLASH_SPREAD: f64 = 0.5;
/// Jumps: the excess over the motion predicted from both sides must pass the largest of a floor
/// (media pixels), a share of the region's size and a multiple of the neighbours' speed (twice
/// that with one side only); a scale jump's excess is in log scale.
const JUMP_MIN_PX: f64 = 6.0;
const JUMP_REL_SIZE: f64 = 0.15;
const JUMP_REL_SPEED: f64 = 1.5;
const JUMP_ONE_SIDE: f64 = 2.0;
const SCALE_JUMP_MIN: f64 = 0.06;
/// The ring around a box, and when it has changed: pixels changed by RING_PIXEL luma or more
/// (after the picture's own motion) over this share.
const RING_CHANGED: f64 = 0.25;
const RING_PIXEL: f32 = 12.0;
/// A layer edge has gone when the box's border contrast falls under this share of its recent
/// median.
const BORDER_DROP: f64 = 0.65;
/// What a gone layer leaves: the box shows what surrounds it. Its luma spread is within this
/// factor of the ring's (both floored at REVEAL_SD_FLOOR), and its mean within REVEAL_MEAN_SD of
/// that spread (at least REVEAL_MEAN_FLOOR luma) from the ring's mean.
const REVEAL_SD_RATIO: f64 = 1.5;
const REVEAL_SD_FLOOR: f64 = 2.0;
const REVEAL_MEAN_SD: f64 = 0.75;
const REVEAL_MEAN_FLOOR: f64 = 4.0;
/// Re-detection: correlation of a match, how far a second match must stay below the best, and
/// the search radius in box sides; scales tried.
const REDETECT_NCC: f64 = 0.8;
const REDETECT_MARGIN: f64 = 0.15;
const REDETECT_RADIUS: f64 = 4.0;
const REDETECT_SCALES: [f64; 6] = [0.8, 0.9, 1.0, 1.12, 1.25, 1.4];
/// Re-detection runs on every frame for this many frames after a loss, then on every 8th.
const REDETECT_EVERY_AFTER: usize = 30;
/// Bounds of one search: samples per template side, and places tried before refinement.
const TEMPLATE_SIDE: usize = 16;
const SEARCH_POSITIONS: usize = 4096;
/// The rival scan: places of the whole picture at most (at stride 1 of its level), the
/// correlation a coarse peak needs, and the peaks verified at full resolution at most.
const SCAN_POSITIONS: usize = 65_536;
const SCAN_NCC: f64 = 0.6;
const SCAN_PEAKS: usize = 16;
/// The work of one scan is counted in template samples correlated (places x 3 sizes x template
/// samples): at most SCAN_WORK_MAX. Each region has its own allowance of that work: it starts at
/// SCAN_ALLOWANCE_CAP and earns SCAN_ALLOWANCE_PER_FRAME with every analysed frame, up to the
/// cap. A scan is made only when the allowance covers its work; a scan at a return must also
/// leave enough for a scan at the next loss. So the scan work of a run is at most, per region,
/// the cap plus the per-frame allowance times the frames, and at most two scans per frame.
const SCAN_WORK_MAX: f64 = (SCAN_POSITIONS * 3 * TEMPLATE_SIDE * TEMPLATE_SIDE) as f64;
const SCAN_ALLOWANCE_PER_FRAME: f64 = SCAN_WORK_MAX / 8.0;
const SCAN_ALLOWANCE_CAP: f64 = SCAN_WORK_MAX * 2.0;
/// A size found by the search replaces the size the region had only when it matches its
/// appearance better by this much; a size change found by search is a scale jump only past this
/// (log scale): the search's scales are 10 % apart.
const SIZE_KEEP: f64 = 0.03;
const SEARCH_SCALE_JUMP: f64 = 0.15;
/// Layer lags: the largest lag tried (frames), the fewest pairs and the correlation needed.
const LAG_MAX: i32 = 6;
const LAG_MIN_PAIRS: usize = 8;
const LAG_CORR: f64 = 0.9;
/// A lag is claimed when the motions differ without a shift (relative RMS mismatch of their
/// velocities at least LAG_MISMATCH) and the shift removes at least half of it.
const LAG_MISMATCH: f64 = 0.1;
const LAG_EXPLAINED: f64 = 0.5;

pub struct Opts {
    pub input: PathBuf,
    pub media: Option<PathBuf>,
    pub targets: Vec<String>,
    pub reference: Option<String>,
    pub frames: Option<String>,
    pub method: Option<String>,
    pub max_side: Option<usize>,
    /// Read the session's files through these paths (`motion index`; see `validate::Opts`).
    pub pinned: Option<super::validate::Pinned>,
}

fn r3(x: f64) -> f64 {
    ((x * 1000.0).round() / 1000.0) + 0.0
}
fn r4(x: f64) -> f64 {
    ((x * 10000.0).round() / 10000.0) + 0.0
}
fn r6(x: f64) -> f64 {
    ((x * 1e6).round() / 1e6) + 0.0
}
fn rbox(b: [f64; 4]) -> Value {
    json!([r3(b[0]), r3(b[1]), r3(b[2]), r3(b[3])])
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    Visible,
    Partly,
    Hidden,
    Outside,
    Ambiguous,
    Unknown,
    Ended,
    /// Inside a dissolve: the picture blends two others, so no frame is an observation.
    InTransition,
    /// The region's appearance is back, but whether it is the region could not be checked: a
    /// whole-picture scan for look-alikes could not be made (see [`Miss`]). Not an observation.
    Unverified,
}

/// A region's scan allowance left (template samples), and the scans made, their work, and the
/// scans not made by cause.
#[derive(Default)]
struct ScanBudget {
    allow: f64,
    made: u64,
    work: f64,
    missed: [u64; 3],
}

/// Why a whole-picture scan for look-alikes was not made.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Miss {
    /// The region's scan allowance did not cover the scan's work (it refills with the frames).
    Allowance,
    /// The coarse scan found SCAN_PEAKS peaks or more: it cannot single out the matches.
    Saturated,
    /// No pyramid level gives a usable template (too small or too flat a region).
    NoTemplate,
}

impl Miss {
    fn code(self) -> &'static str {
        match self {
            Miss::Allowance => "scan_allowance_spent",
            Miss::Saturated => "scan_saturated",
            Miss::NoTemplate => "no_scan_template",
        }
    }
    fn why(self) -> &'static str {
        match self {
            Miss::Allowance => "the region's allowance for whole-picture scans did not cover a scan (it refills with the frames analysed)",
            Miss::Saturated => "the whole-picture scan found too many look-alike places to single out the matches",
            Miss::NoTemplate => "the region is too small or too flat for a whole-picture scan",
        }
    }
}

impl St {
    fn name(self) -> &'static str {
        match self {
            St::Visible => "visible",
            St::Partly => "partly_visible",
            St::Hidden => "hidden",
            St::Outside => "outside",
            St::Ambiguous => "ambiguous_identity",
            St::Unknown => "unknown",
            St::Ended => "ended",
            St::InTransition => "in_transition",
            St::Unverified => "identity_unverified",
        }
    }
    fn observed(self) -> bool {
        matches!(self, St::Visible | St::Partly)
    }
}

/// One region at one frame.
#[derive(Clone)]
struct FrameRec {
    st: St,
    vis: f64,
    in_frame: f64,
    /// The box used at this frame, media pixels; how it got there.
    bx: [f64; 4],
    how: &'static str,
    box_mean: f64,
    ring_mean: f64,
    /// Luma standard deviation over the box and over its ring.
    box_sd: f64,
    ring_sd: f64,
    border: f64,
    ring_change: Option<f64>,
    /// Re-detection at this frame: evidence.
    redetect: Option<Value>,
    /// Standard error of the box centre (media pixels): the translation errors accumulated since
    /// the box was given or taken up again, plus half a pixel for the box's own rounding.
    pos_se: f64,
}

/// One region over the pair (k, k + 1).
#[derive(Clone, Default)]
struct PairRec {
    status: &'static str,
    reasons: Vec<&'static str>,
    /// Displacement of the box centre, media pixels; scale and its standard error.
    d: Option<[f64; 2]>,
    scale: Option<(f64, f64)>,
    t_se: Option<f64>,
    /// Global displacement predicted at the region's centre and the global scale, when the
    /// global motion is measured.
    g: Option<[f64; 2]>,
    gscale: Option<f64>,
    confidence: f64,
}

/// The picture over the pair (k, k + 1).
#[derive(Clone, Default)]
struct GlobalPair {
    status: &'static str,
    reasons: Vec<&'static str>,
    /// Displacement at the centre and scale, media pixels.
    d: Option<[f64; 2]>,
    scale: Option<f64>,
    ncc: Option<f64>,
    cut: bool,
    long: bool,
    /// Shares of the picture (thumbnail) that became brighter, and darker, by 4 luma or more.
    brighter: f64,
    darker: f64,
}

/// A re-detection template: the region's first appearance sampled on a grid at one pyramid
/// level.
struct Template {
    level: usize,
    /// Grid size and the box size it spans, working pixels.
    gw: usize,
    gh: usize,
    size: [f64; 2],
    vals: Vec<f32>,
}

impl Template {
    fn new(f: &Frame, b: &WBox) -> Option<Template> {
        let side = b.w().min(b.h());
        let mut level = 0;
        while level + 1 < f.levels.len() && side / (1 << (level + 1)) as f64 >= 8.0 && b.w().max(b.h()) / (1 << level) as f64 > 16.0 {
            level += 1;
        }
        Template::at_level(f, b, level)
    }

    /// The template for a scan of the whole picture: at the coarsest level where the box's shorter
    /// side keeps 8 samples, or as coarse as 4 samples when the picture would otherwise hold more
    /// than SCAN_POSITIONS places; `None` when no level fits (the scan is then not possible).
    fn for_scan(f: &Frame, b: &WBox) -> Option<Template> {
        let side = b.w().min(b.h());
        let places = |l: usize| (f.levels[l].w * f.levels[l].h) as f64;
        let mut level = 0;
        while level + 1 < f.levels.len() && side / (1 << (level + 1)) as f64 >= 8.0 {
            level += 1;
        }
        while places(level) > SCAN_POSITIONS as f64 && level + 1 < f.levels.len() && side / (1 << (level + 1)) as f64 >= 4.0 {
            level += 1;
        }
        if places(level) > SCAN_POSITIONS as f64 {
            return None;
        }
        Template::at_level(f, b, level)
    }

    fn at_level(f: &Frame, b: &WBox, level: usize) -> Option<Template> {
        let k = (1 << level) as f64;
        // At most 16 by 16 samples, whatever the box's shape: the cost of a search is bounded.
        let (gw, gh) = (((b.w() / k).round() as usize).clamp(4, TEMPLATE_SIDE), ((b.h() / k).round() as usize).clamp(4, TEMPLATE_SIDE));
        let p = &f.levels[level];
        let mut vals = Vec::with_capacity(gw * gh);
        for j in 0..gh {
            for i in 0..gw {
                let x = b.x0 + (i as f64 + 0.5) * b.w() / gw as f64;
                let y = b.y0 + (j as f64 + 0.5) * b.h() / gh as f64;
                vals.push(p.sample((x / k) as f32, (y / k) as f32));
            }
        }
        normalize(&mut vals)?;
        Some(Template { level, gw, gh, size: [b.w(), b.h()], vals })
    }

    /// Correlation of the template with the box of centre `c` and scale `s` (working pixels).
    fn at(&self, p: &Plane, c: [f64; 2], s: f64, buf: &mut Vec<f32>) -> Option<f64> {
        let k = (1 << self.level) as f64;
        let (w, h) = (self.size[0] * s, self.size[1] * s);
        let (x0, y0) = (c[0] - w / 2.0, c[1] - h / 2.0);
        if x0 < 0.0 || y0 < 0.0 || (x0 + w) / k > (p.w - 1) as f64 || (y0 + h) / k > (p.h - 1) as f64 {
            return None;
        }
        buf.clear();
        for j in 0..self.gh {
            for i in 0..self.gw {
                let x = x0 + (i as f64 + 0.5) * w / self.gw as f64;
                let y = y0 + (j as f64 + 0.5) * h / self.gh as f64;
                buf.push(p.sample((x / k) as f32, (y / k) as f32));
            }
        }
        normalize(buf)?;
        Some(buf.iter().zip(&self.vals).map(|(a, b)| (a * b) as f64).sum())
    }

    /// Every place of the picture, at stride 1 of this template's level, at the scales `s0` x
    /// {0.9, 1, 1.12}: local maxima with a correlation of at least SCAN_NCC, strongest first, at
    /// most SCAN_PEAKS, kept at least half the box's shorter side apart: (centre, scale, ncc).
    fn scan(&self, f: &Frame, s0: f64) -> Vec<([f64; 2], f64, f64)> {
        let p = &f.levels[self.level];
        let k = (1 << self.level) as f64;
        let mut buf = Vec::with_capacity(self.gw * self.gh);
        let mut all = vec![];
        for y in 0..p.h {
            for x in 0..p.w {
                let q = [x as f64 * k, y as f64 * k];
                let mut best: Option<(f64, f64)> = None;
                for m in [0.9, 1.0, 1.12] {
                    if let Some(v) = self.at(p, q, s0 * m, &mut buf) {
                        if best.is_none_or(|b| v > b.1) {
                            best = Some((s0 * m, v));
                        }
                    }
                }
                if let Some((s, v)) = best.filter(|b| b.1 >= SCAN_NCC) {
                    all.push((q, s, v));
                }
            }
        }
        all.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0[1].total_cmp(&b.0[1])).then(a.0[0].total_cmp(&b.0[0])));
        let sep = 0.5 * s0 * self.size[0].min(self.size[1]);
        let mut peaks: Vec<([f64; 2], f64, f64)> = vec![];
        for m in all {
            if peaks.iter().all(|p| (p.0[0] - m.0[0]).hypot(p.0[1] - m.0[1]) > sep) {
                peaks.push(m);
                if peaks.len() >= SCAN_PEAKS {
                    break;
                }
            }
        }
        peaks
    }

    /// The work of a scan of `f`: places of its level x 3 sizes x template samples.
    fn scan_work(&self, f: &Frame) -> f64 {
        let p = &f.levels[self.level];
        (p.w * p.h * 3 * self.gw * self.gh) as f64
    }

    /// Matches around `c` within `radius` (working pixels), the best per place over the scales,
    /// strongest first, kept at least 0.6 template sides apart: (centre, scale, correlation).
    fn search(&self, f: &Frame, c: [f64; 2], radius: f64) -> Vec<([f64; 2], f64, f64)> {
        let p = &f.levels[self.level];
        let k = (1 << self.level) as f64;
        let mut buf = Vec::with_capacity(self.gw * self.gh);
        let mut all = vec![];
        let (cx0, cy0) = (((c[0] - radius) / k).floor().max(0.0) as i64, ((c[1] - radius) / k).floor().max(0.0) as i64);
        let (cx1, cy1) = (((c[0] + radius) / k).ceil().min(p.w as f64 - 1.0) as i64, ((c[1] + radius) / k).ceil().min(p.h as f64 - 1.0) as i64);
        // At most SEARCH_POSITIONS places: a coarser stride over a large area, refined below.
        let count = ((cx1 - cx0 + 1).max(0) * (cy1 - cy0 + 1).max(0)) as f64;
        let stride = (count / SEARCH_POSITIONS as f64).sqrt().ceil().max(1.0) as i64;
        for y in (cy0..=cy1).step_by(stride as usize) {
            for x in (cx0..=cx1).step_by(stride as usize) {
                let q = [x as f64 * k, y as f64 * k];
                let mut best: Option<(f64, f64)> = None;
                for &s in &REDETECT_SCALES {
                    if let Some(v) = self.at(p, q, s, &mut buf) {
                        if best.is_none_or(|b| v > b.1) {
                            best = Some((s, v));
                        }
                    }
                }
                if let Some((s, v)) = best {
                    if v >= 0.5 {
                        all.push((q, s, v));
                    }
                }
            }
        }
        all.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0[1].total_cmp(&b.0[1])).then(a.0[0].total_cmp(&b.0[0])));
        let sep = 0.6 * self.size[0].min(self.size[1]);
        let mut peaks: Vec<([f64; 2], f64, f64)> = vec![];
        for m in all {
            if peaks.iter().all(|p| (p.0[0] - m.0[0]).hypot(p.0[1] - m.0[1]) > sep) {
                // Refine at every place of this level within the stride, then half a pixel either
                // side.
                let mut best = m;
                for dy in -(stride - 1)..stride {
                    for dx in -(stride - 1)..stride {
                        let q = [m.0[0] + dx as f64 * k, m.0[1] + dy as f64 * k];
                        if let Some(v) = self.at(p, q, m.1, &mut buf) {
                            if v > best.2 {
                                best = (q, m.1, v);
                            }
                        }
                    }
                }
                let m = best;
                for dy in [-0.5, 0.0, 0.5] {
                    for dx in [-0.5, 0.0, 0.5] {
                        let q = [m.0[0] + dx * k, m.0[1] + dy * k];
                        if let Some(v) = self.at(p, q, m.1, &mut buf) {
                            if v > best.2 {
                                best = (q, m.1, v);
                            }
                        }
                    }
                }
                peaks.push(best);
                if peaks.len() >= 8 {
                    break;
                }
            }
        }
        peaks
    }
}

fn normalize(v: &mut [f32]) -> Option<()> {
    let n = v.len() as f32;
    let mean = v.iter().sum::<f32>() / n;
    let mut ss = 0.0;
    for x in v.iter_mut() {
        *x -= mean;
        ss += *x * *x;
    }
    let norm = ss.sqrt();
    if norm < 1e-3 * n.sqrt() * 4.0 {
        return None;
    }
    for x in v.iter_mut() {
        *x /= norm;
    }
    Some(())
}

struct RegionState {
    spec: Spec,
    target: Option<String>,
    bx: WBox,
    reference: Option<Reference>,
    template: Option<Template>,
    lost: bool,
    lost_since: usize,
    ended: Option<&'static str>,
    /// Places where the region's appearance was also found when it was lost: other objects.
    competitors: Vec<[f64; 2]>,
    /// The template for scans of the whole picture, and why the scan at the last loss was not
    /// made (`None`: it was made).
    scan_t: Option<Template>,
    loss_miss: Option<Miss>,
    scan: ScanBudget,
    frames: Vec<FrameRec>,
    pairs: Vec<PairRec>,
    /// Pieces: (first frame index, start reason, identity evidence).
    starts: Vec<(usize, &'static str, Value)>,
    /// Accumulated squared translation standard error of the box since it was given or taken up.
    se2: f64,
}

/// A blend found between two frames: a dissolve or a fade.
struct Transition {
    kind: &'static str,
    a: usize,
    b: usize,
    /// Frames apart over which its run was found (1 or SLOW_LAG).
    lag: usize,
    residual: f64,
    /// Blend weights of the frames fitted between the endpoints (all of them, or a thinned set
    /// for a long blend): (frame, weight).
    alphas: Vec<(usize, f64)>,
    /// The share of the picture that changes between the endpoints (4 luma or more), and the box
    /// that holds it (working pixels).
    changed: f64,
    changed_box: WBox,
}

impl Transition {
    /// Whether the blend covers working box `b`.
    fn covers(&self, b: &WBox) -> bool {
        self.kind == "dissolve"
            || (self.kind == "partial_blend"
                && b.x0 < self.changed_box.x1
                && self.changed_box.x0 < b.x1
                && b.y0 < self.changed_box.y1
                && self.changed_box.y0 < b.y1)
    }
}

/// Mean and standard deviation of a plane over a box (working pixels), and over the ring around
/// it (the box grown by half its size, minus the box), both clipped to the picture:
/// (box mean, ring mean, box sd, ring sd).
fn box_and_ring(p: &Plane, b: &WBox) -> (f64, f64, f64, f64) {
    let clip = |x: f64, n: usize| x.round().clamp(0.0, n as f64) as usize;
    let (x0, x1, y0, y1) = (clip(b.x0 + 0.5, p.w), clip(b.x1 + 0.5, p.w), clip(b.y0 + 0.5, p.h), clip(b.y1 + 0.5, p.h));
    let (gw, gh) = (b.w() * 0.25, b.h() * 0.25);
    let (ox0, ox1, oy0, oy1) = (clip(b.x0 + 0.5 - gw, p.w), clip(b.x1 + 0.5 + gw, p.w), clip(b.y0 + 0.5 - gh, p.h), clip(b.y1 + 0.5 + gh, p.h));
    let (mut sb, mut qb, mut nb, mut sr, mut qr, mut nr) = (0.0, 0.0, 0usize, 0.0, 0.0, 0usize);
    for y in oy0..oy1 {
        for x in ox0..ox1 {
            let v = p.px[y * p.w + x] as f64;
            if (x0..x1).contains(&x) && (y0..y1).contains(&y) {
                sb += v;
                qb += v * v;
                nb += 1;
            } else {
                sr += v;
                qr += v * v;
                nr += 1;
            }
        }
    }
    let stat = |s: f64, q: f64, n: usize| if n > 0 { (s / n as f64, (q / n as f64 - (s / n as f64).powi(2)).max(0.0).sqrt()) } else { (f64::NAN, f64::NAN) };
    let ((bm, bsd), (rm, rsd)) = (stat(sb, qb, nb), stat(sr, qr, nr));
    (bm, rm, bsd, rsd)
}

/// How strongly a box's outline is an edge: the mean absolute difference across the outline (1 px
/// either side) over the same difference 4 px inside and 4 px outside it. A layer's edge, two
/// unrelated contents meeting, gives a high value; one texture running across gives about 1. The
/// best of the outline and the outline moved 1 px either way.
fn border_contrast(p: &Plane, b: &WBox) -> f64 {
    let mut best: f64 = 0.0;
    for off in [-1.0, 0.0, 1.0] {
        let bb = WBox { x0: b.x0 - off, y0: b.y0 - off, x1: b.x1 + off, y1: b.y1 + off };
        let (mut cross, mut within, mut n) = (0.0, 0.0, 0usize);
        let mut edge = |e: [f32; 2], nm: [f32; 2]| {
            let q = |d: f32| [e[0] + nm[0] * d, e[1] + nm[1] * d];
            let pts = [q(-5.0), q(-3.0), q(-1.0), q(1.0), q(3.0), q(5.0)];
            if pts.iter().any(|pt| pt[0] < 0.0 || pt[1] < 0.0 || pt[0] > (p.w - 1) as f32 || pt[1] > (p.h - 1) as f32) {
                return;
            }
            let v: Vec<f32> = pts.iter().map(|pt| p.sample(pt[0], pt[1])).collect();
            cross += (v[3] - v[2]).abs() as f64;
            within += ((v[1] - v[0]).abs() + (v[5] - v[4]).abs()) as f64 / 2.0;
            n += 1;
        };
        let steps = |a: f64, z: f64| {
            let n = (z - a).floor().max(1.0) as usize;
            (0..n).map(move |i| a + (i as f64 + 0.5) * (z - a) / n as f64)
        };
        for x in steps(bb.x0 + 2.0, bb.x1 - 2.0) {
            edge([x as f32, bb.y0 as f32], [0.0, -1.0]);
            edge([x as f32, bb.y1 as f32], [0.0, 1.0]);
        }
        for y in steps(bb.y0 + 2.0, bb.y1 - 2.0) {
            edge([bb.x0 as f32, y as f32], [-1.0, 0.0]);
            edge([bb.x1 as f32, y as f32], [1.0, 0.0]);
        }
        if n >= 8 {
            best = best.max((cross / n as f64) / (within / n as f64).max(1.0));
        }
    }
    best
}

/// The share of the ring around `b` whose pixels changed by RING_PIXEL or more from `a` to `f`,
/// after the picture's own motion `g` (working pixels: a point p of `a` is at g(p) on `f`).
fn ring_change(a: &Plane, f: &Plane, b: &WBox, g: Option<estimate::Sim>) -> Option<f64> {
    let (gw, gh) = (b.w() * 0.25, b.h() * 0.25);
    let (ox0, ox1, oy0, oy1) = (b.x0 - gw, b.x1 + gw, b.y0 - gh, b.y1 + gh);
    let (mut n, mut ch) = (0usize, 0usize);
    let step = ((b.w().min(b.h())) / 12.0).max(1.0);
    let mut y = oy0;
    while y <= oy1 {
        let mut x = ox0;
        while x <= ox1 {
            let inside = x >= b.x0 && x <= b.x1 && y >= b.y0 && y <= b.y1;
            if !inside && x >= 0.0 && y >= 0.0 && x <= (f.w - 1) as f64 && y <= (f.h - 1) as f64 {
                // Where this point of `f` was on `a`.
                let q = match g {
                    Some(m) => [(x - m.t[0]) / m.s, (y - m.t[1]) / m.s],
                    None => [x, y],
                };
                if q[0] >= 0.0 && q[1] >= 0.0 && q[0] <= (a.w - 1) as f64 && q[1] <= (a.h - 1) as f64 {
                    n += 1;
                    if (f.sample(x as f32, y as f32) - a.sample(q[0] as f32, q[1] as f32)).abs() >= RING_PIXEL {
                        ch += 1;
                    }
                }
            }
            x += step;
        }
        y += step;
    }
    (n >= 8).then(|| ch as f64 / n as f64)
}

fn thumb(p: &Plane) -> (usize, usize, Vec<f32>) {
    let k = (p.w.max(p.h) as f64 / THUMB_SIDE as f64).max(1.0);
    let (tw, th) = (((p.w as f64 / k).round() as usize).max(4), ((p.h as f64 / k).round() as usize).max(4));
    let mut out = vec![0f32; tw * th];
    for j in 0..th {
        let (y0, y1) = (j * p.h / th, ((j + 1) * p.h / th).max(j * p.h / th + 1));
        for i in 0..tw {
            let (x0, x1) = (i * p.w / tw, ((i + 1) * p.w / tw).max(i * p.w / tw + 1));
            let mut s = 0.0;
            for y in y0..y1 {
                for x in x0..x1 {
                    s += p.px[y * p.w + x];
                }
            }
            out[j * tw + i] = s / ((y1 - y0) * (x1 - x0)) as f32;
        }
    }
    (tw, th, out)
}

fn ncc(a: &[f32], b: &[f32]) -> Option<f64> {
    let n = a.len().min(b.len());
    if n < 16 {
        return None;
    }
    let (ma, mb) = (a.iter().map(|&x| x as f64).sum::<f64>() / n as f64, b.iter().map(|&x| x as f64).sum::<f64>() / n as f64);
    let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
    for i in 0..n {
        let (x, y) = (a[i] as f64 - ma, b[i] as f64 - mb);
        sab += x * y;
        saa += x * x;
        sbb += y * y;
    }
    if saa < 1e-6 || sbb < 1e-6 {
        return None;
    }
    Some(sab / (saa * sbb).sqrt())
}

/// How well `b` is a brightness change of `a` (`b = gain * a + offset`), over the 90 % of pixels
/// that fit best (an object moving during a fade is left out): the correlation of the two there.
fn gain_fit(a: &[f32], b: &[f32]) -> Option<f64> {
    let fit = |idx: &[usize]| -> Option<(f64, f64)> {
        let n = idx.len() as f64;
        let (ma, mb) = (idx.iter().map(|&i| a[i] as f64).sum::<f64>() / n, idx.iter().map(|&i| b[i] as f64).sum::<f64>() / n);
        let (mut sab, mut saa) = (0.0, 0.0);
        for &i in idx {
            sab += (a[i] as f64 - ma) * (b[i] as f64 - mb);
            saa += (a[i] as f64 - ma).powi(2);
        }
        (saa > 1e-6).then(|| (sab / saa, mb - sab / saa * ma))
    };
    let all: Vec<usize> = (0..a.len().min(b.len())).collect();
    let (g, o) = fit(&all)?;
    let mut res: Vec<(f64, usize)> = all.iter().map(|&i| ((b[i] as f64 - g * a[i] as f64 - o).abs(), i)).collect();
    res.sort_by(|x, y| x.0.total_cmp(&y.0));
    let keep: Vec<usize> = res[..(res.len() * 9 / 10).max(16)].iter().map(|x| x.1).collect();
    let (ka, kb): (Vec<f32>, Vec<f32>) = keep.iter().map(|&i| (a[i], b[i])).unzip();
    ncc(&ka, &kb)
}

struct Thumbs {
    tw: usize,
    th: usize,
    /// Working pixels per thumbnail pixel.
    k: [f64; 2],
    ring: VecDeque<(usize, Vec<f32>)>,
    means: Vec<f64>,
    /// Blend runs over frames 1 and SLOW_LAG apart.
    runs: [BlendRun; 2],
    /// Frames that start a cut (pair k: frames k - 1, k).
    cuts: Vec<usize>,
    transitions: Vec<Transition>,
}

/// A run of parallel changes between frames `lag` apart: the change of the last pair, the run's
/// first and last pair (pair k: frames k - lag, k), and its thumbnails from frame first - lag on
/// (thinned to RUN_STORE, the first and the last always kept).
struct BlendRun {
    lag: usize,
    prev_diff: Option<Vec<f32>>,
    span: Option<(usize, usize)>,
    store: Vec<(usize, Vec<f32>)>,
}

impl BlendRun {
    fn new(lag: usize) -> Self {
        BlendRun { lag, prev_diff: None, span: None, store: vec![] }
    }

    fn keep(&mut self, d: usize, t: &[f32]) {
        self.store.push((d, t.to_vec()));
        if self.store.len() > RUN_STORE {
            let n = self.store.len();
            let old = std::mem::take(&mut self.store);
            self.store = old.into_iter().enumerate().filter(|(i, _)| *i == 0 || i % 2 == 0 || *i == n - 1).map(|x| x.1).collect();
        }
    }
}

impl Thumbs {
    fn get(&self, k: usize) -> Option<&Vec<f32>> {
        self.ring.iter().find(|x| x.0 == k).map(|x| &x.1)
    }

    /// The thumbnail of frame `k - 1` moved by the picture's motion `g` (working pixels), sampled
    /// where frame `k`'s pixels came from; the pairs of values that exist on both.
    fn compensated(&self, prev: &[f32], now: &[f32], g: Option<estimate::Sim>) -> (Vec<f32>, Vec<f32>) {
        let Some(m) = g else { return (prev.to_vec(), now.to_vec()) };
        let p = Plane { w: self.tw, h: self.th, px: prev.to_vec() };
        let (mut a, mut b) = (vec![], vec![]);
        for j in 0..self.th {
            for i in 0..self.tw {
                let (x, y) = ((i as f64 + 0.5) * self.k[0] - 0.5, (j as f64 + 0.5) * self.k[1] - 0.5);
                let q = [(x - m.t[0]) / m.s, (y - m.t[1]) / m.s];
                let (ti, tj) = ((q[0] + 0.5) / self.k[0] - 0.5, (q[1] + 0.5) / self.k[1] - 0.5);
                if ti >= 0.0 && tj >= 0.0 && ti <= (self.tw - 1) as f64 && tj <= (self.th - 1) as f64 {
                    a.push(p.sample(ti as f32, tj as f32));
                    b.push(now[j * self.tw + i]);
                }
            }
        }
        (a, b)
    }

    /// Closes run `ri` of parallel changes and keeps it when the frames between its endpoints
    /// are their blend.
    fn close_run(&mut self, ri: usize) {
        let run = &mut self.runs[ri];
        let lag = run.lag;
        let store = std::mem::take(&mut run.store);
        let Some((first, last)) = run.span.take() else { return };
        if last < first + 1 || store.len() < 3 {
            return;
        }
        let (a, b) = (first - lag, last);
        // A cut inside is not a blend.
        if self.cuts.iter().any(|&c| c > a && c <= b) {
            return;
        }
        let (fa, fb) = (&store[0].1, &store[store.len() - 1].1);
        let delta: Vec<f64> = fa.iter().zip(fb).map(|(x, y)| (*y - *x) as f64).collect();
        let nd2: f64 = delta.iter().map(|x| x * x).sum();
        if nd2 <= 0.0 {
            return;
        }
        let spread = delta.iter().filter(|x| x.abs() >= 10.0).count() as f64 / delta.len() as f64;
        if spread < BLEND_SPREAD {
            return;
        }
        let mut alphas = vec![];
        let mut worst: f64 = 0.0;
        for (k, x) in &store[1..store.len() - 1] {
            let xa: Vec<f64> = x.iter().zip(fa).map(|(p, q)| (*p - *q) as f64).collect();
            let al = xa.iter().zip(&delta).map(|(p, q)| p * q).sum::<f64>() / nd2;
            // The residual over the 90 % best-fitting pixels: an object moving during a blend is a
            // local departure, not the end of the blend.
            let mut r2: Vec<f64> = xa.iter().zip(&delta).map(|(p, q)| (p - al * q).powi(2)).collect();
            r2.sort_by(|a, b| a.total_cmp(b));
            let keep = (r2.len() * 9 / 10).max(1);
            let res = (r2[..keep].iter().sum::<f64>() / keep as f64).sqrt() / (nd2 / delta.len() as f64).sqrt();
            worst = worst.max(res);
            alphas.push((*k, al));
        }
        let monotone = alphas.windows(2).all(|w| w[1].1 >= w[0].1 - 0.1);
        if worst > BLEND_RESIDUAL || !monotone || alphas.first().is_some_and(|x| x.1 < -0.05) || alphas.last().is_some_and(|x| x.1 > 1.05) {
            return;
        }
        // The blend's own endpoints: frames still at a weight of about 0 or 1 are outside it.
        let a2 = alphas.iter().take_while(|x| x.1 <= BLEND_EDGE).last().map_or(a, |x| x.0);
        let b2 = alphas.iter().find(|x| x.1 >= 1.0 - BLEND_EDGE).map_or(b, |x| x.0);
        let inner: Vec<(usize, f64)> = alphas.iter().copied().filter(|x| x.0 > a2 && x.0 < b2).collect();
        // A step, not a blend: nothing between the endpoints, or (frames SLOW_LAG apart, where
        // a step of brightness or a moving object can pass for a run) most of the change between
        // two consecutive frames.
        let jumps = || {
            let w: Vec<f64> = std::iter::once(0.0).chain(inner.iter().map(|x| x.1)).chain(std::iter::once(1.0)).collect();
            w.windows(2).any(|p| p[1] - p[0] > BLEND_STEP_MAX)
        };
        if inner.is_empty() || (lag > 1 && jumps()) {
            return;
        }
        // Where the picture changes: all of it (a dissolve), or a part (an overlay fading in or out).
        let (mut x0, mut y0, mut x1, mut y1, mut m) = (usize::MAX, usize::MAX, 0, 0, 0usize);
        for (i, d) in delta.iter().enumerate() {
            if d.abs() >= 4.0 {
                let (x, y) = (i % self.tw, i / self.tw);
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
                m += 1;
            }
        }
        let changed = m as f64 / delta.len() as f64;
        let changed_box =
            WBox { x0: x0 as f64 * self.k[0] - 0.5, y0: y0 as f64 * self.k[1] - 0.5, x1: x1 as f64 * self.k[0] - 0.5, y1: y1 as f64 * self.k[1] - 0.5 };
        let kind = if gain_fit(fa, fb).is_some_and(|c| c >= FADE_NCC) {
            "fade"
        } else if changed >= DISSOLVE_SHARE {
            "dissolve"
        } else {
            "partial_blend"
        };
        self.transitions.push(Transition { kind, a: a2, b: b2, lag, residual: worst, alphas: inner, changed, changed_box });
    }

    /// Frame `d`'s thumbnail `t` against the one `lag` frames before it, for run `ri`.
    fn step(&mut self, ri: usize, d: usize, t: &[f32]) {
        let lag = self.runs[ri].lag;
        let back = d.checked_sub(lag).and_then(|b| self.get(b).cloned());
        let Some(pt) = back else {
            self.close_run(ri);
            self.runs[ri].prev_diff = None;
            return;
        };
        let diff: Vec<f32> = t.iter().zip(&pt).map(|(x, y)| x - y).collect();
        let rms = (diff.iter().map(|x| (x * x) as f64).sum::<f64>() / diff.len().max(1) as f64).sqrt();
        // Parallel changes, over the pixels that change least: an object moving during a
        // blend changes a few pixels a lot, and is left out.
        let parallel = self.runs[ri].prev_diff.as_ref().is_some_and(|p| {
            let cut_at = |v: &[f32]| {
                let mut a: Vec<f32> = v.iter().map(|x| x.abs()).collect();
                a.sort_by(|x, y| x.total_cmp(y));
                a[(a.len() * 9 / 10).min(a.len() - 1)]
            };
            let (cp, cd) = (cut_at(p), cut_at(&diff));
            let (dot, na, nb) = p
                .iter()
                .zip(&diff)
                .filter(|(x, y)| x.abs() <= cp && y.abs() <= cd)
                .fold((0.0, 0.0, 0.0), |s, (x, y)| (s.0 + (*x * *y) as f64, s.1 + (*x * *x) as f64, s.2 + (*y * *y) as f64));
            na > 0.0 && nb > 0.0 && dot / (na * nb).sqrt() >= BLEND_COS
        });
        // A transition changes most of the picture: a moving object changes a part only.
        let spread = diff.iter().filter(|x| x.abs() >= 1.0).count() as f64 / diff.len().max(1) as f64;
        let cut_in = self.cuts.iter().any(|&c| c > d - lag && c <= d);
        if rms >= BLEND_RMS && spread >= 0.5 && !cut_in {
            match self.runs[ri].span {
                Some((s, _)) if parallel => {
                    self.runs[ri].span = Some((s, d));
                    self.runs[ri].keep(d, t);
                }
                _ => {
                    self.close_run(ri);
                    self.runs[ri].span = Some((d, d));
                    let held: Vec<(usize, Vec<f32>)> = self.ring.iter().filter(|x| x.0 >= d - lag && x.0 < d).cloned().collect();
                    for (k, x) in held {
                        self.runs[ri].keep(k, &x);
                    }
                    self.runs[ri].keep(d, t);
                }
            }
        } else {
            self.close_run(ri);
        }
        self.runs[ri].prev_diff = Some(diff);
    }

    /// Closes both runs, and drops a run over frames SLOW_LAG apart that overlaps one found over
    /// consecutive frames.
    fn finish(&mut self) {
        self.close_run(0);
        self.close_run(1);
        let fast: Vec<(usize, usize)> = self.transitions.iter().filter(|t| t.lag == 1).map(|t| (t.a, t.b)).collect();
        self.transitions.retain(|t| t.lag == 1 || !fast.iter().any(|&(a, b)| t.a < b && a < t.b));
        self.transitions.sort_by_key(|t| (t.a, t.b));
    }
}

/// Reads a session (or a video) and tracks its regions. Returns (report, valid).
pub fn track(o: &Opts) -> Result<(Value, bool)> {
    let method = match o.method.as_deref() {
        None => estimate::DEFAULT_METHOD,
        Some(m) => Method::parse(m).ok_or_else(|| UsageError(format!("--method `{}`: block or flow", super::quote(m))))?,
    };
    let max_side = o.max_side.unwrap_or(regions::DEFAULT_MAX_SIDE);
    if !(regions::MAX_SIDE_RANGE.0..=regions::MAX_SIDE_RANGE.1).contains(&max_side) {
        return Err(UsageError(format!("--max-side {max_side}: from {} to {}", regions::MAX_SIDE_RANGE.0, regions::MAX_SIDE_RANGE.1)).into());
    }
    if o.targets.is_empty() {
        return Err(UsageError("give at least one --target region".into()).into());
    }
    if o.targets.len() > regions::MAX_TARGETS {
        return Err(UsageError(format!("at most {} --target regions (and one --reference)", regions::MAX_TARGETS)).into());
    }
    let l = validate::load_full(&validate::Opts { input: o.input.clone(), media: o.media.clone(), timeline: false, pinned: o.pinned.clone() }, false, true)?;
    let Loaded { report: vr, valid, manifest: m, video, media_path, sequence, bare, trace: tr, .. } = l;
    let session = json!({"valid": valid, "errors": vr["errors"], "warnings": vr["warnings"], "issue_counts": vr["issue_counts"]});
    let manifest_regions = (!bare).then(|| m.echo.get("regions").and_then(Value::as_array).cloned().unwrap_or_default());
    let mut specs = vec![];
    for (i, t) in o.targets.iter().enumerate() {
        specs.push(regions::parse_spec(t, "target", i, manifest_regions.as_ref())?);
    }
    if let Some(r) = &o.reference {
        specs.push(regions::parse_spec(r, "reference", 0, manifest_regions.as_ref())?);
    }
    for (i, s) in specs.iter().enumerate() {
        if specs[..i].iter().any(|p| p.id == s.id) {
            return Err(UsageError(format!("region `{}` is given twice", super::quote(&s.id))).into());
        }
    }
    let head = |valid: bool| {
        json!({
            "retina_motion": SCHEMA,
            "preview": "development preview of Retina Motion RM-04; not part of a release",
            "command": "motion track",
            "report_version": REPORT_VERSION,
            "valid": valid,
            "input": {"kind": if bare { "bare_video" } else { "session" }, "session": vr["input"]["session"]},
            "mode": vr["mode"],
            "session": session,
        })
    };
    if sequence.is_some() {
        return Err(anyhow!("motion track decodes videos only; the session's media is an image sequence"));
    }
    if !valid {
        let mut r = head(false);
        r["measured"] = json!(false);
        r["why"] = json!("the session is invalid: nothing is measured");
        return Ok((r, false));
    }
    let (Some(tv), Some(path)) = (video, media_path) else {
        return Err(UsageError("motion track needs a video: the session names no media (pair one with --media)".into()).into());
    };
    let mut v = crate::media::decode::Video::open(&path).with_context(|| format!("cannot decode {}", path.display()))?;
    if v.frames() != tv.frames.len() {
        return Err(anyhow!("the decoder sees {} frames and the timestamps {}", v.frames(), tv.frames.len()));
    }
    let (mw, mh) = (v.width as usize, v.height as usize);
    for s in &specs {
        let b = s.bx;
        if b[2] < regions::MIN_REGION_PX || b[3] < regions::MIN_REGION_PX {
            return Err(UsageError(format!(
                "region `{}` is {}x{}: at least {}x{} media pixels",
                super::quote(&s.id),
                b[2],
                b[3],
                regions::MIN_REGION_PX,
                regions::MIN_REGION_PX
            ))
            .into());
        }
        if b[0] < 0.0 || b[1] < 0.0 || b[0] + b[2] > mw as f64 || b[1] + b[3] > mh as f64 {
            return Err(
                UsageError(format!("region `{}` [{}, {}, {}, {}] reaches outside the {mw}x{mh} picture", super::quote(&s.id), b[0], b[1], b[2], b[3])).into()
            );
        }
    }
    let total = v.frames();
    let (first, end) = match &o.frames {
        Some(f) => regions::parse_frames(f, total)?,
        None => (0, total),
    };
    if end - first > MAX_FRAMES {
        return Err(UsageError(format!("{} frames: at most {MAX_FRAMES} per run; choose a range with --frames FIRST..END", end - first)).into());
    }
    let k = (max_side as f64 / mw.max(mh) as f64).min(1.0);
    let (ww, wh) = if k < 1.0 { (((mw as f64 * k).round() as usize).max(16), ((mh as f64 * k).round() as usize).max(16)) } else { (mw, mh) };
    let sc = Scale { fx: mw as f64 / ww as f64, fy: mh as f64 / wh as f64 };
    for s in &specs {
        let wb = sc.to_working(s.bx);
        if wb.w() < regions::MIN_WORKING_REGION_PX || wb.h() < regions::MIN_WORKING_REGION_PX {
            return Err(UsageError(format!(
                "region `{}` is under {} pixels at the working size {ww}x{wh}: raise --max-side",
                super::quote(&s.id),
                regions::MIN_WORKING_REGION_PX
            ))
            .into());
        }
    }
    let levels = estimate::levels_for(ww, wh);
    let tick = tv.tb.0 as f64 / tv.tb.1 as f64;
    let pts: Vec<i64> = tv.frames.iter().map(|f| f.pts).collect();
    let mut ivs: Vec<i64> = pts[first..end].windows(2).map(|w| w[1] - w[0]).collect();
    ivs.sort_unstable();
    let median_iv = ivs.get(ivs.len() / 2).copied().unwrap_or(0);
    let declared =
        |id: &str| -> Option<String> { manifest_regions.as_ref()?.iter().find(|r| r["id"].as_str() == Some(id))?["target"].as_str().map(String::from) };
    let mut regs: Vec<RegionState> = specs
        .into_iter()
        .map(|s| RegionState {
            target: if s.source == "manifest" { declared(&s.id) } else { None },
            bx: sc.to_working(s.bx),
            spec: s,
            reference: None,
            template: None,
            lost: false,
            lost_since: 0,
            ended: None,
            competitors: vec![],
            scan_t: None,
            loss_miss: None,
            scan: ScanBudget { allow: SCAN_ALLOWANCE_CAP, made: 0, work: 0.0, missed: [0; 3] },
            frames: vec![],
            pairs: vec![],
            starts: vec![],
            se2: 0.0,
        })
        .collect();
    let mut gpairs: Vec<GlobalPair> = vec![];
    let mut layers: Option<[[f64; 2]; 2]> = None;
    let started = std::time::Instant::now();
    let mut th = Thumbs {
        tw: 0,
        th: 0,
        k: [1.0, 1.0],
        ring: VecDeque::new(),
        means: vec![],
        runs: [BlendRun::new(1), BlendRun::new(SLOW_LAG)],
        cuts: vec![],
        transitions: vec![],
    };
    let mut prev: Option<(usize, Frame)> = None;

    v.hwaccel = crate::media::hwdec::Request::parse(Some("none"), None).expect("none is a known hwaccel");
    v.mapped_buffer = Some(regions::QUEUE_BYTES);
    v.strict_queue = true;
    let full = v.info.full_range;
    let want: Vec<usize> = (first..end).collect();
    let frame_bytes = ww * wh * 4 * 3 * 4 / 3 + 64;
    let decoded = v.decode(
        &want,
        frame_bytes,
        |_, p| {
            let y = if (p.w, p.h) == (ww, wh) {
                let mut out = Vec::with_capacity(ww * wh);
                for r in 0..wh {
                    out.extend_from_slice(&p.y[r * p.sy..r * p.sy + ww]);
                }
                out
            } else {
                crate::media::frame::scale_plane(p.y, p.w, p.h, p.sy, ww, wh)
            };
            let px: Vec<f32> = if full { y.iter().map(|&v| v as f32).collect() } else { y.iter().map(|&v| (v as f32 - 16.0) * (255.0 / 219.0)).collect() };
            Frame::new(Plane::new(ww, wh, px))
        },
        |d, f| {
            let i = d - first;
            // Thumbnail and mean.
            let (tw, tht, t) = thumb(&f.levels[0]);
            if th.tw == 0 {
                th.tw = tw;
                th.th = tht;
                th.k = [ww as f64 / tw as f64, wh as f64 / tht as f64];
            }
            th.means.push(t.iter().map(|&x| x as f64).sum::<f64>() / t.len() as f64);
            if let Some((pd, a)) = prev.take() {
                let iv = pts[d] - pts[pd];
                let long = median_iv > 0 && iv as f64 > regions::LONG_FACTOR * median_iv as f64;
                let gp = pair_global(method, &a, &f, pd, long, &sc, &regs, &mut layers, (ww, wh));
                let gsim = gp.1;
                let mut gp = gp.0;
                // Motion-compensated thumbnail correlation: a cut leaves none.
                let pt = th.get(pd).cloned().unwrap_or_default();
                let (ca, cb) = th.compensated(&pt, &t, gsim.filter(|_| gp.status != "unknown"));
                gp.ncc = ncc(&ca, &cb);
                gp.cut = gp.ncc.is_none_or(|c| c < CUT_NCC) && gp.status != "measured";
                // Parallel changes: a dissolve or a fade in progress (pairs 1 and SLOW_LAG apart).
                let diff: Vec<f32> = t.iter().zip(&pt).map(|(x, y)| x - y).collect();
                gp.brighter = diff.iter().filter(|&&x| x >= 4.0).count() as f64 / diff.len().max(1) as f64;
                gp.darker = diff.iter().filter(|&&x| x <= -4.0).count() as f64 / diff.len().max(1) as f64;
                if gp.cut {
                    th.cuts.push(d);
                }
                th.step(0, d, &t);
                th.step(1, d, &t);
                let cut = gp.cut;
                gpairs.push(gp);
                for (ri, r) in regs.iter_mut().enumerate() {
                    pair_region(method, &a, &f, pd, ri, r, gsim.filter(|_| gpairs.last().unwrap().status != "unknown"), gpairs.last().unwrap(), &sc, cut);
                }
                frame_features(&mut regs, Some(&a), &f, &sc, gsim.filter(|_| gpairs.last().unwrap().status == "measured"), cut);
            } else {
                for r in regs.iter_mut() {
                    r.reference = Some(Reference::new(&f, &r.bx));
                    r.template = Template::new(&f, &r.bx);
                    r.scan_t = Template::for_scan(&f, &r.bx);
                    r.starts.push((0, "given", json!({"basis": "the box given for the first analysed frame"})));
                }
                frame_features(&mut regs, None, &f, &sc, None, false);
            }
            th.ring.push_back((d, t));
            while th.ring.len() > THUMB_RING {
                th.ring.pop_front();
            }
            debug_assert_eq!(regs.first().map_or(i + 1, |r| r.frames.len()), i + 1);
            prev = Some((d, f));
        },
    );
    decoded.with_context(|| format!("cannot decode {}", path.display()))?;
    th.finish();
    let elapsed = started.elapsed().as_secs_f64();
    // Inside a dissolve each picture blends two others: nothing there is an observation of a
    // region, and a track does not run through it.
    for t in th.transitions.iter().filter(|t| t.kind != "fade") {
        for r in regs.iter_mut() {
            for k in t.a + 1 - first..=(t.b - first).min(r.frames.len() - 1) {
                if !t.covers(&sc.to_working(r.frames[k].bx)) {
                    continue;
                }
                if r.frames[k].st.observed() || r.frames[k].st == St::Hidden {
                    r.frames[k].st = St::InTransition;
                }
            }
        }
    }

    // ---- post-pass ----
    let n = end - first;
    let pts_s = |k: usize| r6(pts[k] as f64 * tick);
    let mut ctx = Ctx::new(first, n, (first..end).map(&pts_s).collect(), pts[first..end].to_vec());
    let alignment = Aligned::new(&m, tr.as_ref(), valid && !bare, tick, &ctx.pts_s, first);

    // Timing gaps, cuts, blends, global flashes and jumps.
    for (k, g) in gpairs.iter().enumerate() {
        if g.long {
            ctx.global(
                "timing_gap",
                k + 1,
                k + 2,
                json!({"interval_s": r6(ctx.pts_s[k + 1] - ctx.pts_s[k]), "median_interval_s": r6(median_iv as f64 * tick)}),
                vec!["an interval over 1.5 times the median: frames are missing or the clock paused; nothing is carried across it"],
                vec![],
            );
        }
    }
    let in_blend = |k: usize| th.transitions.iter().any(|t| t.kind == "dissolve" && t.a - first < k && k <= t.b - first);
    for (k, g) in gpairs.iter().enumerate() {
        if g.cut && !in_blend(k + 1) {
            ctx.global(
                "cut",
                k + 1,
                k + 2,
                json!({"thumbnail_correlation": g.ncc.map(r4), "global": g.status, "global_reasons": g.reasons}),
                vec!["consecutive pictures share no content after the picture's own motion"],
                vec!["an intentional cut", "a capture or decoding fault"],
            );
        }
    }
    for t in &th.transitions {
        let (a, b) = (t.a - first, t.b - first);
        let class = t.kind;
        let ev = json!({"endpoints": [t.a, t.b], "blend_residual": r4(t.residual), "weights": t.alphas.iter().map(|x| r3(x.1)).collect::<Vec<_>>(),
                        "weights_at": t.alphas.iter().map(|x| x.0).collect::<Vec<_>>(), "frames_between": t.b - t.a - 1, "compared_frames_apart": t.lag,
                        "changed_share": r3(t.changed), "changed_box": rbox(sc.to_media(&t.changed_box))});
        if class == "dissolve" {
            ctx.global("dissolve", a + 1, b, ev, vec!["each picture between the endpoints is a linear blend of them"], vec!["an intentional dissolve"]);
        } else if class == "partial_blend" {
            ctx.global_info(
                "partial_blend",
                a + 1,
                b,
                ev,
                vec!["part of the picture blends linearly between the endpoints while the rest stays: an overlay or a part of the picture fading between two states"],
            );
        } else {
            ctx.global_info("fade", a + 1, b, ev, vec!["the pictures between the endpoints blend them, and the endpoints differ by brightness only"]);
        }
    }
    let gflash = global_flashes(&th.means, &gpairs);
    for &(s, e, dir, exc) in &gflash {
        ctx.global_flash(s, e, dir, exc);
    }
    let gdisp: Vec<Option<[f64; 2]>> = gpairs.iter().map(|g| g.d.filter(|_| g.status == "measured" && !g.long)).collect();
    let ivs_s: Vec<f64> = (0..gpairs.len()).map(|k| ctx.pts_s[k + 1] - ctx.pts_s[k]).collect();
    for (k, exc, thr) in spikes(&gdisp, &ivs_s, &|_| JUMP_MIN_PX) {
        ctx.global(
            "position_jump",
            k + 1,
            k + 2,
            json!({"displacement_px": gdisp[k].map(|d| [r3(d[0]), r3(d[1])]), "excess_px": r3(exc), "threshold_px": r3(thr)}),
            vec!["the whole picture moved unlike the motion on either side"],
            vec!["a camera or scroll jump", "a capture fault"],
        );
    }
    ctx.prune();
    let explained = |k: usize, bx: &[f64; 4]| -> Option<&'static str> {
        if gflash.iter().any(|f| f.0 <= k && k < f.1) {
            return Some("global_flash");
        }
        // A dissolve blends two pictures; a fade only changes brightness, which the appearance
        // matching ignores, so a region's change during a fade is still the region's.
        if let Some(t) = th.transitions.iter().find(|t| t.kind != "fade" && t.a - first < k && k <= t.b - first && t.covers(&sc.to_working(*bx))) {
            return Some(t.kind);
        }
        None
    };

    // Per region.
    let mut tracks = Map::new();
    let mut lag_rows = vec![];
    for ri in 0..regs.len() {
        let r = &regs[ri];
        let reference = regs.iter().find(|x| x.spec.role == "reference" && x.spec.id != r.spec.id);
        region_events(&mut ctx, r, reference, &gpairs, &ivs_s, &explained);
        ctx.prune();
        tracks.insert(r.spec.id.clone(), track_json(r, &ctx, &ivs_s, &gpairs));
    }
    // Layer lags between targets.
    for a in 0..regs.len() {
        for b in a + 1..regs.len() {
            if let Some(row) = layer_lag(&mut ctx, &regs[a], &regs[b], &ivs_s) {
                lag_rows.push(row);
            }
        }
    }
    // The listed events, in order; then the trace: associations of the listed region
    // candidates, claims, releases and declared positions.
    ctx.finish();
    let items: Vec<(usize, Option<String>, usize)> = ctx
        .events
        .iter()
        .enumerate()
        .filter(|(_, e)| e["scope"] == "region" && e["status"] == "candidate" && e["class"] != "layer_lag")
        .map(|(i, e)| {
            let rid = e["region"].as_str().unwrap_or("");
            let target = regs.iter().find(|r| r.spec.id == rid).and_then(|r| r.target.clone());
            (i, target, e["frames"][0].as_u64().unwrap_or(0) as usize - first)
        })
        .collect();
    alignment.associate_all(&mut ctx.events, &items);
    let (claims, claims_total, claims_by_status) = alignment.claims(&regs);
    let (releases, releases_total, releases_by_status) = alignment.releases(&regs, tr.is_some(), bare);
    let positions = checks::declared_positions(&alignment, &regs);

    let mut r = head(true);
    r["measured"] = json!(true);
    r["media"] = json!({
        "path": path.display().to_string(),
        "container": tv.container, "codec": tv.codec,
        "width": mw, "height": mh,
        "time_base": format!("{}/{}", tv.tb.0, tv.tb.1),
        "frames": total,
        "analysed": [first, end],
        "median_interval_ticks": median_iv,
        "long_interval_factor": regions::LONG_FACTOR,
    });
    r["method"] = json!({
        "tracker": method.name(),
        "chosen_by": if o.method.is_some() { "cli" } else { "default" },
        "working_size": [ww, wh],
        "media_px_per_working_px": [r6(sc.fx), r6(sc.fy)],
        "pyramid_levels": levels,
        "decoder": "cpu",
        "seconds": r3(elapsed),
    });
    r["conventions"] = conventions();
    r["thresholds"] = thresholds();
    r["regions"] = Value::Array(
        regs.iter()
            .map(|g| {
                json!({"id": g.spec.id, "role": g.spec.role, "source": g.spec.source, "box": rbox(g.spec.bx), "at": first,
                       "declared_target": g.target, "reference_windows": g.reference.as_ref().map_or(0, |x| x.textured()),
                       "redetection": g.template.is_some()})
            })
            .collect(),
    );
    r["alignment"] = alignment.json.clone();
    r["tracks"] = Value::Object(tracks);
    r["layer_timing"] = Value::Array(lag_rows);
    let mut by_class = Map::new();
    let mut keys: Vec<_> = ctx.by_class.iter().collect();
    keys.sort();
    for (k, n) in keys {
        by_class.insert(k.clone(), json!(n));
    }
    r["events_total"] = json!(ctx.total);
    r["events_listed"] = json!(ctx.events.len());
    r["events_by_class"] = Value::Object(by_class);
    r["events"] = Value::Array(std::mem::take(&mut ctx.events));
    r["undetermined_total"] = json!(ctx.und_total);
    r["undetermined"] = Value::Array(std::mem::take(&mut ctx.undetermined));
    r["claims_total"] = json!(claims_total);
    r["claims_by_status"] = claims_by_status;
    r["claims"] = Value::Array(claims);
    r["releases_total"] = json!(releases_total);
    r["releases_by_status"] = releases_by_status;
    r["releases"] = Value::Array(releases);
    r["declared_positions"] = Value::Array(positions);
    r["claims_made"] = json!([
        "an event is a measurement of the pixels: its interpretations are hypotheses, and no event says whether something was intended",
        "pixels give how content changed, not why: a camera move, a scroll and a moving layer give the same pictures",
        "a track is broken wherever the region is not observed, at every cut and at every timing gap; nothing is interpolated across a blind interval",
        "a region is taken up again only where its appearance returns at its last place, or is found once, and only once, nearby, and a scan of the whole picture (bounded: thresholds.rival_scan) finds no other object that looks like it at the loss or at the return; such an object leaves the identity ambiguous (ambiguous_identity), and a scan that could not be made leaves it unchecked (identity_unverified, with the cause). Look-alikes are judged on luma appearance only",
        "a trace is the application's declaration: it is related to pixels only through an alignment from anchors, and is checked against them, never taken as a measurement",
        "a global change (cut, dissolve, fade, flash of the picture, jump of the picture) is never blamed on a region",
        "a fixed-step offscreen capture shows authored motion, not device fluency or capture artefacts",
    ]);
    Ok((r, true))
}

/// Events and undetermined entries, with the frame timeline. [`Ctx::prune`] keeps the first
/// MAX_EVENTS in report order once a list holds twice as many; it runs after the global events and
/// after each region's, so while one region's events (or the global ones) are produced a list
/// can grow past 2 x MAX_EVENTS, by at most that region's events (bounded by the frames
/// analysed). The counts cover them all.
struct Ctx {
    first: usize,
    n: usize,
    pts_s: Vec<f64>,
    /// Stored timestamps of the analysed frames, in the media's time base.
    ticks: Vec<i64>,
    events: Vec<Value>,
    undetermined: Vec<Value>,
    next_id: usize,
    total: u64,
    und_total: u64,
    by_class: HashMap<String, u64>,
}

/// Report order of events: first frame, region, class, then creation order.
fn event_order(a: &Value, b: &Value) -> std::cmp::Ordering {
    let f = |e: &Value| e["frames"][0].as_u64().unwrap_or(0);
    f(a).cmp(&f(b))
        .then(a["region"].to_string().cmp(&b["region"].to_string()))
        .then(a["class"].to_string().cmp(&b["class"].to_string()))
        .then(a["seq"].as_u64().cmp(&b["seq"].as_u64()))
}

impl Ctx {
    fn new(first: usize, n: usize, pts_s: Vec<f64>, ticks: Vec<i64>) -> Ctx {
        Ctx { first, n, pts_s, ticks, events: vec![], undetermined: vec![], next_id: 1, total: 0, und_total: 0, by_class: HashMap::new() }
    }
    fn count(&mut self, e: &Value) {
        let key = match (e["class"].as_str(), e["status"].as_str()) {
            (Some(c), Some("candidate")) => c.to_string(),
            (Some(c), Some("undetermined")) => format!("{c} (undetermined)"),
            (None, _) => "undetermined".to_string(),
            (Some(c), _) => format!("{c} (informational)"),
        };
        *self.by_class.entry(key).or_default() += 1;
        self.total += 1;
    }
    /// Keeps the first MAX_EVENTS events and undetermined entries in report order once either
    /// list holds twice as many (call between batches: indices into `events` change).
    fn prune(&mut self) {
        for list in [&mut self.events, &mut self.undetermined] {
            if list.len() > 2 * MAX_EVENTS {
                list.sort_by(event_order);
                list.truncate(MAX_EVENTS);
            }
        }
    }
    /// The listed events in report order, with their ids.
    fn finish(&mut self) {
        for list in [&mut self.events, &mut self.undetermined] {
            list.sort_by(event_order);
            list.truncate(MAX_EVENTS);
        }
        for (i, e) in self.events.iter_mut().enumerate() {
            e["id"] = json!(format!("e{}", i + 1));
        }
    }
    fn span(&self, a: usize, b: usize) -> Value {
        let b = b.min(self.n).max(a + 1);
        json!([self.first + a, self.first + b])
    }
    fn times(&self, a: usize, b: usize) -> Value {
        let a = a.min(self.n - 1);
        let last = (b.min(self.n).max(a + 1) - 1).min(self.n - 1);
        json!([self.pts_s[a], self.pts_s[last]])
    }
    /// The stored timestamps (ticks) of an event's first and last frames.
    fn stamp(&self, e: &mut Value) {
        let (Some(a), Some(b)) = (e["frames"][0].as_u64(), e["frames"][1].as_u64()) else { return };
        let a = (a as usize - self.first).min(self.n - 1);
        let last = (b as usize - self.first).max(a + 1) - 1;
        e["pts"] = json!([self.ticks[a], self.ticks[last.min(self.n - 1)]]);
    }
    fn push(&mut self, mut e: Value) {
        self.stamp(&mut e);
        e["seq"] = json!(self.next_id);
        self.next_id += 1;
        self.count(&e);
        self.events.push(e);
    }
    #[allow(clippy::too_many_arguments)]
    fn global(&mut self, class: &str, a: usize, b: usize, evidence: Value, reasons: Vec<&str>, interpretations: Vec<&str>) {
        let e = json!({"class": class, "status": "candidate", "scope": "global", "region": null, "frames": self.span(a, b), "pts_s": self.times(a, b),
                       "box": null, "evidence": evidence, "reasons": reasons, "interpretations": interpretations});
        self.push(e);
    }
    fn global_info(&mut self, class: &str, a: usize, b: usize, evidence: Value, reasons: Vec<&str>) {
        let e = json!({"class": class, "status": "informational", "scope": "global", "region": null, "frames": self.span(a, b), "pts_s": self.times(a, b),
                       "box": null, "evidence": evidence, "reasons": reasons});
        self.push(e);
    }
    fn global_flash(&mut self, a: usize, b: usize, dir: &str, exc: f64) {
        let e = json!({"class": "flash", "status": "candidate", "scope": "global", "region": null, "direction": dir, "frames": self.span(a, b), "pts_s": self.times(a, b),
                       "box": null, "evidence": {"mean_luma_excursion": r3(exc)}, "reasons": ["the whole picture's brightness left and returned while its content stayed"],
                       "interpretations": ["a flash of the scene", "an exposure or capture fault"]});
        self.push(e);
    }
    #[allow(clippy::too_many_arguments)]
    fn region(&mut self, class: &str, rid: &str, a: usize, b: usize, bx: [f64; 4], evidence: Value, reasons: Vec<&str>, interpretations: Vec<&str>) -> usize {
        let e = json!({"class": class, "status": "candidate", "scope": "region", "region": rid, "frames": self.span(a, b), "pts_s": self.times(a, b),
                       "box": rbox(bx), "evidence": evidence, "reasons": reasons, "interpretations": interpretations});
        self.push(e);
        self.events.len() - 1
    }
    fn undetermined(&mut self, class: Option<&str>, rid: Option<&str>, a: usize, b: usize, why: &str, evidence: Value) {
        let e = json!({"class": class, "status": "undetermined", "scope": if rid.is_some() { "region" } else { "global" }, "region": rid,
                       "frames": self.span(a, b), "pts_s": self.times(a, b), "why": why, "evidence": evidence});
        let mut e = e;
        self.stamp(&mut e);
        e["seq"] = json!(self.next_id);
        self.next_id += 1;
        self.count(&e);
        self.und_total += 1;
        self.events.push(e.clone());
        self.undetermined.push(e);
    }
}

/// The global motion of one pair (RM-03's estimator, with its layer rule), in media pixels.
#[allow(clippy::too_many_arguments)]
fn pair_global(
    method: Method,
    a: &Frame,
    b: &Frame,
    pos: usize,
    long: bool,
    sc: &Scale,
    regs: &[RegionState],
    layers: &mut Option<[[f64; 2]; 2]>,
    size: (usize, usize),
) -> (GlobalPair, Option<estimate::Sim>) {
    let exclude: Vec<WBox> = regs.iter().filter(|r| r.spec.role == "target" && r.ended.is_none()).map(|r| r.bx).collect();
    let mut g = estimate::global(method, a, b, &exclude, pos as u64);
    let cw = [size.0 as f64 / 2.0, size.1 as f64 / 2.0];
    let at_c = |m: &estimate::Sim| {
        let q = m.apply(cw);
        [q[0] - cw[0], q[1] - cw[1]]
    };
    let now = match (g.model, g.competing.or(g.minor)) {
        (Some(m), Some((o, _))) => Some([at_c(&m), at_c(&o)]),
        _ => None,
    };
    if let (false, "measured", Some(p), Some(nw), Some(other)) = (long, g.status, *layers, now, g.minor) {
        let close = |x: [f64; 2], y: [f64; 2]| {
            let tol = estimate::LAYER_FOLLOW_PX + estimate::LAYER_FOLLOW_REL * x[0].hypot(x[1]).max(y[0].hypot(y[1]));
            (x[0] - y[0]).hypot(x[1] - y[1]) <= tol
        };
        if (close(p[0], nw[0]) && close(p[1], nw[1])) || (close(p[0], nw[1]) && close(p[1], nw[0])) {
            g.withhold_for_layers(other);
        }
    }
    *layers = if !long && g.status == "ambiguous" && g.reasons.contains(&estimate::reason::COMPETING_MOTION) { now } else { None };
    let centre = [sc.fx * size.0 as f64 / 2.0, sc.fy * size.1 as f64 / 2.0];
    let gm = g.model.map(|m| sc.sim(&m));
    (
        GlobalPair {
            status: g.status,
            reasons: g.reasons.clone(),
            d: gm.map(|m| regions::disp(m, centre)),
            scale: (g.scale.known()).then(|| g.model.map_or(1.0, |m| m.s)),
            ncc: None,
            cut: false,
            long,
            brighter: 0.0,
            darker: 0.0,
        },
        g.model,
    )
}

/// Follows one region over the pair (pos, pos + 1) and sets its box for frame pos + 1.
#[allow(clippy::too_many_arguments)]
fn pair_region(
    method: Method,
    a: &Frame,
    b: &Frame,
    pos: usize,
    ri: usize,
    r: &mut RegionState,
    gw: Option<estimate::Sim>,
    gp: &GlobalPair,
    sc: &Scale,
    cut: bool,
) {
    if cut && r.ended.is_none() {
        r.ended = Some("cut");
    }
    if r.ended.is_some() || r.lost || r.reference.as_ref().is_none_or(|x| x.textured() < estimate::MIN_REGION_POINTS) {
        r.pairs.push(PairRec {
            status: "unknown",
            reasons: vec![if r.ended.is_some() {
                "ended"
            } else if r.lost {
                estimate::reason::REGION_LOST
            } else {
                estimate::reason::LOW_TEXTURE
            }],
            ..Default::default()
        });
        return;
    }
    let bx_media = sc.to_media(&r.bx);
    let c = [bx_media[0] + bx_media[2] / 2.0, bx_media[1] + bx_media[3] / 2.0];
    let seed = (pos as u64).wrapping_mul(31).wrapping_add(ri as u64 + 1);
    let re = estimate::region(method, a, b, r.reference.as_ref().unwrap(), &r.bx, estimate::VIS_MIN, gw, seed);
    let e = re.est;
    let rm = e.model.map(|m| sc.sim(&m));
    let rscale = e.scale.known().then(|| (e.model.map_or(1.0, |m| m.s), e.scale_se.unwrap_or(0.0)));
    let gm = (gp.status == "measured").then_some(gw).flatten().map(|m| sc.sim(&m));
    let mut pr = PairRec { status: e.status, reasons: e.reasons.clone(), confidence: e.confidence, ..Default::default() };
    if let Some(m) = rm.filter(|_| e.status == "measured") {
        pr.d = Some(regions::disp(m, c));
        pr.scale = rscale;
        pr.t_se = e.translation_se.map(|t| t * sc.fx.max(sc.fy));
        if let Some(g) = gm {
            pr.g = Some(regions::disp(g, c));
            pr.gscale = gp.scale;
        }
    }
    let follows = e.status == "measured" || (e.status == "ambiguous" && e.reasons == [estimate::reason::PARTLY_VISIBLE]);
    if follows {
        // An estimate (partly visible) adds a pixel of doubt; a measurement its own error.
        r.se2 += if e.status == "measured" { pr.t_se.unwrap_or(0.1).powi(2) } else { 1.0 };
        let m = rm.unwrap();
        let k = match (rscale, gp.scale.filter(|_| gm.is_some())) {
            (Some(s), _) => s.0,
            (None, Some(s)) => s,
            (None, None) => 1.0,
        };
        let d = regions::disp(m, c);
        let (w, h) = (bx_media[2] * k, bx_media[3] * k);
        r.bx = sc.to_working([c[0] + d[0] - w / 2.0, c[1] + d[1] - h / 2.0, w, h]);
        if rscale.is_none() && gm.is_none_or(|_| gp.scale.is_none_or(|s| (s - 1.0).abs() <= 1e-3)) {
            if let Some(f) = r.reference.as_ref().and_then(|rf| rf.appearance_size(b, &r.bx)) {
                let cb = r.bx.centre();
                let (hw, hh) = (r.bx.w() * f / 2.0, r.bx.h() * f / 2.0);
                r.bx = WBox { x0: cb[0] - hw, y0: cb[1] - hh, x1: cb[0] + hw, y1: cb[1] + hh };
            }
        }
    }
    r.pairs.push(pr);
}

/// Verified matches of a region's appearance over the whole picture `f`: the coarse scan's peaks,
/// each refined by the finer template near it and kept when the region's reference windows are
/// found there (at least REACQUIRE of them). The scan is charged to the region's allowance;
/// `reserve` asks that a scan of the same work stay covered after it (a return keeps one for the
/// next loss). `Err` says why no scan was made, or why it proves nothing (saturation).
fn rivals(r: &RegionState, b: &mut ScanBudget, f: &Frame, reserve: bool) -> Result<Vec<([f64; 2], f64, f64)>, Miss> {
    let miss = |b: &mut ScanBudget, m: Miss| {
        b.missed[m as usize] += 1;
        Err(m)
    };
    let (Some(st), Some(rf)) = (r.scan_t.as_ref(), r.reference.as_ref()) else { return miss(b, Miss::NoTemplate) };
    let work = st.scan_work(f);
    if b.allow < work * if reserve { 2.0 } else { 1.0 } {
        return miss(b, Miss::Allowance);
    }
    b.allow -= work;
    b.made += 1;
    b.work += work;
    let s0 = r.bx.w() / st.size[0];
    let peaks = st.scan(f, s0);
    if peaks.len() >= SCAN_PEAKS {
        return miss(b, Miss::Saturated);
    }
    let k = (1 << st.level) as f64;
    let mut out = vec![];
    for (c, sc, _) in peaks {
        let (mut c2, mut s2) = (c, sc);
        if let Some(m) = r.template.as_ref().and_then(|t| t.search(f, c, 1.5 * k + 1.0).into_iter().next()) {
            if m.2 >= SCAN_NCC {
                (c2, s2) = (m.0, m.1);
            }
        }
        let (w, h) = (st.size[0] * s2, st.size[1] * s2);
        let b = WBox { x0: c2[0] - w / 2.0, y0: c2[1] - h / 2.0, x1: c2[0] + w / 2.0, y1: c2[1] + h / 2.0 };
        let (inf, share) = rf.visible_share(f, &b);
        if inf > 0.0 && share >= estimate::REACQUIRE {
            out.push((c2, s2, share));
        }
    }
    Ok(out)
}

/// A box resized about its centre to the size, within 12 % either way in 4 % steps, at which the
/// region's appearance matches best (the search's own scales are 10 % apart).
fn refine_size(rf: &Reference, f: &Frame, b: WBox) -> WBox {
    let c = b.centre();
    let mut best = (rf.appearance(f, &b).unwrap_or(f64::MIN), b);
    for k in [0.88, 0.92, 0.96, 1.04, 1.08, 1.12] {
        let (w, h) = (b.w() * k / 2.0, b.h() * k / 2.0);
        let nb = WBox { x0: c[0] - w, y0: c[1] - h, x1: c[0] + w, y1: c[1] + h };
        if let Some(a) = rf.appearance(f, &nb) {
            if a > best.0 {
                best = (a, nb);
            }
        }
    }
    best.1
}

/// What each region shows on frame `d` (at the box the pair left it), its state, and, when it
/// is lost, whether its appearance returns at its place or is found once nearby.
fn frame_features(regs: &mut [RegionState], a: Option<&Frame>, f: &Frame, sc: &Scale, g: Option<estimate::Sim>, cut: bool) {
    for r in regs.iter_mut() {
        // Each region earns its own scan allowance with every analysed frame.
        if a.is_some() {
            r.scan.allow = (r.scan.allow + SCAN_ALLOWANCE_PER_FRAME).min(SCAN_ALLOWANCE_CAP);
        }
        if r.ended.is_some() {
            r.frames.push(FrameRec {
                st: St::Ended,
                vis: 0.0,
                in_frame: 0.0,
                bx: sc.to_media(&r.bx),
                how: if cut { "ended_at_cut" } else { "ended" },
                box_mean: f64::NAN,
                ring_mean: f64::NAN,
                box_sd: f64::NAN,
                ring_sd: f64::NAN,
                border: f64::NAN,
                ring_change: None,
                redetect: None,
                pos_se: f64::NAN,
            });
            continue;
        }
        let Some(rf) = r.reference.as_ref() else { continue };
        let textured = rf.textured() >= estimate::MIN_REGION_POINTS;
        let (mut in_frame, mut vis) = rf.visible_share(f, &r.bx);
        let mut how = if r.frames.is_empty() {
            "given"
        } else if r.lost {
            "held"
        } else {
            "followed"
        };
        let mut redetect = None;
        let was_lost = r.lost;
        let mut st = if !textured {
            St::Unknown
        } else if in_frame == 0.0 {
            St::Outside
        } else if r.lost {
            St::Hidden
        } else if vis >= estimate::MEASURE_VISIBLE {
            St::Visible
        } else if vis >= estimate::VIS_MIN {
            St::Partly
        } else {
            St::Hidden
        };
        if textured && !r.lost && matches!(st, St::Hidden | St::Outside) {
            r.lost = true;
            r.lost_since = r.frames.len();
            // What else looks like the region on the last frame it was seen, anywhere in the
            // picture: other objects. Without that evidence, no later return is attributed.
            r.loss_miss = Some(Miss::NoTemplate);
            r.competitors.clear();
            if let Some(a) = a {
                let own = r.bx.centre();
                let sep = 0.5 * r.bx.w().min(r.bx.h());
                let mut bud = std::mem::take(&mut r.scan);
                let found = rivals(r, &mut bud, a, false);
                r.scan = bud;
                match found {
                    Ok(v) => {
                        r.competitors = v.into_iter().map(|m| m.0).filter(|c| (c[0] - own[0]).hypot(c[1] - own[1]) > sep).collect();
                        r.loss_miss = None;
                    }
                    Err(m) => r.loss_miss = Some(m),
                }
            }
        }
        // Lost now or before: its appearance back at its place, or found once nearby (also on the
        // frame it was lost, so that a jump or a scale step the tracker cannot follow is found).
        // Either is taken up only when a scan of the whole picture, at the loss and now, finds no
        // other object that looks like it.
        if textured && r.lost {
            let since = r.frames.len() - r.lost_since;
            let attempt = since <= REDETECT_EVERY_AFTER || since % 8 == 0;
            // A candidate: (box, how, evidence).
            let mut cand: Option<(WBox, &'static str, Value)> = None;
            let mut local = json!(null);
            if was_lost && vis >= estimate::REACQUIRE && in_frame > 0.0 {
                cand = Some((r.bx, "reacquired_in_place", json!({"basis": "the region's appearance returned at its last place", "appearance_match": r3(vis)})));
            } else if attempt {
                if let Some(t) = r.template.as_ref() {
                    let c = r.bx.centre();
                    let rad = REDETECT_RADIUS * r.bx.w().max(r.bx.h());
                    // A match where an object that looked like the region already was at the
                    // loss, and still is, is that object, not a return.
                    let sep = 0.5 * r.bx.w().min(r.bx.h());
                    let comp = &r.competitors;
                    let found: Vec<_> = t.search(f, c, rad).into_iter().filter(|m| comp.iter().all(|q| (q[0] - m.0[0]).hypot(q[1] - m.0[1]) > sep)).collect();
                    let strong: Vec<&([f64; 2], f64, f64)> = found.iter().filter(|m| m.2 >= REDETECT_NCC).collect();
                    local = json!(strong
                        .iter()
                        .take(4)
                        .map(|m| {
                            let (w, h) = (t.size[0] * m.1, t.size[1] * m.1);
                            json!({"box": rbox(sc.to_media(&WBox { x0: m.0[0] - w / 2.0, y0: m.0[1] - h / 2.0, x1: m.0[0] + w / 2.0, y1: m.0[1] + h / 2.0 })),
                                   "correlation": r3(m.2), "scale": r3(m.1)})
                        })
                        .collect::<Vec<_>>());
                    if let Some(best) = strong.first() {
                        // Another nearby place matches when it is strong in itself and close to the best.
                        let second = found.get(1).map_or(0.0, |x| x.2);
                        if second >= REDETECT_NCC && second >= best.2 - REDETECT_MARGIN {
                            st = St::Ambiguous;
                            redetect =
                                Some(json!({"result": "ambiguous", "why": "more than one nearby place matches the region's appearance", "candidates": local}));
                        } else {
                            // The size: the search's scale refined by the region's appearance (the
                            // search's scales are 10 % apart), unless the size it had when it was
                            // lost matches about as well.
                            let at =
                                |w: f64, h: f64| WBox { x0: best.0[0] - w / 2.0, y0: best.0[1] - h / 2.0, x1: best.0[0] + w / 2.0, y1: best.0[1] + h / 2.0 };
                            let found_box = refine_size(rf, f, at(t.size[0] * best.1, t.size[1] * best.1));
                            let kept_box = at(r.bx.w(), r.bx.h());
                            let nb = match (rf.appearance(f, &found_box), rf.appearance(f, &kept_box)) {
                                (Some(a1), Some(a0)) if a0 >= a1 - SIZE_KEEP => kept_box,
                                _ => found_box,
                            };
                            cand = Some((
                                nb,
                                "reacquired_by_search",
                                json!({"basis": "the region's appearance was found once near its last place", "correlation": r3(best.2), "second_best": r3(second), "scale": r3(best.1)}),
                            ));
                        }
                    }
                }
            }
            if let Some((nb, kind, mut ev)) = cand {
                let (inf, v2) = rf.visible_share(f, &nb);
                if v2 < estimate::REACQUIRE || inf == 0.0 {
                    redetect = Some(json!({"result": "not_confirmed", "candidates": local}));
                } else {
                    // Rivals now, anywhere in the picture, other than the candidate itself.
                    let c = nb.centre();
                    let sep = 0.5 * nb.w().min(nb.h());
                    // Rivals at the loss decide it (no scan now); a scan not made at the loss
                    // cannot be made up; otherwise scan now, keeping a scan for the next loss.
                    let decided = r.loss_miss.is_none() && !r.competitors.is_empty();
                    let now: Option<Result<Vec<[f64; 2]>, Miss>> = if decided || r.loss_miss.is_some() {
                        None
                    } else {
                        let mut bud = std::mem::take(&mut r.scan);
                        let found = rivals(r, &mut bud, f, true);
                        r.scan = bud;
                        Some(found.map(|v| v.into_iter().map(|m| m.0).filter(|q| (q[0] - c[0]).hypot(q[1] - c[1]) > sep).collect()))
                    };
                    let rivals_now = now.as_ref().and_then(|x| x.as_ref().ok().map(Vec::len));
                    let mut scan = json!({"rivals_at_loss": if r.loss_miss.is_none() { json!(r.competitors.len()) } else { Value::Null },
                                          "searched_at_loss": r.loss_miss.is_none(), "rivals_now": rivals_now, "searched_now": rivals_now.is_some()});
                    if let Some(m) = r.loss_miss {
                        scan["not_searched_at_loss"] = json!(m.code());
                    }
                    if let Some(Err(m)) = &now {
                        scan["not_searched_now"] = json!(m.code());
                    }
                    // A decision: look-alikes seen (ambiguous), a scan not made (unverified), or
                    // none anywhere (taken up).
                    let verdict: Option<(St, &str, String)> = if decided {
                        Some((
                            St::Ambiguous,
                            "ambiguous",
                            "another object that looked like the region was in view when it was lost: what returns may be that object".into(),
                        ))
                    } else if let Some(m) = r.loss_miss {
                        Some((
                            St::Unverified,
                            m.code(),
                            format!("no whole-picture scan was made when the region was lost: {}; its identity is not established", m.why()),
                        ))
                    } else {
                        match &now {
                            Some(Err(m)) => Some((
                                St::Unverified,
                                m.code(),
                                format!("no whole-picture scan could be made now: {}; its identity is not established yet", m.why()),
                            )),
                            Some(Ok(o)) if !o.is_empty() => Some((
                                St::Ambiguous,
                                "ambiguous",
                                "another object that looks like the region is in view: its identity is not observable".into(),
                            )),
                            _ => None,
                        }
                    };
                    ev["rival_scan"] = scan.clone();
                    match verdict {
                        Some((state, code, w)) => {
                            st = state;
                            redetect = Some(if state == St::Ambiguous {
                                json!({"result": "ambiguous", "why": w, "candidates": local, "rival_scan": scan})
                            } else {
                                json!({"result": "unverified", "cause": code, "why": w, "candidates": local, "rival_scan": scan})
                            });
                        }
                        None => {
                            r.bx = nb;
                            in_frame = inf;
                            vis = v2;
                            r.lost = false;
                            how = kind;
                            st = if vis >= estimate::MEASURE_VISIBLE { St::Visible } else { St::Partly };
                            ev["appearance_match"] = json!(r3(vis));
                            r.starts.push((r.frames.len(), "reacquired", ev));
                            redetect = Some(json!({"result": "reacquired", "how": kind, "candidates": local, "rival_scan": scan}));
                        }
                    }
                }
            }
        }
        let p = &f.levels[0];
        let (bm, rm, bsd, rsd) = box_and_ring(p, &r.bx);
        let border = border_contrast(p, &r.bx);
        let rc = a.and_then(|a| ring_change(&a.levels[0], p, &r.bx, g));
        if how.starts_with("reacquired") || how == "given" {
            r.se2 = if how == "reacquired_by_search" { 0.25 } else { 0.0 };
        }
        let pos_se = r.se2.sqrt() + 0.5;
        r.frames.push(FrameRec {
            st,
            vis,
            in_frame,
            bx: sc.to_media(&r.bx),
            how,
            box_mean: bm,
            ring_mean: rm,
            box_sd: bsd,
            ring_sd: rsd,
            border,
            ring_change: rc,
            redetect,
            pos_se,
        });
    }
}

/// Frames whose picture mean leaves and returns (1 to FLASH_MAX_FRAMES frames) while the
/// picture's content stays: (first, end, direction, excursion).
fn global_flashes(means: &[f64], g: &[GlobalPair]) -> Vec<(usize, usize, &'static str, f64)> {
    let mut out = vec![];
    let n = means.len();
    let mut k = 1;
    while k + 1 < n {
        let mut hit = None;
        for len in 1..=FLASH_MAX_FRAMES {
            let e = k + len;
            if e >= n {
                break;
            }
            let base = (means[k - 1] + means[e]) / 2.0;
            let devs: Vec<f64> = (k..e).map(|j| means[j] - base).collect();
            let min_abs = devs.iter().map(|x| x.abs()).fold(f64::INFINITY, f64::min);
            let same = devs.iter().all(|x| x.signum() == devs[0].signum());
            if same && min_abs >= FLASH_GLOBAL_LUMA && (means[e] - means[k - 1]).abs() <= FLASH_RETURN * min_abs {
                // Content stays (the pairs into and out of the flash are not cuts), and most of the
                // picture changes in the flash's direction: one large object flashing is not the
                // picture flashing.
                let into = if devs[0] > 0.0 { g[k - 1].brighter } else { g[k - 1].darker };
                if !g[k - 1].cut && !g[e - 1].cut && into >= FLASH_SPREAD {
                    hit = Some((k, e, if devs[0] > 0.0 { "brighter" } else { "darker" }, devs[0]));
                }
                break;
            }
        }
        if let Some(h) = hit {
            out.push(h);
            k = h.1 + 1;
        } else {
            k += 1;
        }
    }
    out
}

/// Pairs whose displacement leaves the motion predicted from the pairs on either side:
/// (pair, excess, threshold). `None` entries break the series.
fn spikes(d: &[Option<[f64; 2]>], iv: &[f64], floor: &dyn Fn(usize) -> f64) -> Vec<(usize, f64, f64)> {
    let mut out = vec![];
    let speed = |k: usize| d[k].map(|x| [x[0] / iv[k], x[1] / iv[k]]);
    for k in 0..d.len() {
        let Some(dk) = d[k] else { continue };
        let before = if k > 0 { speed(k - 1) } else { None };
        let after = if k + 1 < d.len() { speed(k + 1) } else { None };
        let (pred, mag, factor) = match (before, after) {
            (Some(a), Some(b)) => ([(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0], a[0].hypot(a[1]).max(b[0].hypot(b[1])), JUMP_REL_SPEED),
            (Some(a), None) | (None, Some(a)) => (a, a[0].hypot(a[1]), JUMP_ONE_SIDE),
            (None, None) => continue,
        };
        let p = [pred[0] * iv[k], pred[1] * iv[k]];
        let exc = (dk[0] - p[0]).hypot(dk[1] - p[1]);
        let thr = floor(k).max(factor * mag * iv[k]);
        if exc > thr {
            out.push((k, exc, thr));
        }
    }
    out
}

/// Region events: jumps, flashes, and what happens when the region stops being observed.
fn region_events(
    ctx: &mut Ctx,
    r: &RegionState,
    reference: Option<&RegionState>,
    g: &[GlobalPair],
    iv: &[f64],
    explained: &dyn Fn(usize, &[f64; 4]) -> Option<&'static str>,
) {
    let rid = r.spec.id.as_str();
    let n = r.frames.len();
    let piece_of = pieces(r, g);
    // Position jumps: the residual after the picture's motion when it is measured on the pair and
    // both neighbours, else the region's own displacement when the picture's is measured on none
    // of them (it cannot then be told from a jump of the picture).
    let same_piece = |k: usize| piece_of[k].is_some() && piece_of[k] == piece_of[k + 1];
    let series: Vec<Option<[f64; 2]>> = (0..r.pairs.len())
        .map(|k| {
            let p = &r.pairs[k];
            if !same_piece(k) || g[k].long {
                return None;
            }
            let d = p.d?;
            match p.g {
                Some(gd) => Some([d[0] - gd[0], d[1] - gd[1]]),
                None => Some(d),
            }
        })
        .collect();
    let gknown: Vec<bool> = r.pairs.iter().map(|p| p.g.is_some()).collect();
    // The relative floor uses the region's size where the pair starts (its current size).
    let size_at = |k: usize| r.frames.get(k).map_or(40.0, |f| f.bx[2].min(f.bx[3]));
    for (k, exc, thr) in spikes(&series, iv, &|k| JUMP_MIN_PX.max(JUMP_REL_SIZE * size_at(k))) {
        let mixed =
            (k > 0 && series[k - 1].is_some() && gknown[k - 1] != gknown[k]) || (k + 1 < series.len() && series[k + 1].is_some() && gknown[k + 1] != gknown[k]);
        if let Some(why) = explained(k + 1, &r.frames[k + 1].bx) {
            ctx.undetermined(
                Some("position_jump"),
                Some(rid),
                k + 1,
                k + 2,
                "the region's displacement changed during a change of the whole picture",
                json!({"explained_by": why}),
            );
            continue;
        }
        if !gknown[k] && g[k].status != "measured" && g.get(k).is_some_and(|x| x.status == "unknown") {
            ctx.undetermined(
                Some("position_jump"),
                Some(rid),
                k + 1,
                k + 2,
                "the picture's own motion is unknown on this pair: a jump of the picture cannot be excluded",
                json!({"excess_px": r3(exc)}),
            );
            continue;
        }
        if mixed {
            ctx.undetermined(
                Some("position_jump"),
                Some(rid),
                k + 1,
                k + 2,
                "the picture's motion is measured on only part of the neighbouring pairs",
                json!({"excess_px": r3(exc)}),
            );
            continue;
        }
        let d = r.pairs[k].d.unwrap();
        // The reference moved the same way on that pair: the region moved with it.
        if let Some(rf) = reference {
            if let (Some(a), Some(b)) = (rf.pairs.get(k).and_then(|p| p.d), Some(d)) {
                let both = (a[0] - b[0]).hypot(a[1] - b[1]) <= 0.5 * b[0].hypot(b[1]).max(JUMP_MIN_PX);
                if both {
                    ctx.undetermined(
                        Some("position_jump"),
                        Some(rid),
                        k + 1,
                        k + 2,
                        "the reference region moved the same way on this pair: the region's jump is shared",
                        json!({"excess_px": r3(exc), "reference": rf.spec.id}),
                    );
                    continue;
                }
            }
        }
        ctx.region(
            "position_jump",
            rid,
            k + 1,
            k + 2,
            r.frames[k + 1].bx,
            json!({"displacement_px": [r3(d[0]), r3(d[1])], "relative_to_picture": gknown[k], "excess_px": r3(exc), "threshold_px": r3(thr), "translation_se_px": r.pairs[k].t_se.map(r4)}),
            vec!["the region moved unlike its own motion on the pairs before and after"],
            vec!["a jump of the object", "a restart of an interrupted animation from another place", "a one-sample snap the design intends"],
        );
    }
    // Scale jumps (log scale, relative to the picture's scale when known).
    let ls: Vec<Option<[f64; 2]>> = (0..r.pairs.len())
        .map(|k| {
            let p = &r.pairs[k];
            if !same_piece(k) || g[k].long {
                return None;
            }
            let s = p.scale?.0 / p.gscale.unwrap_or(1.0);
            Some([s.ln(), 0.0])
        })
        .collect();
    for (k, exc, thr) in spikes(&ls, iv, &|_| SCALE_JUMP_MIN) {
        if let Some(why) = explained(k + 1, &r.frames[k + 1].bx) {
            ctx.undetermined(
                Some("scale_jump"),
                Some(rid),
                k + 1,
                k + 2,
                "the region's scale changed during a change of the whole picture",
                json!({"explained_by": why}),
            );
            continue;
        }
        let s = r.pairs[k].scale.unwrap();
        ctx.region(
            "scale_jump",
            rid,
            k + 1,
            k + 2,
            r.frames[k + 1].bx,
            json!({"scale": r4(s.0), "scale_se": r4(s.1), "log_excess": r4(exc), "threshold": r4(thr)}),
            vec!["the region's scale changed unlike its own scale change on the pairs before and after"],
            vec!["a scale step of the object", "an intended squash or pop"],
        );
    }
    // Relocations: a piece that starts by search right after the previous one ended, at another
    // place or size.
    for (i, (s, reason, _)) in r.starts.iter().enumerate() {
        if i == 0 || *reason != "reacquired" || *s == 0 || !r.frames[*s - 1].st.observed() {
            continue;
        }
        let (a, b) = (&r.frames[*s - 1], &r.frames[*s]);
        let ca = [a.bx[0] + a.bx[2] / 2.0, a.bx[1] + a.bx[3] / 2.0];
        let cb = [b.bx[0] + b.bx[2] / 2.0, b.bx[1] + b.bx[3] / 2.0];
        let v = if *s >= 2 { r.pairs[*s - 2].d.map(|d| [d[0] / iv[*s - 2], d[1] / iv[*s - 2]]) } else { None };
        let pred = v.map_or([0.0, 0.0], |v| [v[0] * iv[*s - 1], v[1] * iv[*s - 1]]);
        let exc = (cb[0] - ca[0] - pred[0]).hypot(cb[1] - ca[1] - pred[1]);
        let thr = JUMP_MIN_PX.max(JUMP_REL_SIZE * size_at(*s - 1)).max(JUMP_ONE_SIDE * v.map_or(0.0, |v| v[0].hypot(v[1])) * iv[*s - 1]);
        if explained(*s, &r.frames[*s].bx).is_none() && exc > thr {
            ctx.region(
                "position_jump",
                rid,
                *s,
                *s + 1,
                b.bx,
                json!({"excess_px": r3(exc), "threshold_px": r3(thr), "found_by": "search"}),
                vec!["the region's appearance was found away from where its motion leads"],
                vec!["a jump of the object"],
            );
        }
        let sr = (b.bx[2] * b.bx[3] / (a.bx[2] * a.bx[3])).sqrt();
        if explained(*s, &r.frames[*s].bx).is_none() && sr.ln().abs() > SEARCH_SCALE_JUMP {
            ctx.region(
                "scale_jump",
                rid,
                *s,
                *s + 1,
                b.bx,
                json!({"scale": r4(sr), "found_by": "search"}),
                vec!["the region's appearance was found at another size"],
                vec!["a scale step of the object"],
            );
        }
    }
    // Flashes of the region alone: its contrast against its ring leaves and returns while its
    // appearance stays and its ring does not.
    let c: Vec<Option<f64>> = r
        .frames
        .iter()
        .map(|f| (f.st.observed() && f.vis >= estimate::REACQUIRE && f.box_mean.is_finite() && f.ring_mean.is_finite()).then_some(f.box_mean - f.ring_mean))
        .collect();
    let mut k = 1;
    while k + 1 < n {
        let mut hit = None;
        for len in 1..=FLASH_MAX_FRAMES {
            let e = k + len;
            if e >= n {
                break;
            }
            let (Some(c0), Some(c1)) = (c[k - 1], c[e]) else { break };
            if (k..e).any(|j| c[j].is_none()) {
                break;
            }
            let base = (c0 + c1) / 2.0;
            let devs: Vec<f64> = (k..e).map(|j| c[j].unwrap() - base).collect();
            let min_abs = devs.iter().map(|x| x.abs()).fold(f64::INFINITY, f64::min);
            if devs.iter().all(|x| x.signum() == devs[0].signum()) && min_abs >= FLASH_REGION_LUMA && (c1 - c0).abs() <= FLASH_RETURN * min_abs {
                let rbase = (r.frames[k - 1].ring_mean + r.frames[e].ring_mean) / 2.0;
                let ring_dev = (k..e).map(|j| (r.frames[j].ring_mean - rbase).abs()).fold(0.0, f64::max);
                if ring_dev <= FLASH_RETURN * min_abs && (k..e).all(|j| explained(j, &r.frames[j].bx).is_none()) {
                    hit = Some((k, e, devs[0], ring_dev));
                }
                break;
            }
        }
        if let Some((s, e, dev, rd)) = hit {
            ctx.region(
                "flash",
                rid,
                s,
                e,
                r.frames[s].bx,
                json!({"contrast_excursion_luma": r3(dev), "ring_excursion_luma": r3(rd), "appearance_match": r3(r.frames[s].vis)}),
                vec!["the region's brightness against its surroundings left and returned while its appearance stayed and its surroundings did not change"],
                vec!["a flash of this object", "an intended highlight"],
            );
            if let Some(last) = ctx.events.last_mut() {
                last["direction"] = json!(if dev > 0.0 { "brighter" } else { "darker" });
            }
            k = e + 1;
        } else {
            k += 1;
        }
    }
    // Episodes: from the first frame the region is not fully visible to its return.
    let mut k = 1;
    while k < n {
        let st = r.frames[k].st;
        if st == St::Visible || !r.frames[k - 1].st.observed() || matches!(st, St::Ended | St::Unknown) {
            k += 1;
            continue;
        }
        let s = k;
        let mut e = k;
        while e < n && r.frames[e].st != St::Visible && r.frames[e].st != St::Ended {
            e += 1;
        }
        let returned = e < n && r.frames[e].st == St::Visible;
        k = e.max(s + 1);
        // What the pixels show in the region's own box, apart from whose appearance it is: the
        // appearance is present when the region is observed, or when it is lost but its
        // appearance is back in its box (`ambiguous_identity` or `identity_unverified` there);
        // missing when it is lost and its box does not show it. A look-alike found elsewhere is
        // not the region's appearance in its box.
        let present = |j: usize| {
            let f = &r.frames[j];
            f.st.observed() || (matches!(f.st, St::Ambiguous | St::Unverified) && f.vis >= estimate::REACQUIRE && f.in_frame > 0.0)
        };
        let missing = |j: usize| matches!(r.frames[j].st, St::Hidden | St::Ambiguous | St::Unverified) && !present(j);
        // Each interval where the appearance is missing from the box, and the frame it comes
        // back (`e`, the episode's end, when it does not within the episode): one pass.
        let mut runs: Vec<(usize, usize)> = vec![];
        let mut j = s;
        while j < e {
            if missing(j) {
                let h = j;
                j += 1;
                while j < e && !present(j) {
                    j += 1;
                }
                runs.push((h, j));
            } else {
                j += 1;
            }
        }
        let outside = (s..e).any(|j| r.frames[j].st == St::Outside);
        // Without a missing interval (partly visible, or inside a blend), a change of the whole
        // picture at the episode's onset explains it; intervals are explained one by one below.
        if runs.is_empty() {
            if let Some(why) = explained(s, &r.frames[s].bx) {
                ctx.undetermined(None, Some(rid), s, e, "the region changed during a change of the whole picture", json!({"explained_by": why}));
                continue;
            }
        }
        if outside && runs.is_empty() {
            continue;
        }
        // What is missing lies outside the picture: the region is leaving it, nothing covers it.
        let leaving = (s..e).all(|j| r.frames[j].in_frame < 0.95 && (r.frames[j].in_frame == 0.0 || r.frames[j].vis >= r.frames[j].in_frame - 0.15));
        if leaving {
            continue;
        }
        if runs.is_empty() {
            // Partly visible throughout: something covers part of it.
            ctx.region(
                "occlusion",
                rid,
                s,
                e,
                r.frames[s].bx,
                json!({"extent": "partial", "appearance_match_min": r3((s..e).map(|j| r.frames[j].vis).fold(1.0, f64::min))}),
                vec!["part of the region's appearance is missing from its box"],
                vec!["an occluding layer", "a partial change of the object's appearance"],
            );
            continue;
        }
        let why_at = |b: usize| {
            let rd = r.frames[b].redetect.clone().unwrap_or(Value::Null);
            (rd["why"].as_str().unwrap_or("its identity could not be checked").to_string(), rd)
        };
        // The appearance is in the box but only in part (an onset or a recovery of a cover).
        let partial = |j: usize| present(j) && r.frames[j].vis < estimate::MEASURE_VISIBLE;
        let mut prev_end = s;
        for (i, &(h, b)) in runs.iter().enumerate() {
            // The interval's onset: the episode's start for the first; for a later one, the
            // frames just before it where the box showed the appearance only in part.
            let seg_start = if i == 0 {
                s
            } else {
                let mut a = h;
                while a > prev_end && partial(a - 1) {
                    a -= 1;
                }
                a
            };
            let next_start = runs.get(i + 1).map_or(e, |x| x.0);
            // The return to the box: inside the episode, or the region observed at its end; none
            // at the end of the analysis or at a cut.
            let back = if b < e { Some(b) } else { returned.then_some(e) };
            // A change of the whole picture from the onset to the loss explains this interval
            // (and only this one): undetermined up to its return to the box.
            if let Some(why) = (seg_start..=h).find_map(|j| explained(j, &r.frames[j].bx)) {
                let end = back.unwrap_or(e);
                ctx.undetermined(None, Some(rid), seg_start, end, "the region changed during a change of the whole picture", json!({"explained_by": why}));
                prev_end = end;
                continue;
            }
            // Whether the return is the region's: taken up (observed), or not established.
            let verified = back.is_some_and(|x| r.frames[x].st.observed());
            let gradual = h > seg_start;
            // The ring's change over the pair into the loss, unless the whole picture changed
            // over that pair (a flash or a blend changes every ring).
            let rc = r.frames[h].ring_change.filter(|_| h == 0 || explained(h - 1, &r.frames[h - 1].bx).is_none());
            let recent: Vec<f64> = (h.saturating_sub(8)..h).filter(|&j| present(j)).map(|j| r.frames[j].border).filter(|x| x.is_finite()).collect();
            let ref_border = median(&recent);
            let border_gone = ref_border.is_some_and(|b| r.frames[h].border < BORDER_DROP * b);
            // A layer that went leaves its surroundings showing in its box; new content in its
            // place (a changed title on the same panel) keeps a box unlike its ring.
            let fh = &r.frames[h];
            let (bsd, rsd) = (fh.box_sd.max(REVEAL_SD_FLOOR), fh.ring_sd.max(REVEAL_SD_FLOOR));
            let mean_gap = (fh.box_mean - fh.ring_mean).abs();
            let revealed = bsd / rsd <= REVEAL_SD_RATIO && rsd / bsd <= REVEAL_SD_RATIO && mean_gap <= (REVEAL_MEAN_SD * rsd).max(REVEAL_MEAN_FLOOR);
            let covered = gradual || rc.is_some_and(|x| x >= RING_CHANGED);
            let ev = json!({"appearance_match": r3(r.frames[h].vis), "ring_changed_share": rc.map(r3), "border_contrast": r3(r.frames[h].border),
                            "border_contrast_before": ref_border.map(r3), "gradual_onset": gradual,
                            "box_vs_ring": {"mean_difference": r3(mean_gap), "box_sd": r3(fh.box_sd), "ring_sd": r3(fh.ring_sd), "surroundings_shown": revealed}});
            let end = back.unwrap_or(e);
            let len = end - h;
            let short = back.is_some() && len <= GAP_MAX_FRAMES;
            // An occlusion lasts until the box shows the appearance fully again: through the
            // recovery frames where it shows only part of it, never into the next interval.
            let occ_end = match back {
                Some(x) => {
                    let mut z = x;
                    while z < next_start && partial(z) {
                        z += 1;
                    }
                    z
                }
                None => e,
            };
            prev_end = if covered { occ_end } else { end };
            if covered {
                ctx.region(
                    "occlusion",
                    rid,
                    seg_start,
                    occ_end,
                    r.frames[seg_start].bx,
                    json!({"extent": "full", "onset": ev}),
                    vec![if gradual { "the region's appearance went gradually" } else { "the region's surroundings changed with it: something covered it" }],
                    vec!["an occluding layer", "an object passing in front"],
                );
            } else if back.is_none() && len <= GAP_MAX_FRAMES {
                // Cut off by the end of the analysis or a cut: a gap and a disappearance cannot
                // be told apart.
                ctx.undetermined(
                    None,
                    Some(rid),
                    h,
                    end,
                    &format!(
                        "the region's appearance is missing from its box over the last {len} frame(s) before {}: whether it comes back is not seen",
                        if end < n { "a cut" } else { "the end of the analysis" }
                    ),
                    ev,
                );
            } else if short && !verified {
                // The gap is measured; whether what came back is the region is not.
                let (why, rd) = why_at(end);
                let mut evd = ev.clone();
                evd["return"] = rd;
                ctx.undetermined(
                    Some("transient_gap"),
                    Some(rid),
                    h,
                    end,
                    &format!(
                        "the region's appearance was missing from its box for {} frame(s), its surroundings unchanged, and an appearance like it came back there: {why}",
                        len
                    ),
                    evd,
                );
            } else if short {
                ctx.region(
                    "transient_gap",
                    rid,
                    h,
                    end,
                    r.frames[h].bx,
                    ev,
                    vec!["the region's appearance was missing, its surroundings unchanged, and it came back within a few frames"],
                    vec!["a layer not drawn for a frame or two", "a capture or composition fault", "an intended blink"],
                );
            } else if border_gone && revealed {
                ctx.region(
                    "disappearance",
                    rid,
                    h,
                    end,
                    r.frames[h].bx,
                    ev,
                    vec!["the region's layer and its edges went, its surroundings unchanged, and its box now shows what surrounds it"],
                    vec!["the object was removed or hidden", "an intended despawn"],
                );
            } else {
                ctx.region(
                    "content_change",
                    rid,
                    h,
                    h + 1,
                    r.frames[h].bx,
                    ev,
                    vec![if border_gone {
                        "the region's appearance and edge contrast went while its surroundings stayed, and its box does not show what surrounds it: new content in the same place"
                    } else {
                        "the region's appearance went while its edges and surroundings stayed: new content in the same place"
                    }],
                    vec!["a title or label changed", "a texture or state change"],
                );
            }
            // How it came back.
            match back {
                Some(x) if !covered && border_gone && revealed && len > GAP_MAX_FRAMES => {
                    if verified {
                        let start = r.starts.iter().find(|y| y.0 == x);
                        ctx.region(
                            "reappearance",
                            rid,
                            x,
                            x + 1,
                            r.frames[x].bx,
                            json!({"identity": start.map(|y| y.2.clone()), "blind_frames": x - h}),
                            vec!["the region's appearance returned after it had gone; nothing is filled in between"],
                            vec!["the object returned", "another object that looks the same"],
                        );
                    } else {
                        let (why, rd) = why_at(x);
                        ctx.undetermined(
                            Some("reappearance"),
                            Some(rid),
                            x,
                            x + 1,
                            &format!("an appearance like the region's came back to its box after it had gone: {why}"),
                            rd,
                        );
                    }
                }
                Some(_) => {}
                None => {
                    // No return to its box: a look-alike found elsewhere, whose identity is not
                    // established, may be the region.
                    if let Some(j) = (h..next_start.min(n)).find(|&j| matches!(r.frames[j].st, St::Ambiguous | St::Unverified)) {
                        let (why, rd) = why_at(j);
                        ctx.undetermined(Some("reappearance"), Some(rid), j, j + 1, &why, rd);
                    }
                }
            }
        }
    }
}

fn median(v: &[f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    Some(s[s.len() / 2])
}

/// The piece of each frame: runs of observed frames without a break (a loss, a cut, a timing
/// gap, or a new start).
fn pieces(r: &RegionState, g: &[GlobalPair]) -> Vec<Option<usize>> {
    let mut out = vec![None; r.frames.len()];
    let mut piece = 0;
    for k in 0..r.frames.len() {
        if !r.frames[k].st.observed() {
            continue;
        }
        let new = k == 0 || out[k - 1].is_none() || g[k - 1].long || g[k - 1].cut || r.starts.iter().any(|s| s.0 == k);
        if new {
            piece += 1;
        }
        out[k] = Some(piece);
    }
    out
}

fn track_json(r: &RegionState, ctx: &Ctx, iv: &[f64], g: &[GlobalPair]) -> Value {
    let piece_of = pieces(r, g);
    let mut pieces_json: Vec<Value> = vec![];
    let mut k = 0;
    while k < r.frames.len() {
        let Some(p) = piece_of[k] else {
            k += 1;
            continue;
        };
        let s = k;
        while k < r.frames.len() && piece_of[k] == Some(p) {
            k += 1;
        }
        let e = k - 1;
        let start = r.starts.iter().find(|x| x.0 == s);
        let start_reason = start.map_or(if s == 0 { "given" } else { "continued" }, |x| x.1);
        let end_reason = if e + 1 >= r.frames.len() {
            "end_of_analysis"
        } else {
            match r.frames[e + 1].st {
                St::Ended => "cut",
                St::Hidden => "lost",
                St::Outside => "left_the_picture",
                St::Ambiguous => "identity_ambiguous",
                St::Unverified => "identity_unverified",
                St::Unknown => "unknown",
                St::InTransition => "transition",
                _ => {
                    if r.starts.iter().any(|x| x.0 == e + 1) {
                        "relocated"
                    } else {
                        "timing_gap_or_unmeasured_pair"
                    }
                }
            }
        };
        let measured = (s..e).filter(|&j| r.pairs[j].d.is_some()).count();
        pieces_json.push(json!({
            "piece": p, "from": ctx.first + s, "to": ctx.first + e,
            "start": {"reason": start_reason, "identity": start.map(|x| x.2.clone())},
            "end": {"reason": end_reason},
            "frames": e - s + 1, "measured_pairs": measured,
        }));
    }
    // Observations.
    let mut obs = vec![];
    let mut cum_scale: Option<f64> = None;
    let mut cum_se2 = 0.0;
    let mut speeds: Vec<f64> = vec![];
    let mut accels: Vec<f64> = vec![];
    for k in 0..r.frames.len() {
        let f = &r.frames[k];
        let observed = f.st.observed();
        let same = k > 0 && piece_of[k].is_some() && piece_of[k] == piece_of[k - 1];
        if !same {
            cum_scale = observed.then_some(1.0);
            cum_se2 = 0.0;
        }
        let pr = (k > 0).then(|| &r.pairs[k - 1]);
        let vel = pr.filter(|_| same).and_then(|p| p.d).map(|d| [d[0] / iv[k - 1], d[1] / iv[k - 1]]);
        if same {
            match (cum_scale, pr.and_then(|p| p.scale)) {
                (Some(c), Some(s)) => {
                    cum_scale = Some(c * s.0);
                    cum_se2 += (s.1 / s.0).powi(2);
                }
                _ => cum_scale = None,
            }
        }
        let prev_vel = (k >= 2 && same && piece_of[k - 2] == piece_of[k]).then(|| r.pairs[k - 2].d.map(|d| [d[0] / iv[k - 2], d[1] / iv[k - 2]])).flatten();
        let acc = match (vel, prev_vel) {
            (Some(v1), Some(v0)) => {
                let dt = (iv[k - 1] + iv[k - 2]) / 2.0;
                Some([(v1[0] - v0[0]) / dt, (v1[1] - v0[1]) / dt])
            }
            _ => None,
        };
        if let Some(v) = vel {
            speeds.push(v[0].hypot(v[1]));
        }
        if let Some(a) = acc {
            accels.push(a[0].hypot(a[1]));
        }
        let se = pr.filter(|_| same).and_then(|p| p.t_se);
        let pos_known = f.st == St::Visible;
        obs.push(json!({
            "pos": ctx.first + k, "pts": ctx.ticks[k], "pts_s": ctx.pts_s[k], "state": f.st.name(), "piece": piece_of[k],
            "box": rbox(f.bx), "box_source": f.how,
            "centre_px": if pos_known { json!([r3(f.bx[0] + f.bx[2] / 2.0), r3(f.bx[1] + f.bx[3] / 2.0)]) } else { Value::Null },
            "scale_in_piece": if pos_known { cum_scale.map(r6) } else { None },
            "scale_in_piece_se": if pos_known && cum_scale.is_some() { Some(r6(cum_se2.sqrt())) } else { None },
            "appearance_match": r3(f.vis), "in_frame_fraction": r3(f.in_frame),
            "velocity_px_s": vel.map(|v| [r3(v[0]), r3(v[1])]),
            "velocity_se_px_s": se.filter(|_| vel.is_some()).map(|s| r3(s / iv[k - 1])),
            "acceleration_px_s2": acc.map(|a| [r3(a[0]), r3(a[1])]),
            "pair_status": pr.map(|p| p.status), "pair_reasons": pr.map(|p| p.reasons.clone()), "pair_confidence": pr.filter(|p| p.status != "unknown").map(|p| r3(p.confidence)),
            "redetection": f.redetect,
        }));
    }
    let mut counts = Map::new();
    for f in &r.frames {
        let n = counts.get(f.st.name()).and_then(Value::as_u64).unwrap_or(0);
        counts.insert(f.st.name().into(), json!(n + 1));
    }
    let total = obs.len();
    obs.truncate(MAX_OBSERVATIONS);
    let max = |v: &[f64]| v.iter().copied().fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x)))).map(r3);
    json!({
        "role": r.spec.role, "declared_target": r.target,
        "states": counts,
        "pieces": pieces_json,
        "rival_scans": {"made": r.scan.made, "work_samples": r.scan.work, "not_made": {
            Miss::Allowance.code(): r.scan.missed[Miss::Allowance as usize], Miss::Saturated.code(): r.scan.missed[Miss::Saturated as usize],
            Miss::NoTemplate.code(): r.scan.missed[Miss::NoTemplate as usize]}},
        "kinematics": {"speed_max_px_s": max(&speeds), "acceleration_max_px_s2": max(&accels), "pairs_with_velocity": speeds.len(), "pairs_with_acceleration": accels.len()},
        "observations_total": total, "observations_listed": obs.len(),
        "observations": obs,
    })
}

/// The lag between two regions' motions: the shift of one velocity series that best matches the
/// other's, when both move enough and the match is clearly better than without a shift.
fn layer_lag(ctx: &mut Ctx, a: &RegionState, b: &RegionState, iv: &[f64]) -> Option<Value> {
    let v = |r: &RegionState| -> Vec<Option<[f64; 2]>> { r.pairs.iter().enumerate().map(|(k, p)| p.d.map(|d| [d[0] / iv[k], d[1] / iv[k]])).collect() };
    let (va, vb) = (v(a), v(b));
    let n = va.len() as i32;
    let corr = |lag: i32| -> Option<(f64, usize)> {
        let (mut dot, mut na, mut nb, mut m) = (0.0, 0.0, 0.0, 0usize);
        for k in 0..n {
            let j = k + lag;
            if j < 0 || j >= n {
                continue;
            }
            if let (Some(x), Some(y)) = (va[k as usize], vb[j as usize]) {
                dot += x[0] * y[0] + x[1] * y[1];
                na += x[0] * x[0] + x[1] * x[1];
                nb += y[0] * y[0] + y[1] * y[1];
                m += 1;
            }
        }
        (m >= LAG_MIN_PAIRS && na > 0.0 && nb > 0.0).then(|| (dot / (na * nb).sqrt(), m))
    };
    let base = json!({"leader_candidate": a.spec.id, "other": b.spec.id});
    let c0 = corr(0);
    let mut best: Option<(i32, f64, usize)> = None;
    for lag in -LAG_MAX..=LAG_MAX {
        if let Some((c, m)) = corr(lag) {
            if best.is_none_or(|b| c > b.1) {
                best = Some((lag, c, m));
            }
        }
    }
    let rms = |vs: &[Option<[f64; 2]>]| {
        // Per pair: the speed of that pair times that pair's own interval.
        let s: Vec<f64> = vs.iter().enumerate().filter_map(|(k, x)| x.map(|x| x[0].hypot(x[1]) * iv[k])).collect();
        (s.iter().map(|x| x * x).sum::<f64>() / s.len().max(1) as f64).sqrt()
    };
    let (ra, rb) = (rms(&va), rms(&vb));
    let mut row = base;
    row["correlation_at_zero"] = json!(c0.map(|c| r4(c.0)));
    let Some((lag, c, m)) = best else {
        row["status"] = json!("unknown");
        row["why"] = json!(format!("fewer than {LAG_MIN_PAIRS} pairs measured on both regions"));
        return Some(row);
    };
    if ra < 0.5 || rb < 0.5 {
        row["status"] = json!("unobservable");
        row["why"] = json!("a region moves less than 0.5 px per pair: a lag cannot be measured");
        return Some(row);
    }
    // Sub-frame refinement by a parabola through the neighbours.
    let refine = match (corr(lag - 1), corr(lag + 1)) {
        (Some(l), Some(h)) => {
            let curv = l.0 - 2.0 * c + h.0;
            if curv < 0.0 {
                (0.5 * (l.0 - h.0) / curv).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        }
        _ => 0.0,
    };
    let lagf = lag as f64 + refine;
    row["best_lag_frames"] = json!(r3(lagf));
    row["correlation"] = json!(r4(c));
    row["pairs"] = json!(m);
    let med = median(iv).unwrap_or(0.0);
    // The shift must explain the mismatch: the motions differ at no lag, and much less at the lag.
    let mismatch = |lag: i32| -> Option<f64> {
        let (mut e, mut nrm, mut m) = (0.0, 0.0, 0usize);
        for k in 0..n {
            let j = k + lag;
            if j < 0 || j >= n {
                continue;
            }
            if let (Some(x), Some(y)) = (va[k as usize], vb[j as usize]) {
                e += (x[0] - y[0]).powi(2) + (x[1] - y[1]).powi(2);
                nrm += x[0] * x[0] + x[1] * x[1];
                m += 1;
            }
        }
        (m >= LAG_MIN_PAIRS && nrm > 0.0).then(|| (e / nrm).sqrt())
    };
    let (m0, ml) = (mismatch(0), mismatch(lag));
    row["mismatch_at_zero"] = json!(m0.map(r4));
    row["mismatch_at_lag"] = json!(ml.map(r4));
    let explains = matches!((m0, ml), (Some(a), Some(b)) if a >= LAG_MISMATCH && b <= LAG_EXPLAINED * a);
    if lag != 0 && c >= LAG_CORR && explains {
        let (leader, follower, lf) = if lag > 0 { (a, b, lagf) } else { (b, a, -lagf) };
        row["status"] = json!("lag");
        row["leader"] = json!(leader.spec.id);
        row["follower"] = json!(follower.spec.id);
        row["lag_frames"] = json!(r3(lf));
        row["lag_s"] = json!(r6(lf * med));
        let s = follower.frames.iter().position(|f| f.st.observed()).unwrap_or(0);
        let i = ctx.region(
            "layer_lag",
            &follower.spec.id,
            s,
            follower.frames.len(),
            follower.frames[s].bx,
            json!({"correlation": r4(c), "correlation_at_zero": c0.map(|x| r4(x.0)), "pairs": m, "median_interval_s": r6(med)}),
            vec!["one region repeats the other's motion some frames later"],
            vec!["a layer updated late", "an intended follow-through"],
        );
        let e = &mut ctx.events[i];
        e["leader"] = json!(leader.spec.id);
        e["follower"] = json!(follower.spec.id);
        e["lag_frames"] = json!(r3(lf));
        e["lag_s"] = json!(r6(lf * med));
    } else {
        row["status"] = json!(if lag == 0 && c >= LAG_CORR { "in_step" } else { "no_clear_lag" });
    }
    Some(row)
}

fn conventions() -> Value {
    json!({
        "space": "media pixels: the decoded picture as displayed, as `retina inspect --crop` counts them; origin at the top-left corner, x right, y down; never engine or manifest coordinates",
        "positions": "pos is the absolute presentation index (`retina inspect --frame`), pts its stored timestamp in the media's time base and pts_s in seconds; an event's frames are [first, end): first is the first frame that shows it, and its pts and pts_s are those of its first and last frames",
        "velocity": "displacement of the box centre over the pair's own interval between stored timestamps, media pixels per second; acceleration is the change of velocity over the mean of the two intervals; both only inside one track piece",
        "observations": "visible: the region's appearance is found in its box (appearance_match at least 0.75): its centre and box are a pixel observation; partly_visible: 0.25 to 0.75, the box is an estimate; hidden, outside, ambiguous_identity, identity_unverified (back, but no scan could check its identity: redetection.cause), in_transition (inside a blend: each picture mixes two), unknown, ended: no observation, the box is where it was held",
        "scale_in_piece": "the product of the measured scales since the piece started, only while every pair has one; null otherwise (a missing scale is never 1)",
        "identity": "a piece starts where the region was given or where it was taken up again: its appearance at its last place, or found once, and only once, nearby, with no look-alike anywhere in the picture at the loss or at the return; never across a cut",
    })
}

fn thresholds() -> Value {
    let mut t = json!({
        "cut_thumbnail_correlation": CUT_NCC, "blend_rms_luma": BLEND_RMS, "blend_cosine": BLEND_COS, "blend_residual": BLEND_RESIDUAL,
        "blend_spread": BLEND_SPREAD, "fade_endpoint_correlation": FADE_NCC, "dissolve_share": DISSOLVE_SHARE,
        "flash_global_luma": FLASH_GLOBAL_LUMA,
        "flash_region_luma": FLASH_REGION_LUMA, "flash_return_share": FLASH_RETURN, "flash_spread": FLASH_SPREAD, "flash_max_frames": FLASH_MAX_FRAMES,
        "jump_min_px": JUMP_MIN_PX, "jump_rel_size": JUMP_REL_SIZE, "jump_rel_speed": JUMP_REL_SPEED, "jump_one_side": JUMP_ONE_SIDE,
        "scale_jump_min_log": SCALE_JUMP_MIN, "ring_changed_share": RING_CHANGED, "ring_pixel_luma": RING_PIXEL, "border_drop": BORDER_DROP,
        "gap_max_frames": GAP_MAX_FRAMES, "redetect_correlation": REDETECT_NCC, "redetect_margin": REDETECT_MARGIN, "redetect_radius_sides": REDETECT_RADIUS,
        "redetect_scales": REDETECT_SCALES, "lag_max_frames": LAG_MAX, "lag_min_pairs": LAG_MIN_PAIRS, "lag_correlation": LAG_CORR, "lag_mismatch": LAG_MISMATCH, "lag_explained": LAG_EXPLAINED,
        "size_keep": SIZE_KEEP, "search_scale_jump_log": SEARCH_SCALE_JUMP,
        "still_px": checks::STILL_PX, "still_log_scale": checks::STILL_LOG_SCALE, "settle_min_s": checks::SETTLE_MIN_S, "response_window_s": checks::RESPONSE_WINDOW_S,
        "appearance_visible": estimate::MEASURE_VISIBLE, "appearance_min": estimate::VIS_MIN, "reacquire_appearance": estimate::REACQUIRE,
    });
    t["release"] = json!({"displaced_px": checks::DISPLACED_PX, "displaced_log_scale": checks::DISPLACED_LOG_SCALE, "away_px": checks::AWAY_PX, "away_log_scale": checks::AWAY_LOG_SCALE});
    t["declared_positions"] = json!({"min_samples": checks::POSITION_MIN_SAMPLES, "tolerance_px": checks::POSITION_TOL_PX, "path_min_px": checks::PATH_MIN_PX,
        "path_angle_deg": checks::PATH_ANGLE_DEG, "path_length_ratio": checks::PATH_RATIO, "samples_per_check": checks::POSITION_SAMPLES,
        "deviation_strong": checks::DEVIATION_STRONG});
    t["slow_blend"] = json!({"frames_apart": SLOW_LAG, "kept_thumbnails": RUN_STORE, "edge_weight": BLEND_EDGE, "step_max": BLEND_STEP_MAX});
    t["surroundings_shown"] =
        json!({"sd_ratio": REVEAL_SD_RATIO, "sd_floor_luma": REVEAL_SD_FLOOR, "mean_sds": REVEAL_MEAN_SD, "mean_floor_luma": REVEAL_MEAN_FLOOR});
    t["rival_scan"] = json!({"positions": SCAN_POSITIONS, "correlation": SCAN_NCC, "max_peaks": SCAN_PEAKS, "work_max_samples": SCAN_WORK_MAX,
        "allowance_per_frame_samples": SCAN_ALLOWANCE_PER_FRAME, "allowance_cap_samples": SCAN_ALLOWANCE_CAP,
        "allowance": "per region: earned with each analysed frame up to the cap; a scan at a return leaves enough for one at the next loss"});
    t["curve_floor"] = json!(checks::CURVE_FLOOR);
    t["list_sample"] = json!(checks::SAMPLE_LIST);
    t["redetect_template_side"] = json!(TEMPLATE_SIDE);
    t["redetect_positions"] = json!(SEARCH_POSITIONS);
    t
}

/// A short plain-text summary.
pub fn text(r: &Value) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    let _ = writeln!(s, "motion track (RM-04 development preview): report {}", r["report_version"]);
    if r["measured"] != json!(true) {
        let _ = writeln!(s, "invalid session: nothing measured");
        for e in r["session"]["errors"].as_array().into_iter().flatten().take(20) {
            let _ = writeln!(s, "  error {}: {}", e["code"].as_str().unwrap_or(""), e["message"].as_str().unwrap_or(""));
        }
        return s;
    }
    let md = &r["media"];
    let _ = writeln!(
        s,
        "{} {}x{}: frames {}..{} of {}, tracker {}",
        md["codec"].as_str().unwrap_or(""),
        md["width"],
        md["height"],
        md["analysed"][0],
        md["analysed"][1],
        md["frames"],
        r["method"]["tracker"].as_str().unwrap_or("")
    );
    for (id, t) in r["tracks"].as_object().into_iter().flatten() {
        let states = t["states"].as_object().map(|o| o.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        let _ = writeln!(s, "{id} ({}): {} pieces; {states}", t["role"].as_str().unwrap_or(""), t["pieces"].as_array().map_or(0, Vec::len));
    }
    let _ =
        writeln!(s, "events: {} ({} undetermined); alignment {}", r["events_total"], r["undetermined_total"], r["alignment"]["status"].as_str().unwrap_or(""));
    for e in r["events"].as_array().into_iter().flatten().filter(|e| e["status"] != "undetermined").take(20) {
        let _ = writeln!(
            s,
            "  {} {}{} frames {}..{} ({} s){}",
            e["class"].as_str().unwrap_or(""),
            e["region"].as_str().unwrap_or("picture"),
            e["direction"].as_str().map(|d| format!(" {d}")).unwrap_or_default(),
            e["frames"][0],
            e["frames"][1],
            e["pts_s"][0],
            if e["status"] == "informational" { " (informational)" } else { "" }
        );
    }
    let _ = writeln!(s, "an event is a measurement, not a verdict; JSON: --json");
    s
}
