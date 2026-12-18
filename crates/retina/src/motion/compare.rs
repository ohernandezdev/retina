//! `retina motion review` and `retina motion compare` (RM-06), and `retina motion contract`:
//! the versioned interface a separate tool uses on saved sessions.
//!
//! Both commands read the local index of RM-05 (building it when it is missing or stale, as
//! `motion index` does) and the manifest's declarations. They decode no frame themselves; evidence
//! images come from `motion query`. Nothing here runs a detector, calls a model or the network.
//!
//! The comparison keeps what it knows apart:
//!
//! - *Alignment.* Units (markers, inputs and animation runs) are matched by kind, name and
//!   occurrence, only when both recordings have the same number of instances, and for runs only
//!   when their typed ids are equal. Nothing is matched by guessing.
//! - *Time.* Everything is placed on each recording's own media timeline through the presentation
//!   timestamps the container stores. Windows are relative to the unit's placed time, so an
//!   engine clock offset or a variable frame rate changes nothing.
//! - *Differences of the recordings* (size, viewport, scale, mode, capture) block a comparison;
//!   alignment quality, initial state and coverage limit what can be claimed.
//! - *Claims.* A defect is fixed only when the after recording observed the same window fully, with
//!   complete alert lists, no capture gap, a visible region and an independent check of the
//!   region's own trajectory; a regression needs the same of the before recording. Anything less is
//!   `insufficient_evidence`; a pair that cannot be matched is `incomparable`.

use super::index::{self, Alert, BuildOpts, Index};
use super::query;
use super::validate::{self, UsageError};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const REVIEW_SCHEMA: &str = "retina-motion-review/1";
pub const COMPARE_SCHEMA: &str = "retina-motion-compare/1";
pub const CONTRACT_SCHEMA: &str = "retina-motion-contract/1";
/// The interface version: the number after the slash in every schema name. A change that removes
/// or renames a field, or changes what one means, raises it; a new field does not.
pub const CONTRACT_VERSION: u32 = 1;
pub const PREVIEW: &str = "development preview of Retina Motion RM-06; not part of a release";

/// Exit statuses of `motion compare`. 0 to 4 are shared with the earlier commands.
pub const EXIT_OK: i32 = 0;
pub const EXIT_REGRESSION: i32 = 10;
pub const EXIT_INSUFFICIENT: i32 = 11;
pub const EXIT_INCOMPARABLE: i32 = 12;

/// How long a review or a comparison waits for another indexer of the same session.
pub const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(120);
/// Units compared per recording, pairs and items listed, findings listed.
pub const MAX_UNITS: usize = 500;
pub const MAX_ITEMS_PER_PAIR: usize = 64;
/// Region events compared per window and recording; more make the pair insufficient.
pub const MAX_ANOMALIES: usize = 256;
pub const MAX_FINDINGS: usize = 200;
/// Omissions listed one by one in a report; the rest are counted.
pub const MAX_OMISSIONS_LISTED: usize = 100;
/// Evidence defaults and ceilings (RM-05's per-query ceilings apply on top).
pub const DEFAULT_TOP: usize = 4;
pub const MAX_TOP: usize = 16;
pub const DEFAULT_IMAGES: usize = 16;
pub const DEFAULT_BYTES: u64 = 2_000_000;
pub const MAX_IMAGES: usize = 64;
pub const MAX_BYTES: u64 = 1 << 30;
/// Default windows: around an action (seconds before, after), around a run (before its start, after
/// its longer end).
pub const ACTION_WINDOW: (f64, f64) = (-0.25, 0.5);
pub const RUN_PAD: (f64, f64) = (0.1, 0.25);
/// Region events' own bounds, repeated for the independent check: a displacement beyond the
/// neighbours' motion of at least this many pixels and this share of the region's size.
pub const JUMP_PX: f64 = 6.0;
pub const JUMP_SHARE: f64 = 0.15;
/// The path of two recordings is the same when no sample differs by more than this (px, share of
/// the region's size, the larger).
pub const GEOM_PX: f64 = 3.0;
pub const GEOM_SHARE: f64 = 0.075;
/// A step of at least this many pixels counts as motion.
pub const MOVE_PX: f64 = 1.0;
/// Placement bounds above this many median frame intervals make an alignment poor.
pub const POOR_FRAMES: f64 = 2.0;

fn usage(m: impl Into<String>) -> anyhow::Error {
    UsageError(m.into()).into()
}

fn r6(x: f64) -> f64 {
    super::r9((x * 1e6).round() / 1e6)
}

// ------------------------------------------------------------------ loading

/// One analysed recording.
pub struct Rec {
    input: PathBuf,
    index_path: PathBuf,
    ix: Index,
    decl: Value,
    index_status: String,
    index_bytes: u64,
    units: Vec<Unit>,
    units_total: usize,
    /// Instances per (kind, name) in the whole trace, counted before the per-recording cap.
    totals: BTreeMap<(String, String), usize>,
    /// False when the index itself holds fewer actions or runs than the trace has: the counts are then lower bounds.
    trace_complete: bool,
    gaps: Gaps,
}

#[derive(Clone, Debug)]
struct Unit {
    kind: String,
    name: String,
    occ: usize,
    id: Option<Value>,
    target: Option<String>,
    status: String,
    at: Option<[f64; 3]>,
    end: Option<[f64; 3]>,
    why: Option<String>,
    dur_decl: Option<f64>,
}

impl Unit {
    fn key(&self) -> String {
        format!("{}:{}#{}", self.kind, self.name, self.occ)
    }
}

pub struct Source {
    pub input: PathBuf,
    pub media: Option<PathBuf>,
    pub index: Option<PathBuf>,
}

/// Builds or reuses the index of `s` and reads it with the manifest's declarations; `Err` holds the
/// report of an invalid session (exit status 3).
fn load(s: &Source, decl: Value) -> Result<std::result::Result<Rec, (Value, i32)>> {
    let opts = BuildOpts {
        input: s.input.clone(),
        media: s.media.clone(),
        index: s.index.clone(),
        targets: vec![],
        method: None,
        max_side: None,
        force: false,
        protect: Default::default(),
    };
    // Another indexer of the same session holds the lock for the length of its build: wait for it
    // (up to LOCK_WAIT) instead of failing, then reuse what it wrote.
    let started = Instant::now();
    let (r, code) = loop {
        match index::index_cmd(&opts) {
            Err(e) if format!("{e:#}").contains(index::LOCK_HELD) && started.elapsed() < LOCK_WAIT => std::thread::sleep(std::time::Duration::from_millis(100)),
            other => break other?,
        }
    };
    if code != 0 {
        return Ok(Err((r, code)));
    }
    let src = index::resolve(&s.input, s.media.as_deref())?;
    let path = s.index.clone().unwrap_or_else(|| src.default_index.clone());
    let (ix, bytes) = index::read(&path).map_err(|u| anyhow!("the index cannot be read after it was built: {} {:?}", u.status(), u.reasons()))?;
    let status = r["index"]["status"].as_str().unwrap_or("built").to_string();
    let (units, units_total, totals, trace_complete) = units_of(&ix, &decl);
    let gaps = Gaps::of(&ix);
    Ok(Ok(Rec {
        input: s.input.clone(),
        index_path: path,
        ix,
        decl,
        index_status: status,
        index_bytes: bytes,
        units,
        units_total,
        totals,
        trace_complete,
        gaps,
    }))
}

/// Validates a session before anything is indexed. An invalid session is a verdict about the input
/// (exit 3), never an operational error; the report of `motion validate` is its explanation.
fn precheck(s: &Source) -> Result<std::result::Result<Value, (Value, i32)>> {
    let (decl, valid) = validate::validate(&validate::Opts { input: s.input.clone(), media: s.media.clone(), timeline: false, pinned: None })?;
    Ok(if valid { Ok(decl) } else { Err((decl, 3)) })
}

type Totals = BTreeMap<(String, String), usize>;

fn units_of(ix: &Index, decl: &Value) -> (Vec<Unit>, usize, Totals, bool) {
    let Some(t) = &ix.trace else { return (vec![], 0, Totals::new(), true) };
    let mut dur: BTreeMap<u64, f64> = BTreeMap::new();
    if let Some(runs) = decl["animations"]["runs"].as_array() {
        for r in runs {
            if let (Some(l), Some(d)) = (r["start"]["line"].as_u64(), r["declared_dur_s"].as_f64()) {
                dur.insert(l, d);
            }
        }
    }
    let mut v = vec![];
    for a in &t.actions {
        v.push(Unit {
            kind: a.kind.clone(),
            name: a.name.clone().unwrap_or_default(),
            occ: a.occurrence,
            id: None,
            target: None,
            status: "placed".into(),
            at: a.at.media_s,
            end: a.release.as_ref().and_then(|p| p.media_s),
            why: a.at.why.clone(),
            dur_decl: None,
        });
    }
    let mut runs: Vec<_> = t.runs.iter().collect();
    runs.sort_by_key(|r| r.line);
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for r in runs {
        let n = count.entry(r.animation.as_str()).or_insert(0);
        *n += 1;
        v.push(Unit {
            kind: "run".into(),
            name: r.animation.clone(),
            occ: *n,
            id: Some(r.run.clone()),
            target: r.target.clone(),
            status: r.status.clone(),
            at: r.start.as_ref().and_then(|p| p.media_s),
            end: r.end.as_ref().and_then(|p| p.media_s),
            why: r.start.as_ref().and_then(|p| p.why.clone()).or_else(|| if r.start.is_none() { Some("the run has no start row".into()) } else { None }),
            dur_decl: dur.get(&r.line).copied(),
        });
    }
    let total = v.len().max(t.actions_total + t.runs_total);
    let mut totals = Totals::new();
    for u in &v {
        *totals.entry((u.kind.clone(), u.name.clone())).or_default() += 1;
    }
    let complete = t.actions.len() >= t.actions_total && t.runs.len() >= t.runs_total;
    v.truncate(MAX_UNITS);
    (v, total, totals, complete)
}

// ------------------------------------------------------------------ time helpers

fn interval(ix: &Index, k: usize) -> f64 {
    if k + 1 < ix.frames() {
        ix.pts_s(k + 1) - ix.pts_s(k)
    } else {
        ix.media.last_dur.max(0) as f64 * ix.tick_s()
    }
}

/// Frames whose display interval meets `[t0, t1]`, as `[first, end)`.
fn frames_in(ix: &Index, t0: f64, t1: f64) -> (usize, usize) {
    let tick = ix.tick_s();
    let kb = ix.media.pts.partition_point(|&p| p as f64 * tick <= t0).saturating_sub(1);
    let ke = ix.media.pts.partition_point(|&p| (p as f64 * tick) < t1);
    (kb, ke.max(kb))
}

fn covered(ix: &Index, t0: f64, t1: f64) -> bool {
    let eps = ix.tick_s();
    t0 >= ix.pts_s(0) - eps && t1 <= ix.end_s() + eps
}

// ------------------------------------------------------------------ trajectories

#[derive(Clone, Copy, Debug)]
struct Pt {
    pos: usize,
    t: f64,
    c: [f64; 2],
    sz: [f64; 2],
    vis: bool,
}

/// The region's observations over frames `[kb, ke)`, and whether the list is complete there.
fn traj(ix: &Index, region: &str, kb: usize, ke: usize) -> Option<(Vec<Pt>, bool)> {
    let r = ix.regions.iter().find(|r| r.id == region).filter(|r| r.tracked)?;
    let v = r
        .obs
        .iter()
        .filter(|o| o.pos >= kb && o.pos < ke)
        .map(|o| Pt {
            pos: o.pos,
            t: ix.pts_s(o.pos),
            c: [o.bbox[0] + o.bbox[2] / 2.0, o.bbox[1] + o.bbox[3] / 2.0],
            sz: [o.bbox[2], o.bbox[3]],
            vis: o.state == "visible",
        })
        .collect();
    Some((v, r.obs_until >= ke))
}

fn region_size(ix: &Index, region: &str) -> f64 {
    ix.regions.iter().find(|r| r.id == region).map_or(0.0, |r| r.bbox[2].max(r.bbox[3]))
}

/// The centre at time `t`, on an observation or between two visible observations of consecutive
/// frames; never across a frame that is not visible.
fn at(tr: &[Pt], t: f64) -> Option<[f64; 2]> {
    let i = tr.partition_point(|p| p.t <= t + 1e-9);
    if i > 0 && (tr[i - 1].t - t).abs() < 1e-9 {
        return tr[i - 1].vis.then_some(tr[i - 1].c);
    }
    if i == 0 || i >= tr.len() {
        return None;
    }
    let (a, b) = (tr[i - 1], tr[i]);
    if !(a.vis && b.vis && b.pos == a.pos + 1) {
        return None;
    }
    let f = (t - a.t) / (b.t - a.t);
    Some([a.c[0] + f * (b.c[0] - a.c[0]), a.c[1] + f * (b.c[1] - a.c[1])])
}

/// The independent check of a region's path: the largest displacement beyond what the steps on
/// either side predict, over runs of four visible consecutive frames whose third frame lies in
/// `[lo, hi)`. In pixels; the frame is where the displacement shows.
#[derive(Clone, Debug)]
struct Cont {
    status: &'static str,
    max_excess: f64,
    at_pos: Option<usize>,
    triples: usize,
    threshold: f64,
}

