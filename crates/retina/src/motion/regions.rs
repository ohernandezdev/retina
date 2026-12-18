//! `retina motion regions` (RM-03): global image motion and the motion of chosen regions,
//! measured apart from the pixels of consecutive presented frames, offline.
//!
//! For each pair of consecutive frames (`pos`, `pos + 1`, absolute presentation positions) the
//! report gives:
//!
//! 1. **Global motion**: one translation and uniform scale (`q = s * p + t`, media pixels) of the
//!    picture outside the target boxes, with its support, competing motion and confidence, or
//!    `unknown` / `ambiguous` with reasons (low texture, no correspondence, competing motion,
//!    rotation, shear or perspective).
//! 2. **Each region**: its own translation and scale (or `ambiguous` when it turns), the global
//!    motion predicted at its centre,
//!    the residual (region minus predicted global), its visibility against its appearance when
//!    given, and confidence.
//! 3. **Target against reference**: their difference, only when both are measured.
//!
//! Pixels say how content moved, not why: a camera move, a scrolling page and a moving layer give
//! the same pictures, so no cause is inferred. Brightness changes are reported apart from
//! displacement. Nothing is interpolated across a long interval or an unmeasured pair. Engine
//! and manifest coordinates are never mapped to media pixels: regions are media-pixel boxes.
//!
//! Nothing here writes a file, runs a program or calls FFmpeg.

use super::estimate::{self, Estimate, Frame, Method, Plane, Reference, WBox};
use super::validate::{self, Loaded, UsageError};
use super::SCHEMA;
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

/// Version of the regions report.
pub const REPORT_VERSION: u32 = 2;
/// Target regions at most, and one reference.
pub const MAX_TARGETS: usize = 8;
/// Smallest region side, media pixels, and after scaling to the working size.
pub const MIN_REGION_PX: f64 = 8.0;
pub const MIN_WORKING_REGION_PX: f64 = 6.0;
/// Pairs listed in the report at most (the summary counts them all).
pub const MAX_LISTED: usize = 2000;
/// Segments listed per entity at most.
pub const MAX_SEGMENTS: usize = 200;
/// An interval this many times the median interval is long: nothing is carried across it.
pub const LONG_FACTOR: f64 = 1.5;
/// Working size: the longer side at most (pictures are scaled down to it), and the range allowed.
pub const DEFAULT_MAX_SIDE: usize = 1920;
pub const MAX_SIDE_RANGE: (usize, usize) = (64, 4096);
/// Bytes of decoded frames (pyramids) waiting for the estimator, at most.
pub(crate) const QUEUE_BYTES: usize = 64 << 20;
/// A differential displacement needs the zoom to be below this (|s - 1|): under a zoom a
/// displacement depends on where it is measured.
const ZOOM_FREE: f64 = 0.002;
/// A differential needs both regions at least this confident and this visible.
const DIFF_CONFIDENCE: f64 = 0.5;
const DIFF_VISIBLE: f64 = 0.5;

pub struct Opts {
    pub input: PathBuf,
    pub media: Option<PathBuf>,
    /// `[NAME=]X,Y,W,H` (media pixels at the first analysed frame) or a manifest region id.
    pub targets: Vec<String>,
    pub reference: Option<String>,
    /// Display positions `[first, end)`.
    pub frames: Option<String>,
    pub method: Option<String>,
    pub max_side: Option<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct Spec {
    pub(crate) id: String,
    pub(crate) role: &'static str,
    pub(crate) source: &'static str,
    /// x, y, w, h in media pixels.
    pub(crate) bx: [f64; 4],
}

pub(crate) fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

/// Parses `[NAME=]X,Y,W,H` or a manifest region id.
pub(crate) fn parse_spec(raw: &str, role: &'static str, n: usize, manifest_regions: Option<&Vec<Value>>) -> Result<Spec, UsageError> {
    let bad = |m: String| UsageError(m);
    let (name, rest) = match raw.split_once('=') {
        Some((a, b)) => (Some(a), b),
        None => (None, raw),
    };
    if rest.contains(',') {
        let nums: Vec<&str> = rest.split(',').collect();
        if nums.len() != 4 {
            return Err(bad(format!("--{role} `{}`: a box is X,Y,W,H in media pixels", super::quote(raw))));
        }
        let mut b = [0f64; 4];
        for (i, s) in nums.iter().enumerate() {
            b[i] = s
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| bad(format!("--{role} `{}`: `{}` is not a number", super::quote(raw), super::quote(s))))?;
        }
        let id = match name {
            Some(nm) if valid_name(nm) => nm.to_string(),
            Some(nm) => return Err(bad(format!("--{role}: `{}` is not a name (letters, digits, `_`, `.`, `-`; at most 64)", super::quote(nm)))),
            None if role == "reference" => "reference".to_string(),
            None => format!("t{}", n + 1),
        };
        return Ok(Spec { id, role, source: "cli", bx: b });
    }
    if name.is_some() {
        return Err(bad(format!("--{role} `{}`: give NAME=X,Y,W,H or a manifest region id", super::quote(raw))));
    }
    let Some(regions) = manifest_regions else {
        return Err(bad(format!("--{role} `{}`: a bare video has no manifest regions; give X,Y,W,H in media pixels", super::quote(raw))));
    };
    let r = regions
        .iter()
        .find(|r| r["id"].as_str() == Some(raw))
        .ok_or_else(|| bad(format!("--{role} `{}`: the manifest declares no such region", super::quote(raw))))?;
    if r["space"] != "media_px" {
        return Err(bad(format!(
            "region `{}` is given in the manifest's coordinates (bbox): engine coordinates are never mapped to media pixels; use bbox_px or an explicit X,Y,W,H",
            super::quote(raw)
        )));
    }
    let b: Vec<f64> = r["box"].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
    if b.len() != 4 {
        return Err(bad(format!("region `{}` has no usable box", super::quote(raw))));
    }
    Ok(Spec { id: raw.to_string(), role, source: "manifest", bx: [b[0], b[1], b[2], b[3]] })
}