fn continuity(tr: &[Pt], size: f64, lo: usize, hi: usize) -> Cont {
    let thr = JUMP_PX.max(JUMP_SHARE * size);
    let (mut best, mut pos, mut n) = (0.0f64, None, 0);
    for w in tr.windows(4) {
        if !w.iter().all(|p| p.vis) || w[3].pos != w[0].pos + 3 || w[2].pos < lo || w[2].pos >= hi {
            continue;
        }
        let d = |a: Pt, b: Pt| [(b.c[0] - a.c[0]), (b.c[1] - a.c[1])];
        let (d0, d1, d2) = (d(w[0], w[1]), d(w[1], w[2]), d(w[2], w[3]));
        let (t0, t1, t2) = (w[1].t - w[0].t, w[2].t - w[1].t, w[3].t - w[2].t);
        if t0 <= 0.0 || t1 <= 0.0 || t2 <= 0.0 {
            continue;
        }
        let exp = [0.5 * (d0[0] / t0 + d2[0] / t2) * t1, 0.5 * (d0[1] / t0 + d2[1] / t2) * t1];
        let ex = ((d1[0] - exp[0]).powi(2) + (d1[1] - exp[1]).powi(2)).sqrt();
        n += 1;
        if ex > best {
            best = ex;
            pos = Some(w[2].pos);
        }
    }
    let status = if n == 0 {
        "unknown"
    } else if best >= thr {
        "discontinuous"
    } else {
        "continuous"
    };
    Cont { status, max_excess: r6(best), at_pos: pos, triples: n, threshold: r6(thr) }
}

fn cont_json(c: &Cont) -> Value {
    json!({"status": c.status, "max_excess_px": c.max_excess, "at_pos": c.at_pos, "samples": c.triples, "threshold_px": c.threshold})
}

/// Seconds, from `t_anchor`, of the first and the last step of at least `MOVE_PX` between visible
/// consecutive frames.
fn motion_span(tr: &[Pt]) -> Option<(f64, f64)> {
    let mut span: Option<(f64, f64)> = None;
    for w in tr.windows(2) {
        if w[0].vis && w[1].vis && w[1].pos == w[0].pos + 1 && ((w[1].c[0] - w[0].c[0]).powi(2) + (w[1].c[1] - w[0].c[1]).powi(2)).sqrt() >= MOVE_PX {
            span = Some(span.map_or((w[1].t, w[1].t), |s| (s.0, w[1].t)));
        }
    }
    span
}

// ------------------------------------------------------------------ recording facts

fn median_interval(ix: &Index) -> f64 {
    ix.median_interval_s()
}

fn variable_rate(ix: &Index) -> bool {
    let n = ix.frames();
    if n < 3 {
        return false;
    }
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    for w in ix.media.pts.windows(2) {
        let d = w[1] - w[0];
        lo = lo.min(d);
        hi = hi.max(d);
    }
    hi - lo > 1
}

fn max_anchor_uncertainty(decl: &Value) -> Option<f64> {
    decl["declared"]["anchors"].as_array()?.iter().filter_map(|a| a["uncertainty_s"].as_f64()).fold(None, |m, x| Some(m.map_or(x, |m: f64| m.max(x))))
}

fn facts(r: &Rec) -> Value {
    let ix = &r.ix;
    let d = &r.decl["declared"];
    let logical = d.get("logical_viewport").cloned().filter(|v| !v.is_null());
    let scale = match (&logical, d["viewport"].as_object()) {
        (Some(l), _) => match (l["width"].as_f64(), ix.media.width as f64) {
            (Some(w), mw) if w > 0.0 => Some(r6(mw / w)),
            _ => None,
        },
        _ => None,
    };
    let t = ix.trace.as_ref();
    json!({
        "input_kind": ix.source.kind,
        "media": {"name": ix.source.media_name, "container": ix.media.container, "codec": ix.media.codec, "size": [ix.media.width, ix.media.height],
                  "frames": ix.frames(), "first_pts_s": r6(ix.pts_s(0)), "end_s": r6(ix.end_s()), "elapsed_s": r6(ix.end_s() - ix.pts_s(0)),
                  "median_interval_s": r6(median_interval(ix)), "variable_rate": variable_rate(ix)},
        "mode": r.decl["mode"],
        "viewport": d["viewport"], "logical_viewport": logical, "scale": scale,
        "capture": d["capture"],
        "alignment": {"state": t.map(|t| t.alignment.clone()).unwrap_or_else(|| "none".into()), "why": t.and_then(|t| t.alignment_why.clone()),
                      "anchors": d["anchors"].as_array().map_or(0, |a| a.len()), "max_uncertainty_s": max_anchor_uncertainty(&r.decl)},
        "trace": {"present": t.is_some(), "complete": t.map(|t| t.complete)},
        "regions": ix.regions.iter().map(|g| json!({"id": g.id, "initial_box": g.bbox, "tracked": g.tracked, "why_not_tracked": g.why_not_tracked})).collect::<Vec<_>>(),
        "index": {"status": r.index_status, "file": index::file_label(&r.index_path), "bytes": r.index_bytes, "retina": ix.retina, "format": ix.format, "algorithm": ix.algorithm},
        "coverage": {"activity": ix.coverage.activity.status, "track": ix.coverage.track.status, "track_why": ix.coverage.track.why, "cadence": ix.coverage.cadence.status},
        "units": {"total": r.units_total, "compared": r.units.len()},
    })
}

fn coverage_of(r: &Rec) -> Value {
    let a = &r.decl["animations"];
    let runs: Vec<Value> = r
        .units
        .iter()
        .filter(|u| u.kind == "run" && u.status == "interrupted")
        .map(|u| json!({"animation": u.name, "run": u.id, "occurrence": u.occ}))
        .collect();
    let declared = a["catalog"] == "declared";
    json!({
        "catalog": if declared { "declared" } else { "absent" },
        "declared": a["declared"], "seen": a["observed"], "interrupted": runs,
        "never_triggered": if declared { a["never_triggered"].clone() } else { Value::Null },
        "coverage": if declared { a["coverage"].clone() } else { json!("unknown") },
        "unknown_because": if declared { a["coverage_unknown_because"].clone() } else { json!("the manifest declares no animation catalog: whether anything never ran cannot be known") },
        "undeclared": a["undeclared"], "status_counts": a["status_counts"],
    })
}

// ------------------------------------------------------------------ alerts

const REGION_CLASSES: [&str; 6] = ["position_jump", "scale_jump", "disappearance", "transient_gap", "content_change", "reappearance"];

fn is_gap(a: &Alert) -> bool {
    a.class == "timing_gap"
}

/// The gaps of a recording, sorted by first frame: timing gap alerts, and holds the cadence
/// attributes to the recorder. Built once, so a lookup costs the gaps that can reach the frames.
struct Gaps {
    v: Vec<(usize, usize, String)>,
    max_len: usize,
}

impl Gaps {
    fn of(ix: &Index) -> Gaps {
        let mut v: Vec<(usize, usize, String)> = ix
            .alerts
            .iter()
            .filter(|a| a.alert && is_gap(a))
            .map(|a| (a.first, a.end, format!("a timing gap ({}, frames [{}, {}))", a.source, a.first, a.end)))
            .chain(
                ix.holds
                    .iter()
                    .filter(|h| h.cause == "recorder_gap")
                    .map(|h| (h.first, h.end, format!("a hold attributed to the recorder (frames [{}, {}))", h.first, h.end))),
            )
            .collect();
        v.sort();
        let max_len = v.iter().map(|g| g.1.saturating_sub(g.0)).max().unwrap_or(0);
        Gaps { v, max_len }
    }
    /// A gap meeting frames `[first - slack, end + slack)`.
    fn near(&self, first: usize, end: usize, slack: usize) -> Option<String> {
        let (lo, hi) = (first.saturating_sub(slack), end + slack);
        let mut i = self.v.partition_point(|g| g.0 < hi);
        while i > 0 {
            i -= 1;
            let g = &self.v[i];
            if g.0 + self.max_len <= lo {
                break;
            }
            if g.1 > lo {
                return Some(g.2.clone());
            }
        }
        None
    }
}

#[derive(Clone, Debug)]
struct An {
    id: usize,
    class: String,
    region: String,
    status: String,
    first: usize,
    end: usize,
    rel: [f64; 2],
    note: Option<String>,
}

fn anoms(ix: &Index, kb: usize, ke: usize, anchor: f64) -> Vec<An> {
    ix.alerts
        .iter()
        .filter(|a| a.alert && !is_gap(a) && a.first < ke && a.end > kb)
        .map(|a| An {
            id: a.id,
            class: a.class.clone(),
            region: a.region.clone().unwrap_or_else(|| "_global".into()),
            status: a.status.clone(),
            first: a.first,
            end: a.end,
            rel: [ix.pts_s(a.first) - anchor, ix.pts_s(a.end - 1) + interval(ix, a.end - 1) - anchor],
            note: a.note.clone(),
        })
        .collect()
}

fn an_json(ix: &Index, a: &An) -> Value {
    json!({"alert": a.id, "status": a.status, "frames": [a.first, a.end], "pts_s": [r6(ix.pts_s(a.first)), r6(ix.pts_s(a.end - 1))], "relative_s": [r6(a.rel[0]), r6(a.rel[1])], "note": a.note})
}

// ------------------------------------------------------------------ differences

fn diff(field: &str, b: Value, a: Value, effect: &str, note: &str) -> Value {
    json!({"field": field, "before": b, "after": a, "effect": effect, "note": note})
}

fn differences(b: &Rec, a: &Rec) -> Vec<Value> {
    let mut v = vec![];
    let (fb, fa) = (facts(b), facts(a));
    let same = |p: &str, x: &Value, y: &Value| x[p] == y[p];
    if fb["media"]["size"] != fa["media"]["size"] {
        v.push(diff(
            "media_size",
            fb["media"]["size"].clone(),
            fa["media"]["size"].clone(),
            "blocks_comparison",
            "pictures of different sizes: pixel geometry and the detectors' thresholds are not comparable",
        ));
    }
    if fb["viewport"] != fa["viewport"] && !(fb["viewport"].is_null() || fa["viewport"].is_null()) {
        v.push(diff("viewport", fb["viewport"].clone(), fa["viewport"].clone(), "blocks_comparison", "the declared rendered sizes differ"));
    } else if fb["viewport"].is_null() != fa["viewport"].is_null() {
        v.push(diff("viewport", fb["viewport"].clone(), fa["viewport"].clone(), "limits_claims", "only one recording declares its viewport"));
    }
    if fb["logical_viewport"] != fa["logical_viewport"] || fb["scale"] != fa["scale"] {
        let blocks = !fb["scale"].is_null() && !fa["scale"].is_null() && fb["scale"] != fa["scale"];
        v.push(diff(
            "scale",
            json!({"logical_viewport": fb["logical_viewport"], "scale": fb["scale"]}),
            json!({"logical_viewport": fa["logical_viewport"], "scale": fa["scale"]}),
            if blocks { "blocks_comparison" } else { "limits_claims" },
            "the ratio of media pixels to logical pixels",
        ));
    }
    if fb["mode"] != fa["mode"] {
        v.push(diff(
            "mode",
            fb["mode"].clone(),
            fa["mode"].clone(),
            "blocks_comparison",
            "a fixed-step render and a live capture do not measure the same thing (timing, pacing)",
        ));
    }
    if fb["capture"]["source"] != fa["capture"]["source"] {
        v.push(diff(
            "capture.source",
            fb["capture"]["source"].clone(),
            fa["capture"]["source"].clone(),
            "blocks_comparison",
            "recordings made by different capture paths",
        ));
    }
    for p in ["scope", "permission", "instrumentation"] {
        if !same(p, &fb["capture"], &fa["capture"]) {
            v.push(diff(&format!("capture.{p}"), fb["capture"][p].clone(), fa["capture"][p].clone(), "limits_claims", "the capture declarations differ"));
        }
    }
    if fb["media"]["codec"] != fa["media"]["codec"] {
        v.push(diff("media.codec", fb["media"]["codec"].clone(), fa["media"]["codec"].clone(), "info", "compression differs; pixel noise may differ"));
    }
    if fb["media"]["median_interval_s"] != fa["media"]["median_interval_s"] || fb["media"]["variable_rate"] != fa["media"]["variable_rate"] {
        v.push(diff(
            "frame_rate",
            json!({"median_interval_s": fb["media"]["median_interval_s"], "variable": fb["media"]["variable_rate"]}),
            json!({"median_interval_s": fa["media"]["median_interval_s"], "variable": fa["media"]["variable_rate"]}),
            "info",
            "times come from the stored presentation timestamps, not from frame counts",
        ));
    }
    if fb["alignment"]["state"] != fa["alignment"]["state"] || fb["alignment"]["max_uncertainty_s"] != fa["alignment"]["max_uncertainty_s"] {
        v.push(diff(
            "anchors",
            fb["alignment"].clone(),
            fa["alignment"].clone(),
            "limits_claims",
            "anchor quality bounds how well engine time is placed on the media",
        ));
    }
    if fb["coverage"] != fa["coverage"] {
        v.push(diff(
            "analysis_coverage",
            fb["coverage"].clone(),
            fa["coverage"].clone(),
            "limits_claims",
            "the stages analysed different frames or did not run",
        ));
    }
    let (cb, ca) = (coverage_of(b), coverage_of(a));
    if cb["declared"] != ca["declared"] || cb["catalog"] != ca["catalog"] {
        v.push(diff("animation_catalog", cb["declared"].clone(), ca["declared"].clone(), "limits_claims", "the declared animations differ"));
    }
    if cb["never_triggered"] != ca["never_triggered"] {
        v.push(diff(
            "never_triggered",
            cb["never_triggered"].clone(),
            ca["never_triggered"].clone(),
            "info",
            "animations that never ran differ (unknown without a catalog and a complete trace)",
        ));
    }
    if fb["trace"] != fa["trace"] {
        v.push(diff("trace", fb["trace"].clone(), fa["trace"].clone(), "limits_claims", "one trace is absent or incomplete"));
    }
    v
}

fn initial_state(b: &Rec, a: &Rec) -> Vec<Value> {
    let mut v = vec![];
    for rb in &b.ix.regions {
        if let Some(ra) = a.ix.regions.iter().find(|r| r.id == rb.id) {
            let off = ((ra.bbox[0] - rb.bbox[0]).powi(2) + (ra.bbox[1] - rb.bbox[1]).powi(2)).sqrt();
            let size = rb.bbox[2].max(rb.bbox[3]);
            let tol = GEOM_PX.max(GEOM_SHARE * size);
            v.push(json!({"region": rb.id, "before": rb.bbox, "after": ra.bbox, "offset_px": r6(off),
                          "status": if off <= tol && (ra.bbox[2] - rb.bbox[2]).abs() <= tol && (ra.bbox[3] - rb.bbox[3]).abs() <= tol { "same" } else { "differs" }}));
        } else {
            v.push(json!({"region": rb.id, "before": rb.bbox, "after": null, "status": "missing_in_after"}));
        }
    }
    for ra in &a.ix.regions {
        if !b.ix.regions.iter().any(|r| r.id == ra.id) {
            v.push(json!({"region": ra.id, "before": null, "after": ra.bbox, "status": "missing_in_before"}));
        }
    }
    v
}

// ------------------------------------------------------------------ matching

struct PairIn<'a> {
    before: Option<&'a Unit>,
    after: Option<&'a Unit>,
    /// Set when the units cannot be paired: (code, detail).
    block: Option<(&'static str, String)>,
    /// Set when the instance exists but was not examined (the per-recording cap, a trace the index cut): (code, detail).
    unexamined: Option<(&'static str, String)>,
    kind: String,
    name: String,
    occ: usize,
}

fn match_units<'a>(b: &'a Rec, a: &'a Rec) -> Vec<PairIn<'a>> {
    let group = |r: &'a Rec| {
        let mut m: BTreeMap<(String, String), Vec<&'a Unit>> = BTreeMap::new();
        for u in &r.units {
            m.entry((u.kind.clone(), u.name.clone())).or_default().push(u);
        }
        for v in m.values_mut() {
            v.sort_by_key(|u| u.occ);
        }
        m
    };
    let (gb, ga) = (group(b), group(a));
    let mut keys: Vec<&(String, String)> = gb.keys().chain(ga.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut out = vec![];
    for k in keys {
        let (vb, va) = (gb.get(k).map_or(&[][..], |v| v), ga.get(k).map_or(&[][..], |v| v));
        // Counts come from the whole trace, not from the units kept under the cap.
        let (tb, ta) = (b.totals.get(k).copied().unwrap_or(vb.len()), a.totals.get(k).copied().unwrap_or(va.len()));
        let n = vb.len().max(va.len());
        for i in 0..n {
            let (ub, ua) = (vb.get(i).copied(), va.get(i).copied());
            let unexamined = if !b.trace_complete || !a.trace_complete {
                Some((
                    "trace_truncated",
                    "the index holds fewer trace rows than the trace has: instance counts are lower bounds and instances are not matched by position"
                        .to_string(),
                ))
            } else if (ub.is_none() && i < tb) || (ua.is_none() && i < ta) {
                Some(("units_not_compared", format!("instance {} lies beyond the first {MAX_UNITS} units kept per recording", i + 1)))
            } else {
                None
            };
            let block = if tb != ta && tb > 0 && ta > 0 {
                Some(("repeat_count_differs", format!("{tb} instances before, {ta} after: instances are not matched by guessing")))
            } else if let (Some(x), Some(y)) = (ub, ua) {
                if x.id != y.id {
                    Some((
                        "run_id_differs",
                        format!(
                            "run ids differ as typed values: {} before, {} after",
                            x.id.as_ref().map_or("none".into(), |v| v.to_string()),
                            y.id.as_ref().map_or("none".into(), |v| v.to_string())
                        ),
                    ))
                } else if x.target != y.target {
                    Some(("target_differs", format!("targets differ: {:?} before, {:?} after", x.target, y.target)))
                } else {
                    None
                }
            } else {
                None
            };
            out.push(PairIn { before: ub, after: ua, block, unexamined, kind: k.0.clone(), name: k.1.clone(), occ: i + 1 });
        }
    }
    out
}

// ------------------------------------------------------------------ one pair

struct Side<'a> {
    rec: &'a Rec,
    unit: &'a Unit,
    anchor: f64,
    bound: f64,
    kb: usize,
    ke: usize,
    t0: f64,
    t1: f64,
    covered: bool,
}

#[derive(Default)]
struct Pair {
    outcome: String,
    reasons: Vec<(String, String)>,
    items: Vec<Value>,
    elapsed: Value,
    trajectories: Vec<Value>,
    window: Value,
    /// Items that carry the data for evidence: (item index, before frames, after frames, region).
    ev: Vec<EvTarget>,
    /// The frames each recording's window covered, when the pair got as far as placing them.
    frames: Option<[(usize, usize); 2]>,
}

#[derive(Clone)]
struct EvTarget {
    id: String,
    outcome: String,
    region: Option<String>,
    before: Option<(usize, usize)>,
    after: Option<(usize, usize)>,
}

fn reason(code: &str, detail: impl Into<String>) -> (String, String) {
    (code.to_string(), detail.into())
}

fn reasons_json(r: &[(String, String)]) -> Value {
    Value::Array(r.iter().map(|(c, d)| json!({"code": c, "detail": d})).collect())
}

fn dur_of(u: &Unit) -> Option<f64> {
    match (u.at, u.end) {
        (Some(s), Some(e)) if u.kind == "run" && e[0] >= s[0] => Some(e[0] - s[0]),
        _ => u.dur_decl,
    }
}

fn side<'a>(rec: &'a Rec, unit: &'a Unit, rel: (f64, f64)) -> Option<Side<'a>> {
    let at = unit.at?;
    let (t0, t1) = (at[1] + rel.0, at[2] + rel.1);
    let (kb, ke) = frames_in(&rec.ix, t0, t1);
    Some(Side { rec, unit, anchor: at[0], bound: ((at[2] - at[1]) / 2.0).max(0.0), kb, ke, t0, t1, covered: covered(&rec.ix, t0, t1) })
}

fn side_json(s: &Side) -> Value {
    json!({"anchor_s": r6(s.anchor), "bound_s": r6(s.bound), "window_s": [r6(s.t0), r6(s.t1)], "frames": [s.kb, s.ke], "recorded": s.covered})
}

fn track_complete(ix: &Index, ke: usize) -> bool {
    ix.coverage.track.status != "not_run" && ix.coverage.track.complete_until >= ke
}

/// Why the recording `s` cannot support a claim of absence over its window, if it cannot.
///
/// `defect_side` is the recording that shows the defect: there the region's own absence or motion is
/// the evidence, so only what makes the recording itself unreliable counts (the window, the event
/// lists, the alignment); on the other side the region must also be tracked and visible.
fn limits(s: &Side, region: &str, lo: usize, hi: usize, sname: &str, defect_side: bool) -> Vec<(String, String)> {
    let ix = &s.rec.ix;
    let mut v = vec![];
    if !s.covered {
        v.push(reason(
            "window_not_recorded",
            format!("the {sname} recording covers {:.3}..{:.3} s; the window is {:.3}..{:.3} s", ix.pts_s(0), ix.end_s(), s.t0, s.t1),
        ));
    }
    if !track_complete(ix, s.ke) {
        v.push(reason("alert_lists_incomplete", format!("the {sname} recording's region events are {} for these frames", ix.coverage.track.status)));
    }
    match traj(ix, region, lo.saturating_sub(1), hi + 1) {
        _ if defect_side => {}
        None => v.push(reason("region_not_tracked", format!("`{region}` is not tracked in the {sname} recording"))),
        Some((tr, complete)) => {
            if !complete {
                v.push(reason("observations_incomplete", format!("the {sname} recording's observations of `{region}` stop before the window's end")));
            }
            let want = (hi + 1).min(ix.frames()) - lo.saturating_sub(1).min((hi + 1).min(ix.frames()));
            let vis = tr.iter().filter(|p| p.vis).count();
            if vis < want {
                v.push(reason("region_not_visible", format!("`{region}` is visible in {vis} of {want} frames of the {sname} recording around the interval")));
            }
        }
    }
    if let Some(g) = s.rec.gaps.near(lo, hi, 3) {
        v.push(reason("capture_gap", format!("{g} in the {sname} recording")));
    }
    let hb = ix.median_interval_s().max(1e-9);
    if s.bound > POOR_FRAMES * hb {
        v.push(reason("alignment_poor", format!("the {sname} placement bound {:.3} s exceeds {POOR_FRAMES} frame intervals", s.bound)));
    }
    v
}

/// The before frames of an interval of the after recording, and the other way, through times
/// relative to each unit's anchor.
fn map_frames(from: &Side, to: &Side, a: &An) -> (usize, usize) {
    let (t0, t1) = (to.anchor + a.rel[0] + 1e-9, to.anchor + a.rel[1] - 1e-9);
    let (f, e) = frames_in(&to.rec.ix, t0, t1.max(t0));
    let _ = from;
    (f, e.max(f + 1))
}

fn corroborated(class: &str, s: &Side, region: &str, lo: usize, hi: usize) -> Option<(bool, Value)> {
    let ix = &s.rec.ix;
    let (tr, _) = traj(ix, region, lo.saturating_sub(3), hi + 3)?;
    match class {
        "position_jump" => {
            let c = continuity(&tr, region_size(ix, region), lo.saturating_sub(1), hi + 1);
            Some((c.status == "discontinuous", cont_json(&c)))
        }
        "disappearance" | "transient_gap" | "content_change" | "reappearance" => {
            let inside: Vec<&Pt> = tr.iter().filter(|p| p.pos >= lo && p.pos < hi).collect();
            let hidden = inside.iter().filter(|p| !p.vis).count();
            Some((!inside.is_empty() && hidden > 0, json!({"frames": inside.len(), "not_visible_frames": hidden})))
        }
        _ => None,
    }
}

fn clean_here(class: &str, s: &Side, region: &str, lo: usize, hi: usize) -> Option<(bool, Value)> {
    let ix = &s.rec.ix;
    let (tr, _) = traj(ix, region, lo.saturating_sub(3), hi + 3)?;
    match class {
        "position_jump" => {
            let c = continuity(&tr, region_size(ix, region), lo.saturating_sub(1), hi + 1);
            Some((c.status == "continuous", cont_json(&c)))
        }
        "disappearance" | "transient_gap" | "content_change" | "reappearance" => {
            let inside: Vec<&Pt> = tr.iter().filter(|p| p.pos >= lo && p.pos < hi).collect();
            let hidden = inside.iter().filter(|p| !p.vis).count();
            Some((!inside.is_empty() && hidden == 0, json!({"frames": inside.len(), "not_visible_frames": hidden})))
        }
        _ => None,
    }
}

fn confidence(outcome: &str, why: &[String]) -> Value {
    let level = match outcome {
        "fixed" | "new_regression" => "high",
        "unchanged" => "medium",
        _ => "low",
    };
    json!({"level": level, "basis": why})
}