pub(crate) fn parse_frames(s: &str, total: usize) -> Result<(usize, usize), UsageError> {
    let err = || UsageError(format!("--frames `{}`: give FIRST..END (display positions, END exclusive, END - FIRST >= 2)", super::quote(s)));
    let (a, b) = s.split_once("..").ok_or_else(err)?;
    let a: usize = a.trim().parse().map_err(|_| err())?;
    let b: usize = b.trim().parse().map_err(|_| err())?;
    if b < a + 2 {
        return Err(err());
    }
    if b > total {
        return Err(UsageError(format!("--frames {a}..{b}: the video has {total} frames")));
    }
    Ok((a, b))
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

/// Working-to-media conversion: media = (index + 0.5) * f, per axis.
#[derive(Clone, Copy)]
pub(crate) struct Scale {
    pub(crate) fx: f64,
    pub(crate) fy: f64,
}

impl Scale {
    pub(crate) fn to_working(self, b: [f64; 4]) -> WBox {
        WBox { x0: b[0] / self.fx - 0.5, y0: b[1] / self.fy - 0.5, x1: (b[0] + b[2]) / self.fx - 0.5, y1: (b[1] + b[3]) / self.fy - 0.5 }
    }
    pub(crate) fn to_media(self, b: &WBox) -> [f64; 4] {
        let (x0, y0) = ((b.x0 + 0.5) * self.fx, (b.y0 + 0.5) * self.fy);
        [x0, y0, (b.x1 + 0.5) * self.fx - x0, (b.y1 + 0.5) * self.fy - y0]
    }
    /// A working-pixel model in media pixels: `Q = s P + T`.
    pub(crate) fn sim(self, m: &estimate::Sim) -> (f64, [f64; 2]) {
        (m.s, [self.fx * (m.t[0] + 0.5 * (1.0 - m.s)), self.fy * (m.t[1] + 0.5 * (1.0 - m.s))])
    }
}

pub(crate) fn disp(m: (f64, [f64; 2]), c: [f64; 2]) -> [f64; 2] {
    [(m.0 - 1.0) * c[0] + m.1[0], (m.0 - 1.0) * c[1] + m.1[1]]
}

fn vec_json(d: [f64; 2], interval_s: Option<f64>) -> Value {
    let mag = (d[0] * d[0] + d[1] * d[1]).sqrt();
    let dir = if mag > 1e-9 { r3(d[1].atan2(d[0]).to_degrees().rem_euclid(360.0)) } else { 0.0 };
    json!({
        "displacement_px": [r4(d[0]), r4(d[1])],
        "magnitude_px": r4(mag),
        "direction_deg": if mag > 1e-9 { json!(dir) } else { Value::Null },
        "velocity_px_s": interval_s.filter(|&i| i > 0.0).map(|i| json!([r3(d[0] / i), r3(d[1] / i)])),
    })
}

fn brightness_json(b: Option<estimate::Brightness>) -> Value {
    match b {
        Some(b) => json!({"luma_change": r3(b.luma_change), "contrast_ratio": r4(b.contrast_ratio)}),
        None => Value::Null,
    }
}

fn counts_json(e: &Estimate) -> Value {
    json!({"sampled": e.counts.sampled, "textured": e.counts.textured, "matched": e.counts.matched, "inliers": e.counts.inliers})
}

/// A running segment: consecutive measured pairs, with no long interval between them.
#[derive(Default, Clone)]
struct Segment {
    from: usize,
    to: usize,
    pairs: usize,
    d: [f64; 2],
    s: f64,
    /// Pairs with a known scale, and the summed squared relative standard errors.
    scale_pairs: usize,
    rel_var: f64,
    residual: Option<[f64; 2]>,
    residual_pairs: usize,
}

impl Segment {
    fn json(&self) -> Value {
        let known = self.scale_pairs == self.pairs;
        json!({
            "from": self.from, "to": self.to, "pairs": self.pairs,
            "displacement_px": [r3(self.d[0]), r3(self.d[1])],
            "scale": if known { json!(r6(self.s)) } else { Value::Null },
            "scale_se": if known { json!(r6(self.s * self.rel_var.sqrt())) } else { Value::Null },
            "scale_pairs": self.scale_pairs,
            "residual_displacement_px": self.residual.filter(|_| self.residual_pairs == self.pairs).map(|r| json!([r3(r[0]), r3(r[1])])),
        })
    }
}

#[derive(Default)]
struct Track {
    segments: Vec<Segment>,
    segments_total: usize,
    cur: Option<Segment>,
    counts: std::collections::BTreeMap<&'static str, u64>,
    reasons: std::collections::BTreeMap<&'static str, u64>,
    residual_measured: u64,
}

impl Track {
    fn close(&mut self) {
        if let Some(s) = self.cur.take() {
            self.segments_total += 1;
            if self.segments.len() < MAX_SEGMENTS {
                self.segments.push(s);
            }
        }
    }
    /// Adds a measured pair: displacement of the reference point, scale and its standard error
    /// when known, residual when measured.
    fn add(&mut self, pos: usize, d: [f64; 2], scale: Option<(f64, f64)>, residual: Option<[f64; 2]>) {
        let seg = self.cur.get_or_insert(Segment { from: pos, to: pos, s: 1.0, residual: Some([0.0, 0.0]), ..Default::default() });
        seg.to = pos + 1;
        seg.pairs += 1;
        seg.d[0] += d[0];
        seg.d[1] += d[1];
        if let Some((s, se)) = scale {
            seg.s *= s;
            seg.rel_var += (se / s).powi(2);
            seg.scale_pairs += 1;
        }
        if let (Some(r), Some(acc)) = (residual, seg.residual.as_mut()) {
            acc[0] += r[0];
            acc[1] += r[1];
            seg.residual_pairs += 1;
        }
    }
    fn count(&mut self, e: &Estimate) {
        *self.counts.entry(e.status).or_default() += 1;
        for r in &e.reasons {
            *self.reasons.entry(r).or_default() += 1;
        }
    }
    fn json(&self) -> Value {
        json!({
            "measured": self.counts.get("measured").copied().unwrap_or(0),
            "ambiguous": self.counts.get("ambiguous").copied().unwrap_or(0),
            "unknown": self.counts.get("unknown").copied().unwrap_or(0),
            "by_reason": self.reasons,
            "segments_total": self.segments_total,
            "segments": self.segments.iter().map(Segment::json).collect::<Vec<_>>(),
        })
    }
}

struct Region {
    spec: Spec,
    bx: WBox,
    box_source: &'static str,
    /// How the box's size was last set: given, the region's measured scale, the global scale
    /// as an explicit prior (the region's own scale unknown), or unchanged.
    box_scale: &'static str,
    reference: Option<Reference>,
    lost: bool,
    track: Track,
    differential_shown: u64,
}

/// Reads a session (or a video) and measures global and regional motion. Returns (report, valid).
pub fn regions(o: &Opts) -> Result<(Value, bool)> {
    let method = match o.method.as_deref() {
        None => estimate::DEFAULT_METHOD,
        Some(m) => Method::parse(m).ok_or_else(|| UsageError(format!("--method `{}`: block or flow", super::quote(m))))?,
    };
    let max_side = o.max_side.unwrap_or(DEFAULT_MAX_SIDE);
    if !(MAX_SIDE_RANGE.0..=MAX_SIDE_RANGE.1).contains(&max_side) {
        return Err(UsageError(format!("--max-side {max_side}: from {} to {}", MAX_SIDE_RANGE.0, MAX_SIDE_RANGE.1)).into());
    }
    if o.targets.len() > MAX_TARGETS {
        return Err(UsageError(format!("at most {MAX_TARGETS} --target regions (and one --reference)")).into());
    }
    let l = validate::load(&validate::Opts { input: o.input.clone(), media: o.media.clone(), timeline: false, pinned: None }, false)?;
    let Loaded { report: vr, valid, manifest: m, video, media_path, sequence, bare, .. } = l;
    let session = json!({"valid": valid, "errors": vr["errors"], "warnings": vr["warnings"], "issue_counts": vr["issue_counts"]});
    let manifest_regions = (!bare).then(|| m.echo.get("regions").and_then(Value::as_array).cloned().unwrap_or_default());
    let mut specs = vec![];
    for (i, t) in o.targets.iter().enumerate() {
        specs.push(parse_spec(t, "target", i, manifest_regions.as_ref())?);
    }
    if let Some(r) = &o.reference {
        specs.push(parse_spec(r, "reference", 0, manifest_regions.as_ref())?);
    }
    for (i, s) in specs.iter().enumerate() {
        if specs[..i].iter().any(|p| p.id == s.id) {
            return Err(UsageError(format!("region `{}` is given twice", super::quote(&s.id))).into());
        }
    }
    let head = |valid: bool| {
        json!({
            "retina_motion": SCHEMA,
            "preview": "development preview of Retina Motion RM-03; not part of a release",
            "command": "motion regions",
            "report_version": REPORT_VERSION,
            "valid": valid,
            "input": {"kind": if bare { "bare_video" } else { "session" }, "session": vr["input"]["session"]},
            "mode": vr["mode"],
            "session": session,
        })
    };
    if sequence.is_some() {
        return Err(anyhow!("motion regions decodes videos only; the session's media is an image sequence"));
    }
    if !valid {
        let mut r = head(false);
        r["measured"] = json!(false);
        r["why"] = json!("the session is invalid: nothing is measured");
        return Ok((r, false));
    }
    let (Some(tv), Some(path)) = (video, media_path) else {
        return Err(UsageError("motion regions needs a video: the session names no media (pair one with --media)".into()).into());
    };
    let mut v = crate::media::decode::Video::open(&path).with_context(|| format!("cannot decode {}", path.display()))?;
    if v.frames() != tv.frames.len() {
        return Err(anyhow!("the decoder sees {} frames and the timestamps {}", v.frames(), tv.frames.len()));
    }
    let (mw, mh) = (v.width as usize, v.height as usize);
    for s in &specs {
        let b = s.bx;
        if b[2] < MIN_REGION_PX || b[3] < MIN_REGION_PX {
            return Err(
                UsageError(format!("region `{}` is {}x{}: at least {MIN_REGION_PX}x{MIN_REGION_PX} media pixels", super::quote(&s.id), b[2], b[3])).into()
            );
        }
        if b[0] < 0.0 || b[1] < 0.0 || b[0] + b[2] > mw as f64 || b[1] + b[3] > mh as f64 {
            return Err(
                UsageError(format!("region `{}` [{}, {}, {}, {}] reaches outside the {mw}x{mh} picture", super::quote(&s.id), b[0], b[1], b[2], b[3])).into()
            );
        }
    }
    let total = v.frames();
    let (first, end) = match &o.frames {
        Some(f) => parse_frames(f, total)?,
        None => (0, total),
    };
    // Working size.
    let k = (max_side as f64 / mw.max(mh) as f64).min(1.0);
    let (ww, wh) = if k < 1.0 { (((mw as f64 * k).round() as usize).max(16), ((mh as f64 * k).round() as usize).max(16)) } else { (mw, mh) };
    let sc = Scale { fx: mw as f64 / ww as f64, fy: mh as f64 / wh as f64 };
    for s in &specs {
        let wb = sc.to_working(s.bx);
        if wb.w() < MIN_WORKING_REGION_PX || wb.h() < MIN_WORKING_REGION_PX {
            return Err(UsageError(format!(
                "region `{}` is under {MIN_WORKING_REGION_PX} pixels at the working size {ww}x{wh}: raise --max-side",
                super::quote(&s.id)
            ))
            .into());
        }
    }
    let levels = estimate::levels_for(ww, wh);

    // Timing: stored ticks of the presented frames.
    let tick = tv.tb.0 as f64 / tv.tb.1 as f64;
    let pts: Vec<i64> = tv.frames.iter().map(|f| f.pts).collect();
    let mut ivs: Vec<i64> = pts[first..end].windows(2).map(|w| w[1] - w[0]).collect();
    ivs.sort_unstable();
    let median_iv = ivs.get(ivs.len() / 2).copied().unwrap_or(0);

    let mut regs: Vec<Region> = specs
        .into_iter()
        .map(|s| Region {
            bx: sc.to_working(s.bx),
            spec: s,
            box_source: "given",
            box_scale: "given",
            reference: None,
            lost: false,
            track: Track::default(),
            differential_shown: 0,
        })
        .collect();
    let mut gtrack = Track::default();
    let mut layers: Option<[[f64; 2]; 2]> = None;
    let mut pairs_json: Vec<Value> = vec![];
    let mut pairs_total = 0usize;
    let mut long_intervals = 0u64;
    let mut prev: Option<(usize, Frame)> = None;
    let started = std::time::Instant::now();

    // CPU decoding (the same pictures on every machine), with a bounded queue.
    v.hwaccel = crate::media::hwdec::Request::parse(Some("none"), None).expect("none is a known hwaccel");
    v.mapped_buffer = Some(QUEUE_BYTES);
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
            if let Some((pp, a)) = prev.take() {
                let pos = pp;
                debug_assert_eq!(pos + 1, d);
                let iv_ticks = pts[d] - pts[pos];
                let interval_s = iv_ticks as f64 * tick;
                let long = median_iv > 0 && iv_ticks as f64 > LONG_FACTOR * median_iv as f64;
                if long {
                    long_intervals += 1;
                }
                let pj = pair(method, &a, &f, pos, interval_s, long, &sc, &mut regs, &mut gtrack, &mut layers, (ww, wh));
                let mut pj = pj;
                pj["pts"] = json!([pts[pos], pts[d]]);
                pj["pts_s"] = json!([r6(pts[pos] as f64 * tick), r6(pts[d] as f64 * tick)]);
                pj["interval_ticks"] = json!(iv_ticks);
                pairs_total += 1;
                if pairs_json.len() < MAX_LISTED {
                    pairs_json.push(pj);
                }
            } else {
                // The first analysed frame: the regions' reference appearance.
                for r in regs.iter_mut() {
                    r.reference = Some(Reference::new(&f, &r.bx));
                }
            }
            prev = Some((d, f));
        },
    );
    decoded.with_context(|| format!("cannot decode {}", path.display()))?;
    let elapsed = started.elapsed().as_secs_f64();
    gtrack.close();
    for r in regs.iter_mut() {
        r.track.close();
    }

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
        "long_interval_factor": LONG_FACTOR,
    });
    r["method"] = json!({
        "tracker": method.name(),
        "chosen_by": if o.method.is_some() { "cli" } else { "default" },
        "default": estimate::DEFAULT_METHOD.name(),
        "working_size": [ww, wh],
        "media_px_per_working_px": [r6(sc.fx), r6(sc.fy)],
        "pyramid_levels": levels,
        "global_window_px": 2 * estimate::GLOBAL_RADIUS + 1,
        "search_bound_working_px": estimate::SEARCH_PX,
        "tracker_reach_working_px": r3(estimate::reach(method, levels, estimate::GLOBAL_RADIUS)),
        "reach_note": "search_bound is the largest translation the coarse search looks for, and tracker_reach how far each tracker refines from its start: theoretical bounds. Observed reach depends on texture and size; see bench/motion/rm03/README.md",
        "decoder": "cpu",
        "seconds": r3(elapsed),
    });
    r["conventions"] = json!({
        "space": "media pixels: the decoded picture as displayed (rotation applied, sample aspect ratio not applied), as `retina inspect --crop` counts them; never engine or manifest coordinates",
        "origin": "the top-left corner of the picture; pixel (i, j) covers [i, i+1) x [j, j+1), its centre at (i + 0.5, j + 0.5); x right, y down",
        "transform": "a point p of frame `pos` is at s * p + t in frame `next`: s is a uniform scale ratio (no rotation), t a translation in media pixels; the pivot of s is the origin",
        "zoom_centre": "the point the transform keeps still, t / (1 - s), when |s - 1| > 0.001",
        "displacement": "how far a point moved from `pos` to `next`, media pixels; a region's is its box centre's",
        "direction_deg": "atan2(dy, dx) in degrees, 0 = right, 90 = down (clockwise on screen); null when nothing moved",
        "velocity": "displacement divided by the pair's own presentation interval (the stored timestamps), so variable spacing is kept",
        "residual": "a region's displacement minus the global motion predicted at its centre, and its scale over the global scale",
        "positions": "pos is the absolute presentation index (`retina inspect --frame`), pts the stored timestamp in the media's time base; never an engine frame id",
        "scale": "a scale is reported only with evidence: fitted (a scale explains the matches significantly better), unit_supported (the points spread enough and no scale does) or unconstrained (null: a box under about 24 px, or two layers); a null scale makes the residual and differential scale ratios null, and a segment's scale null",
        "box_scale": "how a followed box was resized: by the region's measured scale; by the global scale as an explicit prior when the region's is unknown (global_prior, an assumption, never reported as the region's scale); by matching the region's appearance at a few sizes when its scale is unknown and the picture does not measurably zoom (appearance, a tracking estimate, never reported as a scale); or unchanged",
        "confidence": "the share of matched points that follow the estimate, capped by their number: support, not accuracy. A wrong estimate can have confidence 1.0; status and reasons say when an estimate is not usable",
        "appearance_match": "the share of the region's reference windows (sampled when it was given) found in its box: occlusion, leaving the picture, turning, deformation or a change of appearance all lower it; it is not a measured visible area",
        "layers": "a second coherent motion holding 15 % or more of the global points makes the global motion ambiguous (competing_motion) whatever the dominant layer's support, and it stays so on the next pairs while both layers persist: pixels alone do not tell which layer is the background (a panel covering most of the picture, or a page scrolling under a header). Its estimate is then the dominant layer's, with no residual, segment or scale prior. A still or moving layer holding less than 15 % from the start is taken as foreground. Layers closer than 0.2 working pixels per pair are not told apart (a measured global motion can then mix them); a fitted scale that two translations explain better is two layers, never a zoom",
    });
    r["thresholds"] = json!({
        "ncc_min": estimate::NCC_MIN, "forward_backward_max_working_px": estimate::FB_MAX, "texture_min": estimate::TEX_MIN,
        "inlier_tolerance_working_px": estimate::TAU, "support_min": estimate::SUPPORT_MIN, "competing_min": estimate::COMPETE_MIN,
        "dominance": estimate::DOMINANCE, "affine_gain": estimate::AFFINE_GAIN, "min_points_global": estimate::MIN_POINTS,
        "scale_f": estimate::SCALE_F, "core_tolerance_working_px": estimate::TAU_CORE, "final_tolerance_min_working_px": estimate::TIGHT_MIN, "min_scale_spread_working_px": estimate::MIN_SCALE_SPREAD,
        "min_points_region": estimate::MIN_REGION_POINTS, "appearance_ncc": estimate::VIS_NCC, "appearance_min": estimate::VIS_MIN,
        "reacquire_appearance": estimate::REACQUIRE, "differential_confidence": DIFF_CONFIDENCE, "differential_appearance": DIFF_VISIBLE,
        "differential_zoom_free": ZOOM_FREE, "measure_appearance_min": estimate::MEASURE_VISIBLE, "follow_min": estimate::FOLLOW_MIN, "layers_ratio": estimate::LAYERS_RATIO,
        "layers_min_gap_working_px": estimate::LAYERS_MIN_GAP, "layer_follow_working_px": estimate::LAYER_FOLLOW_PX, "layer_follow_rel": estimate::LAYER_FOLLOW_REL,
        "appearance_size_step": estimate::APPEARANCE_STEP, "appearance_size_min_change": estimate::APPEARANCE_MIN_CHANGE,
        "search_bound_working_px": estimate::SEARCH_PX,
    });
    r["regions"] = Value::Array(
        regs.iter()
            .map(|g| {
                json!({"id": g.spec.id, "role": g.spec.role, "source": g.spec.source, "box": g.spec.bx.map(r3), "at": first,
                       "reference_windows": g.reference.as_ref().map_or(0, |x| x.textured())})
            })
            .collect(),
    );
    let mut regsum = Map::new();
    for g in &regs {
        let mut t = g.track.json();
        t["role"] = json!(g.spec.role);
        t["residual_measured"] = json!(g.track.residual_measured);
        if g.spec.role == "target" && regs.iter().any(|x| x.spec.role == "reference") {
            t["differential_shown"] = json!(g.differential_shown);
        }
        regsum.insert(g.spec.id.clone(), t);
    }
    let mut gs = gtrack.json();
    gs["long_intervals"] = json!(long_intervals);
    r["summary"] = json!({"pairs": pairs_total, "global": gs, "regions": regsum});
    r["pairs_total"] = json!(pairs_total);
    r["pairs_listed"] = json!(pairs_json.len());
    r["pairs"] = Value::Array(pairs_json);
    r["claims"] = json!([
        "global motion is the image motion of the content outside the target boxes; pixels cannot tell a camera move from a scrolling page or a moving layer, so no cause is given",
        "a residual is a region's motion minus the global motion predicted at its centre; it judges neither animation quality nor device fluency",
        "brightness changes are reported apart from displacement: matching ignores a uniform gain and offset within each window",
        "nothing is interpolated across a long interval or an unmeasured pair; segments break there",
        "a region follows its own measured motion; after it is lost it is taken up again only at its last position, by appearance (identity across cuts is RM-04)",
        "a manifest box in engine coordinates (bbox) is never mapped to media pixels",
    ]);
    Ok((r, true))
}