fn compare_pair(b: &Rec, a: &Rec, p: &PairIn, rel_action: (f64, f64), blocking: &[String]) -> (Pair, Value) {
    let key = format!("{}:{}#{}", p.kind, p.name, p.occ);
    let mut out = Pair::default();
    let head = |out: &Pair| {
        json!({
            "unit": key, "kind": p.kind, "name": p.name, "occurrence": p.occ,
            "id": {"before": p.before.and_then(|u| u.id.clone()), "after": p.after.and_then(|u| u.id.clone())},
            "outcome": out.outcome, "reasons": reasons_json(&out.reasons),
        })
    };
    // Units that cannot be paired, or recordings that cannot be compared.
    if !blocking.is_empty() {
        out.outcome = "incomparable".into();
        out.reasons.push(reason("recording_differs", format!("the recordings differ in: {}", blocking.join(", "))));
        let h = head(&out);
        return (out, h);
    }
    if let Some((c, d)) = &p.block {
        out.outcome = "incomparable".into();
        out.reasons.push(reason(c, d.clone()));
        let h = head(&out);
        return (out, h);
    }
    if let Some((c, d)) = &p.unexamined {
        out.outcome = "insufficient_evidence".into();
        out.reasons.push(reason(c, d.clone()));
        let h = head(&out);
        return (out, h);
    }
    let (ub, ua) = match (p.before, p.after) {
        (Some(x), Some(y)) => (x, y),
        (Some(_), None) => {
            out.outcome = "insufficient_evidence".into();
            out.reasons.push(reason("unit_missing_in_after", "the unit is in the before trace only: a missing event is not a fix"));
            let h = head(&out);
            return (out, h);
        }
        _ => {
            out.outcome = "insufficient_evidence".into();
            out.reasons.push(reason("unit_missing_in_before", "the unit is in the after trace only: there is no baseline"));
            let h = head(&out);
            return (out, h);
        }
    };
    if ub.at.is_none() || ua.at.is_none() {
        out.outcome = "insufficient_evidence".into();
        for (n, u) in [("before", ub), ("after", ua)] {
            if u.at.is_none() {
                out.reasons.push(reason(
                    "unit_unplaced",
                    format!("the {n} unit is not placed on the media timeline: {}", u.why.clone().unwrap_or_else(|| "no placement".into())),
                ));
            }
        }
        let h = head(&out);
        return (out, h);
    }
    // The relative window, the same for both recordings.
    let rel = if p.kind == "run" {
        let end = |u: &Unit| dur_of(u).unwrap_or(0.0);
        (-RUN_PAD.0, end(ub).max(end(ua)) + RUN_PAD.1)
    } else {
        rel_action
    };
    let (sb, sa) = (side(b, ub, rel).unwrap(), side(a, ua, rel).unwrap());
    out.window = json!({"relative_s": [r6(rel.0), r6(rel.1)], "before": side_json(&sb), "after": side_json(&sa)});
    out.frames = Some([(sb.kb, sb.ke), (sa.kb, sa.ke)]);
    out.elapsed = elapsed(&sb, &sa, p);
    // Shared regions.
    let shared: Vec<String> = b.ix.regions.iter().filter(|r| a.ix.regions.iter().any(|q| q.id == r.id)).map(|r| r.id.clone()).collect();
    for rg in &shared {
        out.trajectories.push(trajectory(&sb, &sa, rg, rel.0));
    }
    // Whole-window observation limits.
    if !sb.covered || !sa.covered {
        for (n, s) in [("before", &sb), ("after", &sa)] {
            if !s.covered {
                out.reasons.push(reason(
                    "window_not_recorded",
                    format!("the {n} recording covers {:.3}..{:.3} s; the window is {:.3}..{:.3} s", s.rec.ix.pts_s(0), s.rec.ix.end_s(), s.t0, s.t1),
                ));
            }
        }
    }
    for (n, s) in [("before", &sb), ("after", &sa)] {
        if s.covered && !track_complete(&s.rec.ix, s.ke) {
            out.reasons
                .push(reason("alert_lists_incomplete", format!("the {n} recording's region events are {} for the window", s.rec.ix.coverage.track.status)));
        }
        if s.bound > POOR_FRAMES * s.rec.ix.median_interval_s() {
            out.reasons.push(reason("alignment_poor", format!("the {n} placement bound {:.3} s exceeds {POOR_FRAMES} frame intervals", s.bound)));
        }
    }
    // Anomalies.
    let (mut ab, mut aa) = (anoms(&b.ix, sb.kb, sb.ke, sb.anchor), anoms(&a.ix, sa.kb, sa.ke, sa.anchor));
    let mut capped = false;
    for v in [&mut ab, &mut aa] {
        if v.len() > MAX_ANOMALIES {
            v.truncate(MAX_ANOMALIES);
            capped = true;
        }
    }
    if capped {
        out.reasons
            .push(reason("too_many_events", format!("more than {MAX_ANOMALIES} region events in the window of a recording: only the first are compared")));
    }
    let window_ok = out.reasons.is_empty();
    // What limits the whole window blocks every claim of a fix or a regression in it, whichever
    // recording shows the event: such an item is evidence of nothing.
    let pair_block: Vec<(String, String)> = out.reasons.clone();
    // Two events are the same when their times, relative to each unit's anchor, agree within two frames
    // and the placement uncertainty of both anchors.
    let slop = 2.0 * b.ix.median_interval_s().max(a.ix.median_interval_s()) + sb.bound + sa.bound;
    let mut n = 0usize;
    let mut next = |out: &mut Pair| -> String {
        n += 1;
        let _ = out;
        format!("{}.{}", key, n)
    };
    // Matched anomalies first.
    let mut matched: Vec<(An, An)> = vec![];
    let mut rest_a: Vec<An> = vec![];
    for x in aa.drain(..) {
        if let Some(i) = ab.iter().position(|y| y.class == x.class && y.region == x.region && x.rel[0] <= y.rel[1] + slop && y.rel[0] <= x.rel[1] + slop) {
            matched.push((ab.remove(i), x));
        } else {
            rest_a.push(x);
        }
    }
    let push = |out: &mut Pair, it: Value, tgt: EvTarget| {
        if out.items.len() < MAX_ITEMS_PER_PAIR {
            out.items.push(it);
            out.ev.push(tgt);
        }
    };
    for (x, y) in &matched {
        let id = next(&mut out);
        let gap = b
            .gaps
            .near(x.first, x.end, 2)
            .map(|g| format!("{g} in the before recording"))
            .or_else(|| a.gaps.near(y.first, y.end, 2).map(|g| format!("{g} in the after recording")));
        let (oc, rs) = if let Some(g) = gap {
            ("insufficient_evidence", vec![reason("capture_gap_overlaps", format!("{g}: the same event on both sides cannot be told from a capture fault"))])
        } else if x.status != "candidate" || y.status != "candidate" {
            ("insufficient_evidence", vec![reason("undetermined", "the event is not a candidate on both sides: the pixels cannot decide")])
        } else {
            ("unchanged", vec![])
        };
        let it = json!({"id": id, "outcome": oc, "class": x.class, "region": x.region, "before": an_json(&b.ix, x), "after": an_json(&a.ix, y),
                        "confidence": confidence(oc, &[]), "reasons": reasons_json(&rs)});
        push(
            &mut out,
            it,
            EvTarget {
                id,
                outcome: oc.into(),
                region: (x.region != "_global").then(|| x.region.clone()),
                before: Some((x.first, x.end)),
                after: Some((y.first, y.end)),
            },
        );
    }
    // Before only: candidate fix.
    for x in &ab {
        let id = next(&mut out);
        let mut rs: Vec<(String, String)> = vec![];
        let mut basis: Vec<String> = vec![];
        let mut corr = json!({});
        let mut after_frames = None;
        let mapped = map_frames(&sb, &sa, x);
        after_frames = after_frames.or(Some(mapped));
        if x.status != "candidate" {
            rs.push(reason("undetermined", "the event was not a candidate in the before recording"));
        }
        if let Some(g) = b.gaps.near(x.first, x.end, 2) {
            rs.push(reason("capture_gap_overlaps", format!("{g} in the before recording")));
        }
        if x.region == "_global" {
            rs.push(reason("no_independent_check", "a whole-picture event has no region path to check independently"));
        } else {
            rs.extend(limits(&sb, &x.region, x.first, x.end, "before", true));
            rs.extend(limits(&sa, &x.region, mapped.0, mapped.1, "after", false));
            match (corroborated(&x.class, &sb, &x.region, x.first, x.end), clean_here(&x.class, &sa, &x.region, mapped.0, mapped.1)) {
                (Some((cb, jb)), Some((ca, ja))) => {
                    corr = json!({"before": jb, "after": ja});
                    if !cb {
                        rs.push(reason("not_corroborated", "the region's own path does not show the defect in the before recording"));
                    }
                    if !ca {
                        rs.push(reason("after_not_clean", "the region's own path is not clean in the after recording over the interval"));
                    }
                    if cb && ca {
                        basis.push("the region's path shows the defect before and is clean after".into());
                    }
                }
                _ => rs.push(reason("no_independent_check", format!("`{}` events have no independent check of the region's path", x.class))),
            }
        }
        rs.extend(pair_block.iter().cloned());
        rs.sort();
        rs.dedup();
        let oc = if rs.is_empty() { "fixed" } else { "insufficient_evidence" };
        if oc == "fixed" {
            basis.push("the after recording observed the window fully, with complete event lists and no capture gap".into());
        }
        let it = json!({"id": id, "outcome": oc, "class": x.class, "region": x.region, "before": an_json(&b.ix, x), "after": null,
                        "corroboration": corr, "confidence": confidence(oc, &basis), "reasons": reasons_json(&rs)});
        push(
            &mut out,
            it,
            EvTarget { id, outcome: oc.into(), region: (x.region != "_global").then(|| x.region.clone()), before: Some((x.first, x.end)), after: after_frames },
        );
    }
    // After only: candidate regression.
    for y in &rest_a {
        let id = next(&mut out);
        let mut rs: Vec<(String, String)> = vec![];
        let mut basis: Vec<String> = vec![];
        let mut corr = json!({});
        let mapped = map_frames(&sa, &sb, y);
        if y.status != "candidate" {
            rs.push(reason("undetermined", "the event is not a candidate in the after recording: the pixels cannot decide"));
        }
        if let Some(g) = a.gaps.near(y.first, y.end, 2) {
            rs.push(reason("capture_gap_overlaps", format!("{g} in the after recording: a capture fault cannot be told from a regression")));
        }
        if y.region == "_global" {
            rs.push(reason("no_independent_check", "a whole-picture event has no region path to check independently"));
        } else {
            rs.extend(limits(&sa, &y.region, y.first, y.end, "after", true));
            rs.extend(limits(&sb, &y.region, mapped.0, mapped.1, "before", false));
            match (corroborated(&y.class, &sa, &y.region, y.first, y.end), clean_here(&y.class, &sb, &y.region, mapped.0, mapped.1)) {
                (Some((ca, ja)), Some((cb, jb))) => {
                    corr = json!({"before": jb, "after": ja});
                    if !ca {
                        rs.push(reason("not_corroborated", "the region's own path does not show the defect in the after recording"));
                    }
                    if !cb {
                        rs.push(reason("before_not_clean", "the region's own path is not clean in the before recording over the interval"));
                    }
                    if ca && cb {
                        basis.push("the region's path shows the defect after and was clean before".into());
                    }
                }
                _ => rs.push(reason("no_independent_check", format!("`{}` events have no independent check of the region's path", y.class))),
            }
        }
        rs.extend(pair_block.iter().cloned());
        rs.sort();
        rs.dedup();
        let oc = if rs.is_empty() { "new_regression" } else { "insufficient_evidence" };
        if oc == "new_regression" {
            basis.push("the before recording observed the window fully, with complete event lists and no capture gap".into());
        }
        let it = json!({"id": id, "outcome": oc, "class": y.class, "region": y.region, "before": null, "after": an_json(&a.ix, y),
                        "corroboration": corr, "confidence": confidence(oc, &basis), "reasons": reasons_json(&rs)});
        push(
            &mut out,
            it,
            EvTarget { id, outcome: oc.into(), region: (y.region != "_global").then(|| y.region.clone()), before: Some(mapped), after: Some((y.first, y.end)) },
        );
    }
    // Roll up.
    let any = |o: &str| out.items.iter().any(|i| i["outcome"] == o);
    out.outcome = if any("new_regression") {
        "new_regression"
    } else if any("insufficient_evidence") || !window_ok {
        "insufficient_evidence"
    } else if any("fixed") {
        "fixed"
    } else {
        "unchanged"
    }
    .into();
    if !window_ok && !any("new_regression") && out.reasons.is_empty() {
        out.reasons.push(reason("window_limited", "the window was not fully observed"));
    }
    let _ = &mut ab;
    let h = head(&out);
    (out, h)
}

fn elapsed(sb: &Side, sa: &Side, p: &PairIn) -> Value {
    let tol = |s: &Side| s.bound + interval(&s.rec.ix, 0).max(s.rec.ix.median_interval_s());
    let verdict = |d: f64, t: f64| {
        if d.abs() <= t {
            "within_uncertainty"
        } else if d > 0.0 {
            "slower"
        } else {
            "faster"
        }
    };
    let mut trace = json!({"status": "unknown", "why": "the unit has no measurable end"});
    if p.kind == "run" {
        if let (Some(db), Some(da)) = (dur_of(sb.unit), dur_of(sa.unit)) {
            let bound = |u: &Unit| u.at.zip(u.end).map_or(0.0, |(s, e)| (s[2] - s[1]) / 2.0 + (e[2] - e[1]) / 2.0);
            let t = bound(sb.unit) + bound(sa.unit) + tol(sb).max(tol(sa)) - sb.bound.min(sa.bound);
            let d = da - db;
            let (eb, ea) = (sb.unit.end.is_some(), sa.unit.end.is_some());
            if eb && ea {
                trace = json!({"status": verdict(d, t), "before_s": r6(db), "after_s": r6(da), "delta_s": r6(d), "tolerance_s": r6(t), "basis": "the run's start and end placed on each media timeline"});
            } else {
                // A run with no end event has only a declared duration: it says what was meant, not what happened.
                trace = json!({"status": "unknown", "why": "a run has no end event, so its measured duration is unknown", "declared_before_s": r6(db), "declared_after_s": r6(da),
                               "end_event": {"before": eb, "after": ea}, "basis": "declared durations are reported, never compared"});
            }
        }
    }
    // The visible motion of the shared regions inside the window, relative to the unit's anchor.
    let mut visible = json!({"status": "unknown", "why": "no shared region was observed moving in both windows"});
    for r in &sb.rec.ix.regions {
        let (tb, ta) = (traj(&sb.rec.ix, &r.id, sb.kb, sb.ke), traj(&sa.rec.ix, &r.id, sa.kb, sa.ke));
        if let (Some((tb, _)), Some((ta, _))) = (tb, ta) {
            if let (Some(mb), Some(ma)) = (motion_span(&tb), motion_span(&ta)) {
                let t = tol(sb).max(tol(sa));
                // A window that ends inside the motion measures the window, not the motion.
                let clipped = |tr: &[Pt], m: (f64, f64)| tr.len() > 2 && (m.0 <= tr[1].t + 1e-9 || m.1 >= tr[tr.len() - 1].t - 1e-9);
                let (cb, ca) = (clipped(&tb, mb), clipped(&ta, ma));
                let (db, da) = (mb.1 - mb.0, ma.1 - ma.0);
                let (ob, oa) = (mb.0 - sb.anchor, ma.0 - sa.anchor);
                let d = da - db;
                let l = oa - ob;
                visible = json!({
                    "status": if cb || ca { "unknown" } else { verdict(d, t) }, "region": r.id,
                    "clipped": {"before": cb, "after": ca, "note": "true when the window starts or ends inside the motion; the extent is then unknown, not equal"},
                    "before_s": r6(db), "after_s": r6(da), "delta_s": r6(d), "tolerance_s": r6(t),
                    "first_motion_after_anchor_s": {"before": r6(ob), "after": r6(oa), "delta_s": r6(l), "status": verdict(l, t)},
                    "basis": "first to last step of at least 1 px of the region, from the stored presentation times",
                });
                break;
            }
        }
    }
    let (st, sv) = (trace["status"].as_str().unwrap_or("unknown"), visible["status"].as_str().unwrap_or("unknown"));
    let status = match (st, sv) {
        ("unknown", v) => v,
        (t, "unknown") => t,
        (t, v) if t == v => t,
        _ => "inconsistent",
    };
    json!({"status": status, "trace": trace, "visible_motion": visible,
           "note": "elapsed-time differences are reported, never a regression or a fix by themselves: the intended duration is unknown"})
}

fn trajectory(sb: &Side, sa: &Side, region: &str, rel0: f64) -> Value {
    let (tb, ta) = (traj(&sb.rec.ix, region, sb.kb, sb.ke), traj(&sa.rec.ix, region, sa.kb, sa.ke));
    let (Some((tb, cb)), Some((ta, ca))) = (tb, ta) else {
        return json!({"region": region, "geometry": {"status": "incomparable", "why": "the region is not tracked in both recordings"}, "continuity": {"status": "unknown"}});
    };
    let size = region_size(&sb.rec.ix, region).max(region_size(&sa.rec.ix, region));
    let tol = GEOM_PX.max(GEOM_SHARE * size);
    let vis = |t: &[Pt]| t.iter().filter(|p| p.vis).count();
    let obs = json!({"before": {"visible": vis(&tb), "window_frames": sb.ke - sb.kb, "complete": cb}, "after": {"visible": vis(&ta), "window_frames": sa.ke - sa.kb, "complete": ca}});
    // Paths against time since the anchor, as displacements from the position at the window's start.
    let rb: Vec<Pt> = tb.iter().map(|p| Pt { t: p.t - sb.anchor, ..*p }).collect();
    let ra: Vec<Pt> = ta.iter().map(|p| Pt { t: p.t - sa.anchor, ..*p }).collect();
    let (p0b, p0a) = (at(&rb, rel0), at(&ra, rel0));
    let initial = match (p0b, p0a) {
        (Some(x), Some(y)) => {
            json!({"before": [r6(x[0]), r6(x[1])], "after": [r6(y[0]), r6(y[1])], "offset_px": r6(((x[0] - y[0]).powi(2) + (x[1] - y[1]).powi(2)).sqrt())})
        }
        _ => json!({"status": "unknown", "why": "the region is not visible at the window's start in both recordings"}),
    };
    let geometry = match (p0b, p0a) {
        (Some(x), Some(y)) => {
            let mut devs: Vec<f64> = vec![];
            let mut scale = 0.0f64;
            let mut cmp = |from: &[Pt], to: &[Pt], fx: [f64; 2], tx: [f64; 2], sign: f64| {
                let _ = sign;
                for p in from.iter().filter(|p| p.vis) {
                    if let Some(q) = at(to, p.t) {
                        let (dx, dy) = ((p.c[0] - fx[0]) - (q[0] - tx[0]), (p.c[1] - fx[1]) - (q[1] - tx[1]));
                        devs.push((dx * dx + dy * dy).sqrt());
                    }
                }
            };
            cmp(&rb, &ra, x, y, 1.0);
            cmp(&ra, &rb, y, x, -1.0);
            for p in rb.iter().filter(|p| p.vis) {
                if let Some(q) = ra.iter().find(|q| q.vis && (q.t - p.t).abs() < 1e-3) {
                    scale = scale.max(((q.sz[0] / p.sz[0].max(1e-9)).ln()).abs().max(((q.sz[1] / p.sz[1].max(1e-9)).ln()).abs()));
                }
            }
            if devs.len() < 3 {
                json!({"status": "unknown", "why": "fewer than 3 times where both paths are observed", "samples": devs.len()})
            } else {
                devs.sort_by(|a, b| a.partial_cmp(b).unwrap());
                let (mx, md) = (*devs.last().unwrap(), devs[devs.len() / 2]);
                json!({"status": if mx <= tol { "same" } else { "differs" }, "max_deviation_px": r6(mx), "median_deviation_px": r6(md), "tolerance_px": r6(tol), "samples": devs.len(),
                       "max_log_size_ratio": r6(scale), "basis": "displacement from the position at the window's start, against time since the unit's anchor; interpolated only between visible consecutive frames"})
            }
        }
        _ => json!({"status": "unknown", "why": "the region is not visible at the window's start in both recordings"}),
    };
    let (cob, coa) = (continuity(&tb, size, sb.kb, sb.ke), continuity(&ta, size, sa.kb, sa.ke));
    let cstatus = if cob.status == coa.status {
        "same"
    } else if cob.status == "unknown" || coa.status == "unknown" {
        "unknown"
    } else {
        "differs"
    };
    json!({"region": region, "observed": obs, "initial": initial, "geometry": geometry,
           "continuity": {"status": cstatus, "before": cont_json(&cob), "after": cont_json(&coa)}})
}

// ------------------------------------------------------------------ evidence

/// What an evidence request produced for one recording and one interval.
fn evidence(r: &Rec, frames: (usize, usize), region: Option<&str>, images: usize, bytes: u64, out: &Path, rel: &str) -> Value {
    let ix = &r.ix;
    let (f0, f1) = (frames.0.saturating_sub(2), (frames.1 + 1).min(ix.frames()));
    if f1 <= f0 {
        return json!({"status": "none", "why": "the interval lies outside the recording"});
    }
    let planned: Vec<Value> = (f0..f1)
        .map(|k| json!({"pos": k, "pts_s": r6(ix.pts_s(k)), "role": if k < frames.0 { "before" } else if k < frames.1 { "during" } else { "after" }}))
        .collect();
    let mut o = query::Opts {
        input: Some(r.input.clone()),
        index: Some(r.index_path.clone()),
        window: Some(format!("{:.9}..{:.9}", ix.pts_s(f0), ix.pts_s(f1 - 1))),
        critical: vec![format!("{:.9}..{:.9}", ix.pts_s(frames.0.min(ix.frames() - 1)), ix.pts_s((frames.1.max(frames.0 + 1) - 1).min(ix.frames() - 1)))],
        max_images: Some(images),
        max_bytes: Some(bytes),
        out: Some(out.to_path_buf()),
        ..Default::default()
    };
    if let Some(g) = region {
        o.region = Some(g.to_string());
    }
    match query::query(&o) {
        Ok((rep, 0)) => {
            let strip: Vec<Value> = rep["evidence"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|e| json!({"file": format!("{rel}/{}", e["file"].as_str().unwrap_or("")), "pos": e["pos"], "pts": e["pts"], "pts_s": e["pts_s"], "kind": e["kind"],
                                        "crop": e["crop"], "size": e["size"], "bytes": e["bytes"], "class": e["class"]}))
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "status": "written", "dir": rel, "planned_frames": planned, "images": strip,
                "limits": {"max_images": images, "max_bytes": bytes},
                "output": {"images": rep["output"]["images_on_disk"], "bytes": rep["output"]["image_bytes_on_disk"]}, "omitted_total": rep["omitted_total"], "omitted_by_reason": rep["omitted_by_reason"], "next_window": rep["next_window"],
                "missing_context": missing_context(&rep),
            })
        }
        Ok((rep, code)) => json!({"status": "error", "exit": code, "planned_frames": planned, "why": rep["error"].clone(), "index": rep["index"]}),
        Err(e) => json!({"status": "error", "planned_frames": planned, "why": format!("{e:#}")}),
    }
}

fn missing_context(rep: &Value) -> Vec<String> {
    let mut v = vec![];
    if let Some(ms) = rep["moments"].as_array() {
        for m in ms {
            let c = &m["coverage"];
            if let Some(l) = c["alert_lists"].as_object() {
                for (k, st) in l {
                    let st = st["status"].as_str().unwrap_or("unknown");
                    if st != "complete" {
                        v.push(format!("the alert list of `{k}` is {st} for the window"));
                    }
                }
            }
        }
    }
    if rep["omitted_total"].as_u64().unwrap_or(0) > 0 {
        v.push(format!("{} candidate images were not written (budget)", rep["omitted_total"]));
    }
    v
}

// ------------------------------------------------------------------ options and commands

#[derive(Default)]
pub struct ReviewOpts {
    pub input: PathBuf,
    pub media: Option<PathBuf>,
    pub index: Option<PathBuf>,
    pub out: Option<PathBuf>,
    pub top: Option<usize>,
    pub max_images: Option<usize>,
    pub max_bytes: Option<u64>,
}

#[derive(Default)]
pub struct CompareOpts {
    pub before: PathBuf,
    pub after: PathBuf,
    pub before_media: Option<PathBuf>,
    pub after_media: Option<PathBuf>,
    pub before_index: Option<PathBuf>,
    pub after_index: Option<PathBuf>,
    pub relative_ms: Option<String>,
    pub out: Option<PathBuf>,
    pub top: Option<usize>,
    pub max_images: Option<usize>,
    pub max_bytes: Option<u64>,
}

struct Budget {
    top: usize,
    images: usize,
    bytes: u64,
}

fn budget(top: Option<usize>, images: Option<usize>, bytes: Option<u64>) -> Result<Budget> {
    let top = top.unwrap_or(DEFAULT_TOP);
    let images = images.unwrap_or(DEFAULT_IMAGES);
    let bytes = bytes.unwrap_or(DEFAULT_BYTES);
    if top == 0 || top > MAX_TOP {
        return Err(usage(format!("--top: 1 to {MAX_TOP}")));
    }
    if images > MAX_IMAGES {
        return Err(usage(format!("--max-images: at most {MAX_IMAGES}")));
    }
    if bytes > MAX_BYTES {
        return Err(usage(format!("--max-bytes: at most {MAX_BYTES}")));
    }
    Ok(Budget { top, images, bytes })
}

/// The absolute path `p` has, or would have once created, with every existing part resolved (links,
/// `.` and `..` included) and the missing tail kept as written. A `..` below a missing directory, or a
/// link that cannot be resolved, is refused: such a path cannot be told from one inside an input.
fn resolve_new(p: &Path) -> Result<PathBuf> {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir()?.join(p) };
    let mut cur = abs.clone();
    let mut tail: Vec<std::ffi::OsString> = vec![];
    while std::fs::symlink_metadata(&cur).is_err() {
        match cur.file_name() {
            Some(n) => {
                tail.push(n.to_owned());
                if !cur.pop() {
                    break;
                }
            }
            None => return Err(usage(format!("{}: a `..` below a missing directory cannot be resolved; give a path without it", p.display()))),
        }
    }
    let mut base = cur.canonicalize().map_err(|_| usage(format!("{}: the path cannot be resolved (a dangling or looping link?)", p.display())))?;
    for n in tail.iter().rev() {
        base.push(n);
    }
    Ok(base)
}

fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return x.dev() == y.dev() && x.ino() == y.ino();
        }
    }
    let _ = (a, b);
    false
}

/// Refuses an `--out` that exists, or that lies inside an input's directory, before anything is
/// created. The path is resolved through its nearest existing ancestor, so missing parents, links and
/// aliases (`x/../y`, a link to the session) cannot hide it. Returns the resolved path.
fn check_out(out: &Option<PathBuf>, inputs: &[&Path]) -> Result<Option<PathBuf>> {
    let Some(o) = out else { return Ok(None) };
    if let Ok(m) = std::fs::symlink_metadata(o) {
        let what = if m.file_type().is_symlink() {
            "a symbolic link"
        } else if m.is_dir() {
            "a directory"
        } else {
            "a file"
        };
        return Err(usage(format!(
            "--out {} exists ({what}): give a new path; the output is published there only when complete, never over anything",
            o.display()
        )));
    }
    let resolved = resolve_new(o)?;
    for i in inputs {
        let dir = if i.is_dir() { i.to_path_buf() } else { i.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf() };
        if let Ok(d) = dir.canonicalize() {
            if resolved.starts_with(&d) {
                return Err(usage("--out must not be inside an input session's directory"));
            }
        }
    }
    Ok(Some(resolved))
}

/// Refuses index destinations that alias each other or lie inside the output: by resolved path and by
/// file identity, so `x/../y`, a link or a hard link cannot make two recordings share one index.
fn check_index_paths(out: &Option<PathBuf>, idx: &[(&str, &Path)]) -> Result<()> {
    let mut seen: Vec<(&str, PathBuf, &Path)> = vec![];
    for (name, p) in idx {
        let r = resolve_new(p)?;
        if let Some(o) = out {
            if r.starts_with(o) {
                return Err(usage(format!("the {name} index path lies inside --out: the output must stay a new directory")));
            }
        }
        for (other, q, qp) in &seen {
            if *q == r || same_file(p, qp) {
                return Err(usage(format!(
                    "the {other} and the {name} recordings resolve to the same index file: give --before-index and --after-index, or two sessions"
                )));
            }
        }
        seen.push((name, r, p));
    }
    Ok(())
}

fn write_text(path: &Path, v: &Value) -> Result<()> {
    super::rm05::write(path, (serde_json::to_string_pretty(v)? + "\n").as_bytes())
}

fn contract_head(command: &str, schema: &str) -> Value {
    json!({
        "schema": schema, "contract": {"name": schema.split('/').next().unwrap_or(""), "version": CONTRACT_VERSION,
            "compatibility": "a consumer reads `schema`, refuses another major version, and ignores fields it does not know; a new field never changes an existing one"},
        "retina_motion": super::SCHEMA, "preview": PREVIEW, "command": command, "report_version": CONTRACT_VERSION, "retina": env!("CARGO_PKG_VERSION"),
    })
}

// ---------------------------------------------------------------- review

fn sev_rank(s: &str) -> u8 {
    match s {
        "high" => 0,
        "medium" => 1,
        "low" => 2,
        _ => 3,
    }
}

fn conf_rank(s: &str) -> u8 {
    match s {
        "high" => 0,
        "medium" => 1,
        _ => 2,
    }
}