/// A region's measurement kept for the differential.
#[derive(Clone, Copy)]
struct Measured {
    model: (f64, [f64; 2]),
    centre: [f64; 2],
    confidence: f64,
    appearance: f64,
    /// The scale and its standard error, when the region's own evidence supports one.
    scale: Option<(f64, f64)>,
}

fn reasons_text(row: &Value) -> String {
    row["reasons"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default()
}

const SCALE_UNKNOWN_WHY: &str = "the points do not spread enough to measure a scale (a box of about 24 px or more is needed), or two layers explain them";

/// Measures one pair and updates the regions.
#[allow(clippy::too_many_arguments)]
fn pair(
    method: Method,
    a: &Frame,
    b: &Frame,
    pos: usize,
    interval_s: f64,
    long: bool,
    sc: &Scale,
    regs: &mut [Region],
    gtrack: &mut Track,
    layers: &mut Option<[[f64; 2]; 2]>,
    size: (usize, usize),
) -> Value {
    let exclude: Vec<WBox> = regs.iter().filter(|r| r.spec.role == "target").map(|r| r.bx).collect();
    let mut g = estimate::global(method, a, b, &exclude, pos as u64);
    // Two layers that made the attribution ambiguous on the previous pair are still the same two
    // layers (each moved about as before) even when the second now holds fewer points: the pair
    // stays ambiguous, whatever the support of the dominant one. Nothing carries across a long
    // interval or a pair without two layers.
    let cw = [size.0 as f64 / 2.0, size.1 as f64 / 2.0];
    let at_c = |m: &estimate::Sim| {
        let q = m.apply(cw);
        [q[0] - cw[0], q[1] - cw[1]]
    };
    let now = match (g.model, g.competing.or(g.minor)) {
        (Some(m), Some((o, _))) => Some([at_c(&m), at_c(&o)]),
        _ => None,
    };
    if let (false, "measured", Some(prev), Some(now), Some(other)) = (long, g.status, *layers, now, g.minor) {
        if same_layers(prev, now) {
            g.withhold_for_layers(other);
        }
    }
    *layers = if !long && g.status == "ambiguous" && g.reasons.contains(&estimate::reason::COMPETING_MOTION) { now } else { None };
    gtrack.count(&g);
    let gm = g.model.map(|m| sc.sim(&m));
    let gscale = g.scale.known().then(|| (g.model.map_or(1.0, |m| m.s), g.scale_se.unwrap_or(0.0)));
    let centre = [sc.fx * size.0 as f64 / 2.0, sc.fy * size.1 as f64 / 2.0];
    let mut gj = json!({"status": g.status, "reasons": g.reasons, "confidence": r3(g.confidence), "support": r3(g.support), "points": counts_json(&g)});
    if let Some(m) = gm {
        gj["scale"] = gscale.map_or(Value::Null, |s| json!(r6(s.0)));
        gj["scale_status"] = json!(g.scale.name());
        gj["scale_se"] = json!(g.scale_se.map(r6));
        if gscale.is_none() {
            gj["scale_why"] = json!(SCALE_UNKNOWN_WHY);
        }
        gj["translation_px"] = json!([r4(m.1[0]), r4(m.1[1])]);
        gj["translation_se_px"] = json!(g.translation_se.map(|t| r4(t * sc.fx.max(sc.fy))));
        gj["at_centre"] = vec_json(disp(m, centre), Some(interval_s));
        gj["zoom_centre"] = if g.scale == estimate::ScaleState::Fitted && (m.0 - 1.0).abs() > 1e-3 {
            json!([r3(m.1[0] / (1.0 - m.0)), r3(m.1[1] / (1.0 - m.0))])
        } else {
            Value::Null
        };
    }
    gj["competing"] = match g.competing {
        Some((c, share)) => {
            let cm = sc.sim(&c);
            json!({"share": r3(share), "scale": r6(cm.0), "translation_px": [r4(cm.1[0]), r4(cm.1[1])]})
        }
        None => Value::Null,
    };
    if g.status == "ambiguous" && g.reasons.contains(&estimate::reason::COMPETING_MOTION) {
        gj["attribution"] =
            json!("withheld: competing layers (pixels alone do not tell which one is the background); no residual, segment or scale prior uses this pair");
    }
    gj["brightness"] = brightness_json(g.brightness);
    // Global segments: measured pairs, broken by anything else or a long interval.
    if g.status == "measured" && !long {
        gtrack.add(pos, disp(gm.unwrap(), centre), gscale, None);
    } else {
        gtrack.close();
    }
    let gmeasured = (g.status == "measured").then_some(gm).flatten();

    let mut rj = vec![];
    let mut measured: Vec<Option<Measured>> = vec![];
    for (i, r) in regs.iter_mut().enumerate() {
        let bx_media = sc.to_media(&r.bx);
        let c = [bx_media[0] + bx_media[2] / 2.0, bx_media[1] + bx_media[3] / 2.0];
        let seed = (pos as u64).wrapping_mul(31).wrapping_add(i as u64 + 1);
        let need = if r.lost { estimate::REACQUIRE } else { estimate::VIS_MIN };
        let gw = g.model.filter(|_| g.status != "unknown");
        let re = estimate::region(method, a, b, r.reference.as_ref().expect("set at the first frame"), &r.bx, need, gw, seed);
        let mut e = re.est.clone();
        if r.lost && e.reasons.first() == Some(&estimate::reason::NOT_VISIBLE) {
            e.reasons = vec![estimate::reason::REGION_LOST];
        }
        r.track.count(&e);
        let mut j = json!({
            "id": r.spec.id, "role": r.spec.role,
            "box": bx_media.map(r3), "box_source": r.box_source, "box_scale": r.box_scale,
            "status": e.status, "reasons": e.reasons,
            "appearance_match": r3(re.visible), "in_frame_fraction": r3(re.in_frame), "followed_fraction": r3(re.followed),
            "confidence": r3(e.confidence), "points": counts_json(&e),
        });
        let rm = e.model.map(|m| sc.sim(&m));
        let rscale = e.scale.known().then(|| (e.model.map_or(1.0, |m| m.s), e.scale_se.unwrap_or(0.0)));
        let mut res: Option<[f64; 2]> = None;
        if let Some(m) = rm {
            let d = disp(m, c);
            let v = vec_json(d, Some(interval_s));
            for k in ["displacement_px", "magnitude_px", "direction_deg", "velocity_px_s"] {
                j[k] = v[k].clone();
            }
            j["scale"] = rscale.map_or(Value::Null, |s| json!(r6(s.0)));
            j["scale_status"] = json!(e.scale.name());
            j["scale_se"] = json!(e.scale_se.map(r6));
            if rscale.is_none() {
                j["scale_why"] = json!(SCALE_UNKNOWN_WHY);
            }
            j["brightness"] = brightness_json(e.brightness);
            j["competing"] = match e.competing {
                Some((cm, sh)) => {
                    let cm = sc.sim(&cm);
                    json!({"share": r3(sh), "scale": r6(cm.0), "translation_px": [r4(cm.1[0]), r4(cm.1[1])]})
                }
                None => Value::Null,
            };
        }
        // Residual: only from a measured region and a measured global motion.
        let mut why: Vec<String> = vec![];
        if e.status != "measured" {
            why.push(format!("region {}: {}", e.status, e.reasons.join(", ")));
        }
        if g.status != "measured" {
            why.push(format!("global {}: {}", g.status, g.reasons.join(", ")));
        }
        j["predicted_global"] = match gmeasured {
            Some(gm) => {
                let mut p = vec_json(disp(gm, c), Some(interval_s));
                p["scale"] = gscale.map_or(Value::Null, |s| json!(r6(s.0)));
                p
            }
            None => Value::Null,
        };
        j["residual"] = match (rm.filter(|_| e.status == "measured"), gmeasured) {
            (Some(m), Some(gm)) => {
                let d = disp(m, c);
                let p = disp(gm, c);
                let rd = [d[0] - p[0], d[1] - p[1]];
                res = Some(rd);
                r.track.residual_measured += 1;
                let mut v = vec_json(rd, Some(interval_s));
                v["status"] = json!("measured");
                match (rscale, gscale) {
                    (Some(rs), Some(gs)) => v["scale_ratio"] = json!(r6(rs.0 / gs.0)),
                    _ => {
                        v["scale_ratio"] = Value::Null;
                        v["scale_ratio_why"] = json!(if rscale.is_none() { "the region's scale is unknown" } else { "the global scale is unknown" });
                    }
                }
                v
            }
            _ => json!({"status": "unknown", "why": why}),
        };
        // Segments and the next box. A partly visible region's estimate still moves its box
        // (it is the best estimate of where the region went), but it is not a measurement.
        let follows = e.status == "measured" || (e.status == "ambiguous" && e.reasons == [estimate::reason::PARTLY_VISIBLE]);
        if e.status == "measured" && !long {
            r.track.add(pos, disp(rm.unwrap(), c), rscale, res);
        } else {
            r.track.close();
        }
        if follows {
            let m = rm.unwrap();
            // The box keeps its centre's motion; its size follows the region's own scale, or the
            // global scale as an explicit prior when the region's is unknown.
            let (k, mut how) = match (rscale, gscale.filter(|_| gmeasured.is_some())) {
                (Some(s), _) => (s.0, "measured"),
                (None, Some(s)) => (s.0, "global_prior"),
                (None, None) => (1.0, "unchanged"),
            };
            let d = disp(m, c);
            let (w, h) = (bx_media[2] * k, bx_media[3] * k);
            r.bx = sc.to_working([c[0] + d[0] - w / 2.0, c[1] + d[1] - h / 2.0, w, h]);
            // Without a measured scale, and unless the picture measurably zooms (then the global
            // scale is the better evidence of the region's size), the size follows the region's
            // appearance on the next picture (a growing or pulsing button), as a tracking estimate
            // only: never reported as a scale, residual ratio or segment scale.
            let zooms = how == "global_prior" && g.scale == estimate::ScaleState::Fitted && (k - 1.0).abs() > 1e-3;
            if rscale.is_none() && !zooms {
                if let Some(f) = r.reference.as_ref().and_then(|rf| rf.appearance_size(b, &r.bx)) {
                    let cb = r.bx.centre();
                    let (hw, hh) = (r.bx.w() * f / 2.0, r.bx.h() * f / 2.0);
                    r.bx = WBox { x0: cb[0] - hw, y0: cb[1] - hh, x1: cb[0] + hw, y1: cb[1] + hh };
                    how = "appearance";
                }
            }
            r.box_source = if e.status == "measured" { "followed" } else { "followed_estimate" };
            r.box_scale = how;
            r.lost = false;
        } else {
            if matches!(e.reasons.first(), Some(&estimate::reason::NOT_VISIBLE) | Some(&estimate::reason::OUTSIDE_FRAME) | Some(&estimate::reason::REGION_LOST))
            {
                r.lost = true;
            }
            r.box_source = "held";
            r.box_scale = "unchanged";
        }
        measured.push((e.status == "measured").then(|| Measured {
            model: rm.unwrap(),
            centre: c,
            confidence: e.confidence,
            appearance: re.visible,
            scale: rscale,
        }));
        rj.push(j);
    }
    // Target against reference.
    let mut dj = vec![];
    if let Some(ri) = regs.iter().position(|r| r.spec.role == "reference") {
        for (i, r) in regs.iter_mut().enumerate() {
            if r.spec.role != "target" {
                continue;
            }
            let (t, rf) = (measured[i], measured[ri]);
            let mut j = json!({"target": r.spec.id, "reference": regs_id(ri, &rj)});
            let mut why: Vec<String> = vec![];
            match (t, rf) {
                (Some(t), Some(rf)) => {
                    if t.confidence < DIFF_CONFIDENCE || rf.confidence < DIFF_CONFIDENCE {
                        why.push(format!("confidence below {DIFF_CONFIDENCE}"));
                    }
                    if t.appearance < DIFF_VISIBLE || rf.appearance < DIFF_VISIBLE {
                        why.push(format!("appearance match below {DIFF_VISIBLE}"));
                    }
                    if why.is_empty() {
                        // The scale ratio needs both scales; the displacement needs evidence that
                        // nothing zooms (a displacement under a zoom depends on where it is taken).
                        let ratio = t.scale.zip(rf.scale).map(|(a, b)| a.0 / b.0);
                        let zoom_free = match (gmeasured, gscale) {
                            (Some(_), Some(gs)) => Some((gs.0 - 1.0).abs() <= ZOOM_FREE),
                            (Some(_), None) => None,
                            (None, _) => t.scale.zip(rf.scale).map(|(a, b)| (a.0 - 1.0).abs() <= ZOOM_FREE && (b.0 - 1.0).abs() <= ZOOM_FREE),
                        };
                        let disp_ok = zoom_free == Some(true);
                        if ratio.is_none() && !disp_ok {
                            j["status"] = json!("not_justified");
                            j["why"] = json!(["neither the displacement nor the scale ratio is supported: a scale is unknown and nothing shows that the picture does not zoom"]);
                        } else {
                            r.differential_shown += 1;
                            j["status"] = json!("shown");
                            j["scale_ratio"] = ratio.map_or(Value::Null, |x| json!(r6(x)));
                            if ratio.is_none() {
                                j["scale_ratio_why"] = json!("a region's scale is unknown");
                            }
                            if disp_ok {
                                let (dt, dr) = (disp(t.model, t.centre), disp(rf.model, rf.centre));
                                let v = vec_json([dt[0] - dr[0], dt[1] - dr[1]], Some(interval_s));
                                for k in ["displacement_px", "magnitude_px", "direction_deg", "velocity_px_s"] {
                                    j[k] = v[k].clone();
                                }
                            } else {
                                j["displacement_px"] = Value::Null;
                                j["displacement_why"] = json!(match zoom_free {
                                    Some(false) => "under a zoom a displacement depends on where it is measured",
                                    _ => "nothing shows that the picture does not zoom (a scale is unknown)",
                                });
                            }
                        }
                    } else {
                        j["status"] = json!("not_justified");
                        j["why"] = json!(why);
                    }
                }
                (t, rf) => {
                    if t.is_none() {
                        why.push(format!("target not measured: {}", reasons_text(&rj[i])));
                    }
                    if rf.is_none() {
                        why.push(format!("reference not measured: {}", reasons_text(&rj[ri])));
                    }
                    j["status"] = json!("not_justified");
                    j["why"] = json!(why);
                }
            }
            dj.push(j);
        }
    }
    let mut out = json!({"pos": pos, "next": pos + 1, "interval_s": r6(interval_s), "long_interval": long, "global": gj, "regions": rj});
    if !dj.is_empty() {
        out["differential"] = Value::Array(dj);
    }
    out
}

/// Whether the two layers `now` are the two layers `prev` (in either order), each moved about as
/// before (working pixels at the picture's centre).
fn same_layers(prev: [[f64; 2]; 2], now: [[f64; 2]; 2]) -> bool {
    let close = |a: [f64; 2], b: [f64; 2]| {
        let tol = estimate::LAYER_FOLLOW_PX + estimate::LAYER_FOLLOW_REL * a[0].hypot(a[1]).max(b[0].hypot(b[1]));
        (a[0] - b[0]).hypot(a[1] - b[1]) <= tol
    };
    (close(prev[0], now[0]) && close(prev[1], now[1])) || (close(prev[0], now[1]) && close(prev[1], now[0]))
}

fn regs_id(i: usize, rj: &[Value]) -> Value {
    rj[i]["id"].clone()
}

/// A short plain-text summary.
pub fn text(r: &Value) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    let _ = writeln!(s, "motion regions (RM-03 development preview): report {}", r["report_version"]);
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
        "{} {}x{}: frames {}..{} of {} ({} pairs), tracker {} ({}), working {}x{}",
        md["codec"].as_str().unwrap_or(""),
        md["width"],
        md["height"],
        md["analysed"][0],
        md["analysed"][1],
        md["frames"],
        r["pairs_total"],
        r["method"]["tracker"].as_str().unwrap_or(""),
        r["method"]["chosen_by"].as_str().unwrap_or(""),
        r["method"]["working_size"][0],
        r["method"]["working_size"][1],
    );
    let reasons = |v: &Value| -> String {
        let m = v.as_object().map(|o| o.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        if m.is_empty() {
            String::new()
        } else {
            format!(" ({m})")
        }
    };
    let g = &r["summary"]["global"];
    let _ = writeln!(
        s,
        "global: measured {}, ambiguous {}, unknown {}{}; long intervals {}",
        g["measured"],
        g["ambiguous"],
        g["unknown"],
        reasons(&g["by_reason"]),
        g["long_intervals"]
    );
    let seg = |s: &mut String, t: &Value| {
        for x in t["segments"].as_array().into_iter().flatten().take(5) {
            let _ = writeln!(
                s,
                "  {}..{} ({} pairs): moved ({}, {}) px, scale {}{}",
                x["from"],
                x["to"],
                x["pairs"],
                x["displacement_px"][0],
                x["displacement_px"][1],
                if x["scale"].is_null() {
                    format!("unknown ({} of {} pairs with a scale)", x["scale_pairs"], x["pairs"])
                } else {
                    format!("{} ± {}", x["scale"], x["scale_se"])
                },
                if x["residual_displacement_px"].is_null() {
                    String::new()
                } else {
                    format!(", residual ({}, {}) px", x["residual_displacement_px"][0], x["residual_displacement_px"][1])
                }
            );
        }
        let more = t["segments_total"].as_u64().unwrap_or(0).saturating_sub(5);
        if more > 0 {
            let _ = writeln!(s, "  ... {more} more segments");
        }
    };
    seg(&mut s, g);
    for (id, t) in r["summary"]["regions"].as_object().into_iter().flatten() {
        let _ = writeln!(
            s,
            "{id} ({}): measured {}, ambiguous {}, unknown {}{}; residual measured {}{}",
            t["role"].as_str().unwrap_or(""),
            t["measured"],
            t["ambiguous"],
            t["unknown"],
            reasons(&t["by_reason"]),
            t["residual_measured"],
            if t["differential_shown"].is_null() { String::new() } else { format!("; differential shown {}", t["differential_shown"]) }
        );
        seg(&mut s, t);
    }
    let _ = writeln!(
        s,
        "pixels give motion, not its cause; confidence is support, not accuracy; a scale needs a box of about 24 px; brightness is apart (JSON: --json)"
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_parse_and_refuse() {
        let regions = vec![
            json!({"id": "card", "space": "media_px", "box": [1.0, 2.0, 30.0, 20.0]}),
            json!({"id": "eng", "space": "coordinates", "box": [1.0, 2.0, 3.0, 4.0]}),
        ];
        let s = parse_spec("10,20,30,40", "target", 0, None).unwrap();
        assert_eq!((s.id.as_str(), s.bx), ("t1", [10.0, 20.0, 30.0, 40.0]));
        assert_eq!(parse_spec("btn=1,2,30,40", "target", 3, None).unwrap().id, "btn");
        assert_eq!(parse_spec("card", "target", 0, Some(&regions)).unwrap().bx, [1.0, 2.0, 30.0, 20.0]);
        assert!(parse_spec("eng", "target", 0, Some(&regions)).unwrap_err().0.contains("never mapped"));
        assert!(parse_spec("card", "target", 0, None).is_err());
        assert!(parse_spec("1,2,3", "target", 0, None).is_err());
        assert!(parse_spec("1,2,x,4", "target", 0, None).is_err());
        assert!(parse_spec("a b=1,2,3,4", "target", 0, None).is_err());
        assert!(parse_spec("1,2,nan,4", "target", 0, None).is_err());
        assert_eq!(parse_frames("3..10", 20).unwrap(), (3, 10));
        assert!(parse_frames("3..4", 20).is_err());
        assert!(parse_frames("3..30", 20).is_err());
        assert!(parse_frames("a..b", 20).is_err());
    }

    #[test]
    fn working_and_media_pixels_round_trip() {
        let sc = Scale { fx: 2.0, fy: 2.0 };
        let b = [10.0, 20.0, 40.0, 30.0];
        let w = sc.to_working(b);
        assert_eq!(sc.to_media(&w), b);
        // A pure shift of 1.5 working pixels is 3 media pixels; scale keeps its value.
        let (s, t) = sc.sim(&estimate::Sim { s: 1.0, t: [1.5, -0.5] });
        assert_eq!((s, t), (1.0, [3.0, -1.0]));
        // A zoom about working index (10, 10), i.e. media (21, 21), keeps that media point.
        let m = estimate::Sim { s: 1.1, t: [-1.0, -1.0] };
        let (s, t) = sc.sim(&m);
        assert!(((s - 1.0) * 21.0 + t[0]).abs() < 1e-9);
    }
}