pub fn review(o: &ReviewOpts) -> Result<(Value, i32)> {
    let t0 = Instant::now();
    let bud = budget(o.top, o.max_images, o.max_bytes)?;
    let out_resolved = check_out(&o.out, &[&o.input])?;
    let src = Source { input: o.input.clone(), media: o.media.clone(), index: o.index.clone() };
    let decl = match precheck(&src)? {
        Ok(d) => d,
        Err(e) => return Ok(e),
    };
    {
        let r = index::resolve(&o.input, o.media.as_deref())?;
        let ip = o.index.clone().unwrap_or(r.default_index.clone());
        check_index_paths(&out_resolved, &[("review", ip.as_path())])?;
    }
    let rec = match load(&src, decl)? {
        Ok(r) => r,
        Err((rep, code)) => return Ok((rep, code)),
    };
    let ix = &rec.ix;
    let mut findings: Vec<Value> = vec![];
    let slack = 2usize;
    // Cheap ranking first, so that the work per finding is spent on at most MAX_FINDINGS of them.
    let mut cands: Vec<(&Alert, &str, &str)> = ix
        .alerts
        .iter()
        .filter(|a| a.alert)
        .map(|a| {
            let (sev, domain) = match a.class.as_str() {
                _ if a.status != "candidate" && !is_gap(a) => ("low", "motion"),
                "timing_gap" => ("medium", "recording"),
                c if REGION_CLASSES.contains(&c) && a.scope == "region" => ("high", "motion"),
                "position_jump" | "scale_jump" | "cut" | "flash" | "layer_lag" => ("medium", "motion"),
                _ => ("low", "motion"),
            };
            (a, sev, domain)
        })
        .collect();
    cands.sort_by_key(|(a, sev, dom)| (sev_rank(sev), (*dom == "recording") as u8, a.first, a.id));
    let alerts_total = cands.len();
    cands.truncate(MAX_FINDINGS);
    for (a, sev, domain) in cands {
        let region = a.region.clone();
        let (kb, ke) = (a.first.saturating_sub(slack), (a.end + slack).min(ix.frames()));
        let anchor_runs: Vec<&Unit> = rec
            .units
            .iter()
            .filter(|u| u.kind == "run" && u.at.is_some_and(|s| s[1] <= ix.pts_s(a.first) + 1e-9) && u.end.is_none_or(|e| e[2] + 1e-9 >= ix.pts_s(a.first)))
            .collect();
        let target = region.as_ref().and_then(|r| ix.regions.iter().find(|g| &g.id == r)).and_then(|g| g.target.clone());
        let cand: Vec<&&Unit> = anchor_runs.iter().filter(|u| target.is_none() || u.target == target).collect();
        let unit = (cand.len() == 1).then(|| cand[0]);
        let mut basis: Vec<String> = vec![];
        let mut conf = if a.status == "candidate" { "medium" } else { "low" };
        let mut corr = Value::Null;
        if let Some(rg) = &region {
            if let Some((tr, _)) = traj(ix, rg, kb.saturating_sub(2), ke + 2) {
                if a.class == "position_jump" {
                    let c = continuity(&tr, region_size(ix, rg), a.first.saturating_sub(1), a.end + 1);
                    corr = cont_json(&c);
                    if c.status == "discontinuous" {
                        conf = "high";
                        basis.push("the region's own path shows a displacement beyond its neighbours' motion".into());
                    }
                } else if ["disappearance", "transient_gap", "content_change"].contains(&a.class.as_str()) {
                    let hidden = tr.iter().filter(|p| p.pos >= a.first && p.pos < a.end && !p.vis).count();
                    corr = json!({"not_visible_frames": hidden});
                    if hidden > 0 {
                        conf = "high";
                        basis.push("the region is not visible on these frames".into());
                    }
                }
            }
        }
        let mut caveats: Vec<String> = vec![];
        if let Some(g) = rec.gaps.near(a.first, a.end, 2).filter(|_| !is_gap(a)) {
            caveats.push(format!("{g} lies at the interval: a capture fault is an alternative explanation"));
            conf = "low";
        }
        if !track_complete(ix, a.end) {
            caveats.push("the region event list is partial here".into());
            conf = "low";
        }
        if let Some(u) = unit {
            if u.at.is_some_and(|s| (s[2] - s[1]) / 2.0 > POOR_FRAMES * ix.median_interval_s()) {
                caveats.push("the animation's placement bound is wide".into());
                conf = "low";
            }
        }
        let (t_a, t_b) = (ix.pts_s(a.first), ix.pts_s(a.end - 1) + interval(ix, a.end - 1));
        let expected = match unit {
            Some(u) => match u.dur_decl {
                Some(d) => format!(
                    "`{}` run of {} declared {d} s: continuous motion of `{}`",
                    u.name,
                    u.id.as_ref().map_or("?".into(), |v| v.to_string()),
                    region.as_deref().unwrap_or("the picture")
                ),
                None => format!("`{}`: continuous motion of `{}` (no duration declared)", u.name, region.as_deref().unwrap_or("the picture")),
            },
            None => "no expectation declared for this interval: continuous, visible motion is assumed".into(),
        };
        let observed = format!(
            "{} of {} over frames [{}, {}) ({:.3}..{:.3} s): {}",
            a.class,
            region.as_deref().unwrap_or("the whole picture"),
            a.first,
            a.end,
            t_a,
            t_b,
            a.note.clone().unwrap_or_else(|| "no detail".into())
        );
        let alt: Vec<&str> = match a.class.as_str() {
            "timing_gap" => vec!["frames the recorder dropped", "a pause of the clock", "a deliberate hold"],
            "position_jump" | "scale_jump" => vec!["an intended snap or cut", "a capture gap between these frames", "a tracker error"],
            _ => vec!["an intended disappearance", "occlusion by another layer", "a capture fault"],
        };
        findings.push(json!({
            "severity": sev, "domain": domain, "class": a.class, "status": a.status, "scope": a.scope, "region": region,
            "animation": unit.map(|u| u.name.clone()),
            "unit": unit.map(|u| u.key()),
            "animation_candidates": if unit.is_none() { cand.iter().map(|u| u.key()).collect::<Vec<_>>() } else { vec![] },
            "interval": {"frames": [a.first, a.end], "pts_s": [r6(t_a), r6(t_b)], "relative_to_unit_s": unit.and_then(|u| u.at).map(|s| json!([r6(t_a - s[0]), r6(t_b - s[0])]))},
            "object": region,
            "expected": expected, "observed": observed,
            "confidence": {"level": conf, "basis": basis, "caveats": caveats},
            "uncertainty": {"time_s": r6(interval(ix, a.first)), "note": "one frame interval; the placement bound of the unit adds to it"},
            "corroboration": corr,
            "alternatives": alt,
            "alert": a.id,
            "evidence": Value::Null,
        }));
    }
    for h in ix.holds.iter().filter(|h| h.cause == "app_stall" || h.cause == "recorder_gap") {
        let (t_a, t_b) = (ix.pts_s(h.first), ix.pts_s(h.end - 1) + interval(ix, h.end - 1));
        findings.push(json!({
            "severity": if h.cause == "app_stall" { "high" } else { "medium" }, "domain": if h.cause == "app_stall" { "motion" } else { "recording" },
            "class": "hold", "status": "attributed", "scope": "global", "region": null, "animation": null, "unit": null, "animation_candidates": [],
            "interval": {"frames": [h.first, h.end], "pts_s": [r6(t_a), r6(t_b)], "relative_to_unit_s": null}, "object": null,
            "expected": "frames that change while motion is intended", "observed": format!("{} frames repeat; the cadence attributes them to `{}`", h.end - h.first, h.cause),
            "confidence": {"level": "medium", "basis": ["the cadence stage's telemetry attribution"], "caveats": []},
            "uncertainty": {"time_s": r6(interval(ix, h.first)), "note": "one frame interval"}, "corroboration": null,
            "alternatives": ["a deliberate hold"], "alert": null, "evidence": Value::Null,
        }));
    }
    findings.sort_by(|a, b| {
        let k = |f: &Value| {
            (
                sev_rank(f["severity"].as_str().unwrap_or("")),
                (f["domain"] == "recording") as u8,
                conf_rank(f["confidence"]["level"].as_str().unwrap_or("")),
                f["interval"]["frames"][0].as_u64().unwrap_or(0),
            )
        };
        k(a).cmp(&k(b))
    });
    let total = alerts_total + ix.holds.iter().filter(|h| h.cause == "app_stall" || h.cause == "recorder_gap").count();
    findings.truncate(MAX_FINDINGS);
    for (i, f) in findings.iter_mut().enumerate() {
        f["rank"] = json!(i + 1);
        f["id"] = json!(format!("F{}", i + 1));
    }
    // Planned strips for every listed finding (no pixels).
    for f in findings.iter_mut() {
        let (a, b) = (f["interval"]["frames"][0].as_u64().unwrap_or(0) as usize, f["interval"]["frames"][1].as_u64().unwrap_or(0) as usize);
        let (f0, f1) = (a.saturating_sub(2), (b + 1).min(ix.frames()));
        f["evidence"] = json!({"status": "not_requested", "planned_frames": (f0..f1).map(|k| json!({"pos": k, "pts_s": r6(ix.pts_s(k)), "role": if k < a { "before" } else if k < b { "during" } else { "after" }})).collect::<Vec<_>>()});
    }
    let coverage = coverage_of(&rec);
    let mut missing: Vec<Value> = vec![];
    if o.out.is_none() {
        missing.push(json!({"capability": "evidence.images", "because": "no --out: frame strips list the real positions and times, no pixels were written"}));
    }
    if rec.ix.trace.is_none() {
        missing.push(json!({"capability": "units", "because": "the input has no trace: no action or animation can be placed, so findings carry no animation"}));
    }
    if coverage["catalog"] == "absent" {
        missing.push(json!({"capability": "coverage.never_triggered", "because": "no animation catalog is declared"}));
    }
    if !ix.trace.as_ref().is_some_and(|t| t.alignment == "aligned") {
        missing.push(json!({"capability": "alignment", "because": "engine time is not placed on the media (needs two consistent anchors)"}));
    }
    let mut evidence_state = json!({"requested": o.out.is_some(), "findings_with_images": 0, "images": 0, "bytes": 0, "omitted": [], "limits": {"top": bud.top, "max_images": bud.images, "max_bytes": bud.bytes}});
    let report = {
        let mut h = contract_head("motion review", REVIEW_SCHEMA);
        h["input"] = json!({"kind": ix.source.kind, "media_name": ix.source.media_name});
        h
    };
    let finish = |report: &mut Value, findings: Vec<Value>, evidence_state: Value| {
        report["recording"] = facts(&rec);
        report["coverage"] = coverage.clone();
        report["units"] = json!({"total": rec.units_total, "listed": rec.units.len(), "list": rec.units.iter().map(unit_json).collect::<Vec<_>>()});
        let counts = |s: &str| findings.iter().filter(|f| f["severity"] == s).count();
        report["summary"] = json!({"findings_total": total, "findings_listed": findings.len(), "high": counts("high"), "medium": counts("medium"), "low": counts("low"),
            "status": if total == 0 { "no_findings_in_analysed_frames" } else { "findings" },
            "note": "no finding is not a clean bill: coverage, capture gaps and the detectors' limits apply"});
        report["findings"] = Value::Array(findings);
        let mut warnings: Vec<Value> = vec![];
        if rec.units_total > rec.units.len() {
            warnings.push(json!({"code": "units_not_listed", "effect": "none", "message": format!("only the first {MAX_UNITS} of {} units are listed and used to name animations", rec.units_total)}));
        }
        if total > MAX_FINDINGS {
            warnings.push(json!({"code": "findings_not_listed", "effect": "none", "message": format!("{total} findings were found; the {MAX_FINDINGS} most serious are listed")}));
        }
        report["warnings"] = Value::Array(warnings);
        report["evidence"] = evidence_state;
        report["missing_capabilities"] = Value::Array(missing.clone());
        report["limitations"] = json!([
            "findings are measurements of the earlier stages, not verdicts: no event says whether something was intended",
            "an event list the tracker cut, or frames it did not analyse, are recorded in `recording.coverage` and never read as nothing found",
            "engine times are placed on the media only through two or more consistent anchors",
            "model tokens are not measured here"
        ]);
        report["tokens"] = json!({"measured": false});
    };
    if let Some(out) = &o.out {
        let n_ev = findings.len().min(bud.top);
        let res = super::rm03::publish_new_as(out, "retina-review", "evidence", |stage| {
            std::fs::create_dir_all(stage.join("evidence"))?;
            let (mut imgs, mut bytes, mut with) = (0u64, 0u64, 0u64);
            let mut omitted = vec![];
            for (i, f) in findings.iter_mut().enumerate() {
                if i >= n_ev {
                    if omitted.len() < MAX_OMISSIONS_LISTED {
                        omitted.push(json!({"finding": f["id"], "why": "beyond --top: no evidence requested"}));
                    }
                    continue;
                }
                let (img_left, bytes_left) = (bud.images as u64 - imgs.min(bud.images as u64), bud.bytes - bytes.min(bud.bytes));
                let left = (n_ev - i) as u64;
                let (alloc_i, alloc_b) = (img_left.div_ceil(left) as usize, bytes_left / left);
                if alloc_i == 0 || alloc_b == 0 {
                    let why = if bud.images == 0 {
                        "the image budget is 0"
                    } else if alloc_i == 0 {
                        "the aggregate image budget is used up"
                    } else {
                        "the aggregate byte budget is used up"
                    };
                    omitted.push(json!({"finding": f["id"], "why": why}));
                    continue;
                }
                let fr = (f["interval"]["frames"][0].as_u64().unwrap() as usize, f["interval"]["frames"][1].as_u64().unwrap() as usize);
                let id = f["id"].as_str().unwrap().to_string();
                let region = f["region"].as_str().map(|s| s.to_string());
                let e = evidence(&rec, fr, region.as_deref(), alloc_i, alloc_b, &stage.join("evidence").join(&id), &format!("evidence/{id}"));
                if e["status"] == "written" {
                    with += 1;
                    imgs += e["output"]["images"].as_u64().unwrap_or(0);
                    bytes += e["output"]["bytes"].as_u64().unwrap_or(0);
                } else {
                    omitted.push(json!({"finding": id, "why": e["why"].clone()}));
                }
                f["evidence"] = e;
            }
            evidence_state = json!({"requested": true, "dir": ".", "findings_with_images": with, "images": imgs, "bytes": bytes, "omitted": omitted,
                                    "limits": {"top": bud.top, "max_images": bud.images, "max_bytes": bud.bytes},
                                    "budget": {"images_left": bud.images as u64 - imgs.min(bud.images as u64), "bytes_left": bud.bytes - bytes.min(bud.bytes), "note": "one budget for every finding"}});
            let mut r = report.clone();
            finish(&mut r, findings.clone(), evidence_state.clone());
            r["output"] = json!({"review": "review.json", "evidence": "evidence/"});
            write_text(&stage.join("review.json"), &r)?;
            Ok(json!(null))
        });
        res?;
    }
    let mut r = report;
    finish(&mut r, findings, evidence_state);
    if o.out.is_some() {
        r["output"] = json!({"review": "review.json", "evidence": "evidence/"});
    }
    r["cost"] = json!({"seconds": r6(t0.elapsed().as_secs_f64()), "index_bytes": rec.index_bytes});
    Ok((r, 0))
}

fn unit_json(u: &Unit) -> Value {
    json!({"unit": u.key(), "kind": u.kind, "name": u.name, "occurrence": u.occ, "id": u.id, "target": u.target, "status": u.status,
           "placement": u.at.map(|a| json!({"media_s": r6(a[0]), "bounds_s": [r6(a[1]), r6(a[2])]})), "end": u.end.map(|a| json!({"media_s": r6(a[0]), "bounds_s": [r6(a[1]), r6(a[2])]})), "why_unplaced": u.why,
           "declared_dur_s": u.dur_decl})
}

// ---------------------------------------------------------------- compare

fn parse_rel(s: &str) -> Result<(f64, f64)> {
    let err = || usage(format!("--relative-ms `{}`: give A..B, milliseconds relative to the action", super::quote(s)));
    let (a, b) = s.split_once("..").ok_or_else(err)?;
    let (a, b): (f64, f64) = (a.trim().parse().map_err(|_| err())?, b.trim().parse().map_err(|_| err())?);
    if !a.is_finite() || !b.is_finite() || b < a {
        return Err(err());
    }
    Ok((a / 1000.0, b / 1000.0))
}

/// Alerts of each recording (region or whole-picture, every non-gap alert: the same filter `anoms` applies inside a
/// window) that no unit window covers: the comparison never looked at them.
fn outside_windows(recs: &[(&Rec, &Vec<(usize, usize)>)]) -> Value {
    let mut total = 0u64;
    let mut sides = json!({});
    for (name, (r, wins)) in ["before", "after"].iter().zip(recs) {
        let mut n = 0u64;
        let mut cand = 0u64;
        let mut examples = vec![];
        for al in r.ix.alerts.iter().filter(|a| a.alert && !is_gap(a)) {
            if wins.iter().any(|&(kb, ke)| al.first < ke && al.end > kb) {
                continue;
            }
            n += 1;
            cand += (al.status == "candidate") as u64;
            if examples.len() < 5 {
                examples.push(
                    json!({"class": al.class, "region": al.region, "status": al.status, "frames": [al.first, al.end], "pts_s": r6(r.ix.pts_s(al.first))}),
                );
            }
        }
        total += n;
        sides[*name] = json!({"events": n, "candidates": cand, "examples": examples});
    }
    sides["total"] = json!(total);
    sides
}

pub fn compare(o: &CompareOpts) -> Result<(Value, i32)> {
    let t0 = Instant::now();
    let bud = budget(o.top, o.max_images, o.max_bytes)?;
    let rel = match &o.relative_ms {
        Some(s) => parse_rel(s)?,
        None => ACTION_WINDOW,
    };
    let out_resolved = check_out(&o.out, &[&o.before, &o.after])?;
    let (sb, sa) = (
        Source { input: o.before.clone(), media: o.before_media.clone(), index: o.before_index.clone() },
        Source { input: o.after.clone(), media: o.after_media.clone(), index: o.after_index.clone() },
    );
    let mut decls = vec![];
    for (which, src) in [("before", &sb), ("after", &sa)] {
        match precheck(src).map_err(|e| e.context(format!("the {which} recording")))? {
            Ok(d) => decls.push(d),
            Err((mut rep, c)) => {
                rep["which"] = json!(which);
                return Ok((rep, c));
            }
        }
    }
    let src_b = index::resolve(&o.before, o.before_media.as_deref())?;
    let src_a = index::resolve(&o.after, o.after_media.as_deref())?;
    let (ib, ia) = (o.before_index.clone().unwrap_or(src_b.default_index.clone()), o.after_index.clone().unwrap_or(src_a.default_index.clone()));
    check_index_paths(&out_resolved, &[("before", ib.as_path()), ("after", ia.as_path())])?;
    let load1 = |s: &Source, d: Value, tag: &str| -> Result<std::result::Result<Rec, (Value, i32)>> {
        load(s, d).map_err(|e| e.context(format!("the {tag} recording")))
    };
    let da = decls.pop().unwrap();
    let db = decls.pop().unwrap();
    let b = match load1(&sb, db, "before")? {
        Ok(r) => r,
        Err((mut rep, c)) => {
            rep["which"] = json!("before");
            return Ok((rep, c));
        }
    };
    let a = match load1(&sa, da, "after")? {
        Ok(r) => r,
        Err((mut rep, c)) => {
            rep["which"] = json!("after");
            return Ok((rep, c));
        }
    };
    let diffs = differences(&b, &a);
    let blocking: Vec<String> = diffs.iter().filter(|d| d["effect"] == "blocks_comparison").map(|d| d["field"].as_str().unwrap_or("").to_string()).collect();
    let initial = initial_state(&b, &a);
    let mut pairs_in = match_units(&b, &a);
    pairs_in.sort_by(|x, y| (x.kind.as_str(), x.name.as_str(), x.occ).cmp(&(y.kind.as_str(), y.name.as_str(), y.occ)));
    let mut pairs: Vec<Value> = vec![];
    let mut targets: Vec<(String, EvTarget)> = vec![];
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let (mut wins_b, mut wins_a): (Vec<(usize, usize)>, Vec<(usize, usize)>) = (vec![], vec![]);
    let mut item_counts: BTreeMap<String, usize> = BTreeMap::new();
    for p in &pairs_in {
        let (res, mut head) = compare_pair(&b, &a, p, rel, &blocking);
        *counts.entry(res.outcome.clone()).or_default() += 1;
        if let Some([fb, fa]) = res.frames {
            wins_b.push(fb);
            wins_a.push(fa);
        }
        for it in &res.items {
            *item_counts.entry(it["outcome"].as_str().unwrap_or("").to_string()).or_default() += 1;
        }
        head["window"] = res.window.clone();
        head["elapsed"] = res.elapsed.clone();
        head["trajectories"] = Value::Array(res.trajectories.clone());
        head["items"] = Value::Array(res.items.clone());
        for t in &res.ev {
            targets.push((head["unit"].as_str().unwrap_or("").to_string(), t.clone()));
        }
        pairs.push(head);
    }
    let c = |k: &str| counts.get(k).copied().unwrap_or(0);
    let total = pairs.len();
    let compared = total - c("incomparable");
    let mut warnings: Vec<Value> = vec![];
    if total == 0 {
        warnings.push(json!({"code": "no_units", "effect": "none", "message": "neither recording has an action or an animation run to align: there is nothing to compare"}));
    }
    if b.units_total > b.units.len() || a.units_total > a.units.len() {
        warnings.push(json!({"code": "units_not_compared", "effect": "withholds_success",
            "message": format!("only the first {MAX_UNITS} units of each recording are compared ({} before, {} after in all): the rest were not examined", b.units_total, a.units_total)}));
    }
    if !b.trace_complete || !a.trace_complete {
        warnings.push(json!({"code": "trace_truncated", "effect": "withholds_success", "message": "the index holds fewer trace rows than the trace has: some units were not examined"}));
    }
    if blocking.is_empty() {
        let outside = outside_windows(&[(&b, &wins_b), (&a, &wins_a)]);
        if outside["total"].as_u64().unwrap_or(0) > 0 {
            warnings.push(json!({"code": "events_outside_windows", "effect": "withholds_success",
                "message": "events (region or whole-picture) lie outside every unit window of a recording: this comparison did not examine them (run `motion review` on that recording)", "events": outside}));
        }
    }
    let withheld = warnings.iter().any(|w| w["effect"] == "withholds_success");
    let (overall, exit) = if c("new_regression") > 0 {
        ("regression", EXIT_REGRESSION)
    } else if c("insufficient_evidence") > 0 || (c("incomparable") > 0 && compared > 0) {
        ("insufficient_evidence", EXIT_INSUFFICIENT)
    } else if total == 0 || c("incomparable") == total {
        ("incomparable", EXIT_INCOMPARABLE)
    } else if withheld {
        ("insufficient_evidence", EXIT_INSUFFICIENT)
    } else if c("fixed") > 0 {
        ("fixed", EXIT_OK)
    } else {
        ("unchanged", EXIT_OK)
    };
    if pairs.len() > MAX_UNITS * 2 {
        pairs.truncate(MAX_UNITS * 2);
    }
    let mut report = contract_head("motion compare", COMPARE_SCHEMA);
    report["outcome"] = json!(overall);
    report["exit_status"] = json!(exit);
    report["outcome_basis"] = json!({
        "precedence": ["regression", "insufficient_evidence", "incomparable", "fixed", "unchanged"],
        "rule": "regression if any pair has a new regression; else insufficient_evidence if any pair is insufficient, if some pairs are incomparable while others were compared, or if a warning withholds success (part of a recording was not examined); else incomparable if no pair could be compared; else fixed if any pair is fixed; else unchanged",
        "withheld_by_warning": withheld,
        "pairs": {"total": total, "new_regression": c("new_regression"), "insufficient_evidence": c("insufficient_evidence"), "incomparable": c("incomparable"), "fixed": c("fixed"), "unchanged": c("unchanged")},
        "items": item_counts,
    });
    report["recordings"] = json!({"before": facts(&b), "after": facts(&a)});
    report["differences"] = Value::Array(diffs);
    report["initial_state"] = Value::Array(initial);
    report["coverage"] = json!({"before": coverage_of(&b), "after": coverage_of(&a)});
    report["pairs"] = Value::Array(pairs);
    report["warnings"] = Value::Array(warnings);
    let mut missing: Vec<Value> = vec![];
    if o.out.is_none() {
        missing.push(json!({"capability": "evidence.images", "because": "no --out: items list the real frame positions and times, no pixels were written"}));
    }
    if b.ix.trace.is_none() || a.ix.trace.is_none() {
        missing.push(json!({"capability": "units", "because": "a recording has no trace: its actions and animation runs cannot be aligned"}));
    }
    report["missing_capabilities"] = Value::Array(missing);
    report["limitations"] = json!([
        "an elapsed-time or path difference alone is reported, never read as a fix or a regression",
        "`fixed` and `new_regression` need the region's own path to agree with the event (position_jump, disappearance, transient_gap, content_change, reappearance); other classes are insufficient_evidence",
        "centres only: a region whose size changes but whose centre does not is not seen by the path check",
        "units beyond the first 500 per recording are not compared; items beyond 64 per pair are not listed",
        "model tokens are not measured here",
    ]);
    report["tokens"] = json!({"measured": false});
    // Evidence.
    let mut evid = json!({"requested": o.out.is_some(), "limits": {"top": bud.top, "max_images": bud.images, "max_bytes": bud.bytes}});
    if let Some(out) = &o.out {
        // The items worth looking at, most serious first.
        let order = |s: &str| match s {
            "new_regression" => 0,
            "insufficient_evidence" => 1,
            "fixed" => 2,
            _ => 3,
        };
        let mut sel: Vec<&(String, EvTarget)> = targets.iter().filter(|(_, t)| t.outcome != "unchanged" && (t.before.is_some() || t.after.is_some())).collect();
        sel.sort_by_key(|(_, t)| order(&t.outcome));
        let beyond: Vec<(String, String)> = sel.iter().skip(bud.top).map(|(u, t)| (u.clone(), t.id.clone())).collect();
        sel.truncate(bud.top);
        let slots: Vec<(&String, &EvTarget, &str)> = sel
            .iter()
            .flat_map(|(u, t)| [("before", t.before), ("after", t.after)].into_iter().filter(|(_, f)| f.is_some()).map(move |(side, _)| (u, t, side)))
            .collect();
        let mut written: BTreeMap<String, Value> = BTreeMap::new();
        let mut omitted = vec![];
        for (u, id) in beyond.iter().take(MAX_OMISSIONS_LISTED) {
            omitted.push(json!({"item": id, "unit": u, "why": "beyond --top: no evidence requested"}));
        }
        let (mut imgs, mut bytes) = (0u64, 0u64);
        super::rm03::publish_new_as(out, "retina-compare", "evidence", |stage| {
            std::fs::create_dir_all(stage.join("evidence"))?;
            for (n, (unit, t, side)) in slots.iter().enumerate() {
                let (img_left, bytes_left) = (bud.images as u64 - imgs.min(bud.images as u64), bud.bytes - bytes.min(bud.bytes));
                let left = (slots.len() - n) as u64;
                let (alloc_i, alloc_b) = (img_left.div_ceil(left) as usize, bytes_left / left);
                let sides = written.entry(format!("{unit}|{}", t.id)).or_insert_with(|| json!({}));
                if alloc_i == 0 || alloc_b == 0 {
                    let why = if bud.images == 0 {
                        "the image budget is 0"
                    } else if alloc_i == 0 {
                        "the aggregate image budget is used up"
                    } else {
                        "the aggregate byte budget is used up"
                    };
                    omitted.push(json!({"item": t.id, "unit": unit, "side": side, "why": why}));
                    continue;
                }
                let name = format!("{}-{}", unit.replace([':', '#'], "_"), t.id.rsplit('.').next().unwrap_or("1"));
                let (rec, fr) = if *side == "before" { (&b, t.before) } else { (&a, t.after) };
                let rel_dir = format!("evidence/{name}/{side}");
                let e = evidence(rec, fr.unwrap(), t.region.as_deref(), alloc_i, alloc_b, &stage.join(&rel_dir), &rel_dir);
                if e["status"] == "written" {
                    imgs += e["output"]["images"].as_u64().unwrap_or(0);
                    bytes += e["output"]["bytes"].as_u64().unwrap_or(0);
                } else {
                    omitted.push(json!({"item": t.id, "unit": unit, "side": side, "why": e["why"].clone()}));
                }
                sides[*side] = e;
            }
            written.retain(|_, v| v.as_object().is_some_and(|m| !m.is_empty()));
            for (i, pr) in report["pairs"].as_array_mut().unwrap().iter_mut().enumerate() {
                let _ = i;
                let unit = pr["unit"].as_str().unwrap_or("").to_string();
                if let Some(items) = pr["items"].as_array_mut() {
                    for it in items {
                        if let Some(e) = written.get(&format!("{unit}|{}", it["id"].as_str().unwrap_or(""))) {
                            it["evidence"] = e.clone();
                        }
                    }
                }
            }
            evid["findings_with_images"] = json!(written.len());
            evid["budget"] = json!({"images_left": bud.images as u64 - imgs.min(bud.images as u64), "bytes_left": bud.bytes - bytes.min(bud.bytes), "note": "one budget for every image of the run, both recordings included"});
            evid["images"] = json!(imgs);
            evid["bytes"] = json!(bytes);
            evid["omitted"] = json!(omitted);
            evid["dir"] = json!(".");
            let mut r = report.clone();
            r["evidence"] = evid.clone();
            r["output"] = json!({"compare": "compare.json", "evidence": "evidence/"});
            write_text(&stage.join("compare.json"), &r)?;
            Ok(json!(null))
        })?;
        report["output"] = json!({"compare": "compare.json", "evidence": "evidence/"});
    }
    report["evidence"] = evid;
    report["cost"] = json!({"seconds": r6(t0.elapsed().as_secs_f64()), "index_bytes": {"before": b.index_bytes, "after": a.index_bytes}});
    Ok((report, exit))
}

// ---------------------------------------------------------------- contract

/// `retina motion contract`: what a consumer needs to know before it runs anything.
pub fn contract() -> Value {
    let mut r = contract_head("motion contract", CONTRACT_SCHEMA);
    r["schemas"] = json!({"review": REVIEW_SCHEMA, "compare": COMPARE_SCHEMA, "contract": CONTRACT_SCHEMA, "index": index::FORMAT, "evidence": "retina motion query report_version 1"});
    r["commands"] = json!({
        "review": "retina motion review SESSION [--out DIR] [--top N] [--max-images N] [--max-bytes B] --json",
        "compare": "retina motion compare BEFORE AFTER [--out DIR] [--relative-ms A..B] [--top N] [--max-images N] [--max-bytes B] --json",
        "contract": "retina motion contract --json",
    });
    r["exit_status"] = json!({
        "0": {"commands": ["review", "compare", "contract"], "meaning": "success: for compare, fixed or unchanged in every compared pair"},
        "1": {"meaning": "operational error: an input could not be read or decoded, a source changed while it was read, an output could not be written"},
        "2": {"meaning": "bad arguments, including an existing --out"},
        "3": {"meaning": "an input session is invalid (`which` names the side for compare)"},
        "10": {"commands": ["compare"], "meaning": "a confirmed regression in at least one pair"},
        "11": {"commands": ["compare"], "meaning": "insufficient evidence: a pair could not be settled, or some pairs were incomparable while others were compared; no confirmed regression"},
        "12": {"commands": ["compare"], "meaning": "incomparable: no pair could be compared; no confirmed regression"},
    });
    r["precedence"] = json!(["operational error (1, 2, 3)", "regression (10)", "insufficient_evidence (11)", "incomparable (12)", "fixed or unchanged (0)"]);
    r["outcomes"] = json!({
        "pair": ["fixed", "unchanged", "new_regression", "insufficient_evidence", "incomparable"],
        "overall": ["regression", "insufficient_evidence", "incomparable", "fixed", "unchanged"],
        "severity": ["high", "medium", "low"], "confidence": ["high", "medium", "low"],
    });
    r["reasons"] = json!({
        "pair": {
            "recording_differs": "the recordings differ in size, viewport, scale, capture mode or source: incomparable",
            "repeat_count_differs": "the recordings hold a different number of instances of the action or animation: not matched by guessing; incomparable",
            "run_id_differs": "the typed run ids differ (1 and \"1\" are different runs): incomparable",
            "target_differs": "the runs animate different targets: incomparable",
            "unit_missing_in_after": "only the before trace has the unit: a missing event is not a fix; insufficient_evidence",
            "unit_missing_in_before": "only the after trace has the unit: there is no baseline; insufficient_evidence",
            "unit_unplaced": "a unit is not placed on the media timeline (no usable anchors); insufficient_evidence",
            "units_not_compared": "the instance lies beyond the units kept per recording and was not examined; insufficient_evidence",
            "trace_truncated": "the index holds fewer trace rows than the trace has, so instances are not matched by position; insufficient_evidence",
            "window_not_recorded": "a recording does not cover the unit's window",
            "alert_lists_incomplete": "a recording's region events are partial or not run for the window",
            "alignment_poor": "a recording's placement bound exceeds 2 median frame intervals",
            "too_many_events": "more region events in a window than are compared",
            "window_limited": "the window was not fully observed (no other reason was recorded)",
        },
        "item": {
            "capture_gap_overlaps": "a capture gap overlaps the event: a recorder fault cannot be told from the app",
            "capture_gap": "a capture gap lies near the interval on the side that must be clean",
            "undetermined": "the event is not a candidate: the pixels cannot decide",
            "no_independent_check": "the class, or a whole-picture event, has no independent check of a region's path",
            "not_corroborated": "the region's own path does not show the defect on the side that has the event",
            "after_not_clean": "the after path is not clean over the interval",
            "before_not_clean": "the before path is not clean over the interval",
            "observations_incomplete": "a region's observations stop before the window's end",
            "region_not_tracked": "the region is not tracked in a recording",
            "region_not_visible": "the region is not visible for the whole interval on the side that must be clean",
        },
        "note": "every pair-level reason also blocks a fixed or new_regression item inside that pair: such an item is insufficient_evidence with the same reason",
    });
    r["statuses"] = json!({
        "elapsed": ["within_uncertainty", "slower", "faster", "unknown", "inconsistent"],
        "geometry": ["same", "differs", "unknown", "incomparable"],
        "continuity_comparison": ["same", "differs", "unknown"],
        "continuity": ["continuous", "discontinuous", "unknown"],
        "initial_state": ["same", "differs", "missing_in_after", "missing_in_before"],
        "difference_effect": ["blocks_comparison", "limits_claims", "info"],
        "evidence": ["written", "error", "none", "not_requested"],
        "coverage": ["complete", "unknown"],
        "warning_effect": ["none", "withholds_success"],
    });
    r["warnings"] = json!({
        "no_units": {"effect": "none", "meaning": "neither recording has a unit: nothing to compare (outcome incomparable)"},
        "units_not_compared": {"effect": "withholds_success", "meaning": "units beyond the cap were not examined"},
        "units_not_listed": {"effect": "none", "meaning": "review: units beyond the cap are not listed and do not name animations"},
        "findings_not_listed": {"effect": "none", "meaning": "review: more findings than the 200 listed"},
        "trace_truncated": {"effect": "withholds_success", "meaning": "the index holds fewer trace rows than the trace has"},
        "events_outside_windows": {"effect": "withholds_success", "meaning": "events, region or whole-picture, lie outside every unit window: this comparison did not examine them; capture gaps are judged by their own rules"},
        "rule": "a warning whose effect is withholds_success turns a would-be success (exit 0) into insufficient_evidence (11); it never lowers a regression (10)",
    });
    r["capabilities"] = json!({
        "review": {"version": 1, "needs": ["a motion/0.1 session or a video"], "degrades": "without a trace there are no units; without --out there are no images"},
        "compare": {"version": 1, "needs": ["two sessions with a trace and two or more consistent anchors each, for units to be placed"], "degrades": "units that cannot be placed or matched are insufficient_evidence or incomparable, never fixed"},
        "evidence.images": {"version": 1, "needs": ["--out"], "limits": {"max_images": MAX_IMAGES, "max_bytes": MAX_BYTES, "top": MAX_TOP}},
        "coverage": {"version": 1, "needs": ["a declared animation catalog and a complete trace for never_triggered"]},
        "elapsed": {"version": 1}, "trajectory": {"version": 1, "classes_with_independent_check": ["position_jump", "disappearance", "transient_gap", "content_change", "reappearance"]},
    });
    r["thresholds"] = json!({"jump_px": JUMP_PX, "jump_share_of_region": JUMP_SHARE, "geometry_px": GEOM_PX, "geometry_share_of_region": GEOM_SHARE, "move_px": MOVE_PX,
        "poor_alignment_frames": POOR_FRAMES, "action_window_s": [ACTION_WINDOW.0, ACTION_WINDOW.1], "run_window_pad_s": [RUN_PAD.0, RUN_PAD.1]});
    r["limits"] = json!({"units_per_recording": MAX_UNITS, "items_per_pair": MAX_ITEMS_PER_PAIR, "findings_listed": MAX_FINDINGS, "evidence": {"default_top": DEFAULT_TOP, "default_images": DEFAULT_IMAGES, "default_bytes": DEFAULT_BYTES}});
    r["compatibility"] = json!({
        "unknown_fields": "ignore them: fields are added without a version change",
        "unknown_schema_version": "refuse: a different number after the slash may change or remove a field",
        "unknown_enum_values": "treat as insufficient_evidence (outcomes), low (severity, confidence)",
        "stale_index": "rebuilt automatically; a changed Retina version or algorithm is a rebuild, never a wrong answer",
        "null_and_absent": "null means measured and unknown, an absent field means the version does not have it",
    });
    r
}

// ---------------------------------------------------------------- text

fn s(v: &Value) -> String {
    match v {
        Value::String(x) => x.clone(),
        Value::Null => "-".into(),
        o => o.to_string(),
    }
}

pub fn review_text(r: &Value) -> String {
    let mut o = String::new();
    o.push_str(&format!("motion review ({})\n", r["schema"].as_str().unwrap_or("")));
    let m = &r["recording"]["media"];
    o.push_str(&format!(
        "recording: {} frames, {} x {}, {:.3} s, mode {}\n",
        s(&m["frames"]),
        s(&m["size"][0]),
        s(&m["size"][1]),
        m["elapsed_s"].as_f64().unwrap_or(0.0),
        s(&r["recording"]["mode"])
    ));
    for w in r["warnings"].as_array().into_iter().flatten() {
        o.push_str(&format!("warning {} [{}]: {}\n", s(&w["code"]), s(&w["effect"]), s(&w["message"])));
    }
    let c = &r["coverage"];
    o.push_str(&format!("coverage: catalog {}, seen {}, never triggered {}\n", s(&c["catalog"]), s(&c["seen"]), s(&c["never_triggered"])));
    o.push_str(&format!(
        "findings: {} (high {}, medium {}, low {})\n",
        s(&r["summary"]["findings_total"]),
        s(&r["summary"]["high"]),
        s(&r["summary"]["medium"]),
        s(&r["summary"]["low"])
    ));
    for f in r["findings"].as_array().into_iter().flatten().take(20) {
        o.push_str(&format!("  {} {} {} confidence {}: {}\n", s(&f["id"]), s(&f["severity"]), s(&f["class"]), s(&f["confidence"]["level"]), s(&f["observed"])));
    }
    for m in r["missing_capabilities"].as_array().into_iter().flatten() {
        o.push_str(&format!("missing: {} ({})\n", s(&m["capability"]), s(&m["because"])));
    }
    o
}

pub fn compare_text(r: &Value) -> String {
    let mut o = String::new();
    o.push_str(&format!("motion compare ({})\noutcome: {} (exit {})\n", r["schema"].as_str().unwrap_or(""), s(&r["outcome"]), s(&r["exit_status"])));
    for d in r["differences"].as_array().into_iter().flatten() {
        o.push_str(&format!("difference {} [{}]: {} -> {}\n", s(&d["field"]), s(&d["effect"]), s(&d["before"]), s(&d["after"])));
    }
    for w in r["warnings"].as_array().into_iter().flatten() {
        o.push_str(&format!("warning {} [{}]: {}\n", s(&w["code"]), s(&w["effect"]), s(&w["message"])));
    }
    for p in r["pairs"].as_array().into_iter().flatten() {
        o.push_str(&format!("  {}: {}", s(&p["unit"]), s(&p["outcome"])));
        if let Some(rs) = p["reasons"].as_array().filter(|x| !x.is_empty()) {
            o.push_str(&format!(" ({})", rs.iter().map(|x| s(&x["code"])).collect::<Vec<_>>().join(", ")));
        }
        o.push('\n');
        for it in p["items"].as_array().into_iter().flatten() {
            o.push_str(&format!("    {} {} of {}: {}", s(&it["id"]), s(&it["class"]), s(&it["region"]), s(&it["outcome"])));
            if let Some(rs) = it["reasons"].as_array().filter(|x| !x.is_empty()) {
                o.push_str(&format!(" ({})", rs.iter().map(|x| s(&x["code"])).collect::<Vec<_>>().join(", ")));
            }
            o.push('\n');
        }
    }
    o
}

pub fn contract_text(r: &Value) -> String {
    let mut o = format!("{} version {}\n", s(&r["schema"]), s(&r["contract"]["version"]));
    o.push_str("commands:\n");
    for (k, v) in r["commands"].as_object().into_iter().flatten() {
        o.push_str(&format!("  {k}: {}\n", s(v)));
    }
    o.push_str("exit status:\n");
    for (k, v) in r["exit_status"].as_object().into_iter().flatten() {
        o.push_str(&format!("  {k}: {}\n", s(&v["meaning"])));
    }
    o
}
