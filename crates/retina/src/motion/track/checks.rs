//! What `motion track` relates to a trace: engine time on the media timeline (RM-02's alignment,
//! from anchors only), the runs of a region's declared object that overlap each event, declared
//! runs checked against the pixels (motion, duration, progress curve, declared positions), and
//! the response of a released control.
//!
//! The pixels are measured first and independently ([`super`]); nothing here changes a track or
//! an event. Engine times are placed on the media only inside the anchors' span. A run that
//! cannot be placed is listed as such and makes every answer it could change uncertain. Lists are
//! bounded: exact totals with small, deterministic samples. Associations are a sweep over sorted
//! intervals, claims use prefix sums over the frames, and releases find the next press on the same
//! object by binary search, so no step is events x runs or gestures x gestures.

use super::{median, r3, r4, r6, PairRec, RegionState, St};
use crate::motion::align::{self, Alignment, Anchor, Fit};
use crate::motion::trace;
use serde_json::{json, Value};
use std::collections::{BTreeSet, BinaryHeap, HashMap};

/// Items listed in a sample (candidates, boundary runs, unplaced runs).
pub(super) const SAMPLE_LIST: usize = 16;
/// Items scanned at most to find a boundary sample.
const BOUNDARY_SCAN: usize = 256;
/// Rows listed (claims, releases, declared positions); all are counted.
pub(super) const MAX_ROWS: usize = super::MAX_ROWS;
/// A pair is still when the region moved under STILL_PX (on screen, or against the picture) and
/// its scale changed under STILL_LOG_SCALE; a control has settled when it stays still for
/// SETTLE_MIN_S.
pub(super) const STILL_PX: f64 = 0.3;
pub(super) const STILL_LOG_SCALE: f64 = 0.004;
pub(super) const SETTLE_MIN_S: f64 = 0.25;
pub(super) const RESPONSE_WINDOW_S: f64 = 5.0;
/// A press displaced a control when its position moved by DISPLACED_PX (plus 3 standard errors)
/// or its scale by DISPLACED_LOG_SCALE; a settled control is back at rest within the same
/// margins of its pre-press state.
pub(super) const DISPLACED_PX: f64 = 1.0;
pub(super) const DISPLACED_LOG_SCALE: f64 = 0.01;
/// A change after the release counts as moving away from rest past these margins (plus 3
/// standard errors), and as moving back past STILL_PX / STILL_LOG_SCALE (plus 3 standard
/// errors).
pub(super) const AWAY_PX: f64 = 1.0;
pub(super) const AWAY_LOG_SCALE: f64 = 0.01;
/// Declared positions: compared samples needed for a verdict, the absolute tolerance (media
/// pixels, before the measurement's own 3 standard errors), the displacement below which a path
/// has no direction, and the direction and length tolerances.
pub(super) const POSITION_MIN_SAMPLES: usize = 3;
pub(super) const POSITION_TOL_PX: f64 = 2.0;
pub(super) const PATH_MIN_PX: f64 = 4.0;
pub(super) const PATH_ANGLE_DEG: f64 = 30.0;
pub(super) const PATH_RATIO: f64 = 1.25;
/// Declared samples compared per run or region, at most (the first in time order).
pub(super) const POSITION_SAMPLES: usize = 4096;
/// A deviation of a single compared frame proves a disagreement only beyond this multiple of
/// its tolerance; two or more frames in a row beyond the tolerance always do.
pub(super) const DEVIATION_STRONG: f64 = 2.0;
/// A progress curve's tolerance: 3 standard errors of the measured progress plus this (timestamp
/// and box quantization).
pub(super) const CURVE_FLOOR: f64 = 0.02;

/// A named easing curve this version can compare: progress at time share `u` in [0, 1].
fn ease(name: &str) -> Option<fn(f64) -> f64> {
    let n: String = name.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    Some(match n.as_str() {
        "linear" => |u| u,
        "smoothstep" => |u| u * u * (3.0 - 2.0 * u),
        "easeinquad" => |u| u * u,
        "easeoutquad" => |u| 1.0 - (1.0 - u) * (1.0 - u),
        "easeinoutquad" => |u| if u < 0.5 { 2.0 * u * u } else { 1.0 - (-2.0 * u + 2.0).powi(2) / 2.0 },
        "easeincubic" => |u| u * u * u,
        "easeoutcubic" => |u| 1.0 - (1.0 - u).powi(3),
        "easeinoutcubic" => |u| if u < 0.5 { 4.0 * u * u * u } else { 1.0 - (-2.0 * u + 2.0).powi(3) / 2.0 },
        _ => return None,
    })
}

/// The curves a measured progress is compared with to find which, if any, it identifies.
const CURVES: [&str; 8] = ["linear", "smoothstep", "ease_in_quad", "ease_out_quad", "ease_in_out_quad", "ease_in_cubic", "ease_out_cubic", "ease_in_out_cubic"];

/// Whether a region moved over a pair: its own on-screen displacement, and, when the picture's
/// motion is measured, its displacement against the picture; still only when either is still
/// (a screen-fixed control under a moving camera, or a world-fixed one) and its scale is. `None`
/// when the pair is not measured.
pub(super) fn moving(p: &PairRec) -> Option<bool> {
    let d = p.d?;
    let own = d[0].hypot(d[1]);
    let rel = p.g.map(|g| (d[0] - g[0]).hypot(d[1] - g[1]));
    let pos = own.min(rel.unwrap_or(own));
    let scale = p.scale.map(|s| s.0.ln().abs()).unwrap_or(0.0);
    Some(pos > STILL_PX || scale > STILL_LOG_SCALE)
}

/// Where a control rests: still on the screen, still against the picture (it moves with a
/// camera or scroll), or both (the picture is still too).
#[derive(Clone, Copy, PartialEq)]
enum Frame {
    Screen,
    Picture,
    Both,
}

impl Frame {
    fn name(self) -> &'static str {
        match self {
            Frame::Screen => "screen",
            Frame::Picture => "picture",
            Frame::Both => "screen_and_picture",
        }
    }

    /// The frame of reference in which pair `p` is at rest (position and scale), if any.
    fn at_rest(p: &PairRec) -> Option<Frame> {
        let d = p.d?;
        if p.scale.is_some_and(|s| s.0.ln().abs() > STILL_LOG_SCALE) {
            return None;
        }
        let screen = d[0].hypot(d[1]) <= STILL_PX;
        let picture = p.g.is_some_and(|g| (d[0] - g[0]).hypot(d[1] - g[1]) <= STILL_PX);
        match (screen, picture) {
            (true, true) => Some(Frame::Both),
            (true, false) => Some(Frame::Screen),
            (false, true) => Some(Frame::Picture),
            _ => None,
        }
    }

    /// Whether pair `p` is still in this frame (position and scale); None when not measured.
    fn still(self, p: &PairRec) -> Option<bool> {
        let d = p.d?;
        let scale = p.scale.map(|s| s.0.ln().abs()).unwrap_or(0.0) <= STILL_LOG_SCALE;
        let screen = d[0].hypot(d[1]) <= STILL_PX;
        let picture = p.g.map(|g| (d[0] - g[0]).hypot(d[1] - g[1]) <= STILL_PX);
        Some(
            scale
                && match self {
                    Frame::Screen => screen,
                    Frame::Picture => picture?,
                    Frame::Both => screen || picture.unwrap_or(false),
                },
        )
    }

    /// The control's displacement in this frame over a chain.
    fn pos(self, c: &Chain) -> Option<([f64; 2], f64)> {
        match self {
            Frame::Screen | Frame::Both => c.pos,
            Frame::Picture => c.rel,
        }
    }
}

/// A run's identity: its animation, its run id as written (a number, a string, or none) and the
/// line that started it (or ended it, without a start).
fn run_key(tr: &trace::Trace, r: &trace::Run) -> Value {
    let run = match r.run {
        Some(trace::Ident::Int(i)) => json!(i as i64),
        Some(trace::Ident::Str(s)) => json!(tr.names.get(s)),
        None => Value::Null,
    };
    json!({"animation": tr.names.get(r.id), "run": run, "line": r.start.or(r.end).map(|s| s.line)})
}

/// A run's display name: `animation#1` for a numeric run id, `animation#"1"` for a string, and
/// `animation#?` without one; the animation is quoted when it holds `#`, `"` or `@`. Names that
/// would still repeat (a run id reused, or several runs without one) get `@line N`.
fn display_names(tr: &trace::Trace) -> Vec<String> {
    let base: Vec<String> = tr
        .runs
        .iter()
        .map(|r| {
            let id = tr.names.get(r.id);
            let id = if id.contains(['#', '"', '@']) { serde_json::to_string(id).unwrap_or_default() } else { id.to_string() };
            match r.run {
                Some(trace::Ident::Int(i)) => format!("{id}#{i}"),
                Some(trace::Ident::Str(s)) => format!("{id}#{}", serde_json::to_string(tr.names.get(s)).unwrap_or_default()),
                None => format!("{id}#?"),
            }
        })
        .collect();
    let mut count: HashMap<&str, usize> = HashMap::new();
    for b in &base {
        *count.entry(b.as_str()).or_default() += 1;
    }
    base.iter()
        .zip(&tr.runs)
        .map(|(b, r)| if count[b.as_str()] > 1 { format!("{b}@line{}", r.start.or(r.end).map_or(0, |s| s.line)) } else { b.clone() })
        .collect()
}

/// Nanosecond key of a time, for ordered sets.
fn ns(x: f64) -> i64 {
    if x.is_finite() {
        (x * 1e9).round() as i64
    } else if x > 0.0 {
        i64::MAX
    } else {
        i64::MIN
    }
}

/// Where a run lies on the media timeline.
#[derive(Clone, Copy)]
enum Place {
    /// Start and end placed: the certain interval (may be empty) and the possible one.
    Placed { core: (f64, f64), outer: (f64, f64) },
    /// Only its start is placed (no end, or an end beyond the anchors): from `lo` on.
    From(f64),
    /// Only its end is placed: up to `hi`.
    Until(f64),
    /// Neither.
    Nowhere,
}

/// Engine time on the media timeline, from the manifest's anchors, and the trace.
pub(super) struct Aligned<'a> {
    fit: Option<Fit>,
    pub(super) json: Value,
    trace: Option<&'a trace::Trace>,
    step_s: Option<f64>,
    /// Presentation times of the analysed frames (seconds), the first one's index, the median
    /// interval.
    pts: Vec<f64>,
    first: usize,
    period: f64,
    names: Vec<String>,
    places: Vec<Place>,
    /// Declared object samples by object name, sorted by mapped time.
    box_index: HashMap<String, BoxIndex>,
}

/// One object's samples: (mapped estimate, low, high, sample index) sorted by estimate, and how
/// many fall outside the anchors' span.
#[derive(Default)]
struct BoxIndex {
    mapped: Vec<(f64, f64, f64, u32)>,
    unmapped: u64,
}

impl<'a> Aligned<'a> {
    pub(super) fn new(m: &crate::motion::session::Manifest, tr: Option<&'a trace::Trace>, usable: bool, tick: f64, pts_s: &[f64], first: usize) -> Aligned<'a> {
        let anchors: Vec<Anchor> = m
            .anchors
            .iter()
            .enumerate()
            .map(|(i, a)| Anchor { engine_s: a.engine_s, media_s: a.media_pts_s, bound_s: a.uncertainty_s + tick / 2.0, index: i })
            .collect();
        let al = if usable { align::align(&anchors) } else { Alignment::None };
        let (fit, status, why) = match al {
            Alignment::Fitted { fit, .. } => (Some(fit), "aligned", None),
            Alignment::OffsetOnly { .. } => (None, "offset_only", Some("one anchor gives an offset at one moment only: engine times elsewhere are not placed")),
            Alignment::None => (
                None,
                "unknown",
                Some(if usable { "no anchors: engine time is not placed on the media" } else { "a video alone, or an invalid session: nothing is aligned" }),
            ),
            Alignment::Contradictory { .. } => (None, "contradictory", Some("the anchors contradict each other: nothing is aligned")),
        };
        let mut j = json!({"status": status, "anchors": anchors.len(), "trace": tr.is_some()});
        if let Some(w) = why {
            j["why"] = json!(w);
        }
        if let Some(f) = &fit {
            j["rate"] = json!(r6(f.b));
            j["rate_bounds"] = json!([r6(f.b_lo), r6(f.b_hi)]);
            let (lo, hi) = f.span();
            j["engine_span_s"] = json!([r6(lo), r6(hi)]);
            j["placement"] = json!("engine times are placed only inside the anchors' engine span; anything outside it is unplaced");
        }
        let ivs: Vec<f64> = pts_s.windows(2).map(|w| w[1] - w[0]).collect();
        let mut a = Aligned {
            fit,
            json: j,
            trace: tr,
            step_s: m.step_s(),
            pts: pts_s.to_vec(),
            first,
            period: median(&ivs).unwrap_or(0.0),
            names: vec![],
            places: vec![],
            box_index: HashMap::new(),
        };
        if let Some(t) = tr {
            a.names = display_names(t);
            a.places = t.runs.iter().map(|r| a.place(r)).collect();
            let unplaced = a.places.iter().filter(|p| !matches!(p, Place::Placed { .. })).count();
            if a.fit.is_some() {
                a.json["runs_unplaced"] = json!(unplaced);
                let mut ix: HashMap<String, BoxIndex> = HashMap::new();
                for (i, b) in t.boxes.iter().enumerate() {
                    let e = ix.entry(t.names.get(b.obj).to_string()).or_default();
                    match a.map(&b.stamp) {
                        Some((est, lo, hi)) => e.mapped.push((est, lo, hi, i as u32)),
                        None => e.unmapped += 1,
                    }
                }
                for e in ix.values_mut() {
                    e.mapped.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.3.cmp(&y.3)));
                }
                a.box_index = ix;
            }
        }
        a
    }

    fn engine_s(&self, st: &trace::Stamp) -> Option<f64> {
        st.t.or_else(|| Some(st.f? as f64 * self.step_s?))
    }

    /// Media seconds (estimate, low, high) of an engine stamp, only inside the anchors' span.
    pub(super) fn map(&self, st: &trace::Stamp) -> Option<(f64, f64, f64)> {
        let fit = self.fit.as_ref()?;
        let e = self.engine_s(st)?;
        let (lo, hi) = fit.span();
        if e < lo - 1e-9 || e > hi + 1e-9 {
            return None;
        }
        Some(fit.map(e))
    }

    fn place(&self, r: &trace::Run) -> Place {
        let s = r.start.as_ref().and_then(|x| self.map(x));
        let e = r.end.as_ref().and_then(|x| self.map(x));
        match (s, e) {
            (Some(s), Some(e)) => Place::Placed { core: (s.2, e.1), outer: (s.1, e.2) },
            (Some(s), None) => Place::From(s.1),
            (None, Some(e)) => Place::Until(e.2),
            (None, None) => Place::Nowhere,
        }
    }

    /// The analysed frames whose times lie in [lo, hi] (binary search): (first, last).
    fn frames_in(&self, lo: f64, hi: f64) -> Option<(usize, usize)> {
        let a = self.pts.partition_point(|&t| t < lo - 1e-9);
        let b = self.pts.partition_point(|&t| t <= hi + 1e-9);
        (b > 0 && b - 1 > a).then(|| (a, b - 1))
    }

    /// Associations of region events (each `(event index, declared target, relative frame)`)
    /// with the runs of their object: a sweep over the runs sorted by start for each object.
    pub(super) fn associate_all(&self, events: &mut [Value], items: &[(usize, Option<String>, usize)]) {
        let set = |events: &mut [Value], i: usize, v: Value| events[i]["association"] = v;
        let Some(tr) = self.trace else {
            for it in items {
                set(events, it.0, json!({"status": "unknown", "why": "no trace"}));
            }
            return;
        };
        if self.fit.is_none() {
            for it in items {
                set(events, it.0, json!({"status": "unknown", "why": "engine time is not aligned to the media (two consistent anchors are needed)"}));
            }
            return;
        }
        // Group the events by object, in frame order.
        let mut by_target: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
        for it in items {
            match (&it.1, it.2) {
                (None, _) => set(events, it.0, json!({"status": "unknown", "why": "the region declares no trace object"})),
                (_, 0) => set(events, it.0, json!({"status": "unknown", "why": "the change is at the first analysed frame"})),
                (Some(t), k) => by_target.entry(t.as_str()).or_default().push((it.0, k)),
            }
        }
        let mut targets: Vec<&&str> = by_target.keys().collect();
        targets.sort();
        let targets: Vec<String> = targets.into_iter().map(|t| t.to_string()).collect();
        for t in targets {
            let mut evs = by_target.remove(t.as_str()).unwrap();
            evs.sort_by_key(|e| (e.1, e.0));
            let runs: Vec<usize> = (0..tr.runs.len()).filter(|&i| tr.runs[i].target.map(|s| tr.names.get(s)) == Some(t.as_str())).collect();
            // Sorted interval lists.
            let mut core: Vec<(f64, f64, usize)> = vec![];
            let mut outer: Vec<(f64, f64, usize)> = vec![];
            let mut from: Vec<(f64, usize)> = vec![];
            let mut until: Vec<(f64, usize)> = vec![];
            let mut nowhere: Vec<usize> = vec![];
            for &i in &runs {
                match self.places[i] {
                    Place::Placed { core: c, outer: o } => {
                        if c.0 < c.1 {
                            core.push((c.0, c.1, i));
                        }
                        outer.push((o.0, o.1, i));
                    }
                    Place::From(lo) => from.push((lo, i)),
                    Place::Until(hi) => until.push((hi, i)),
                    Place::Nowhere => nowhere.push(i),
                }
            }
            core.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
            outer.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
            from.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            until.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            // Sweeps: active sets keyed by (start, run), removal heaps by end.
            struct Sweep {
                next: usize,
                active: BTreeSet<(i64, usize)>,
                ends: BinaryHeap<std::cmp::Reverse<(i64, i64, usize)>>,
            }
            let mut sc = Sweep { next: 0, active: BTreeSet::new(), ends: BinaryHeap::new() };
            let mut so = Sweep { next: 0, active: BTreeSet::new(), ends: BinaryHeap::new() };
            for (ei, k) in evs {
                let (a, b) = (self.pts[k - 1], self.pts[k]);
                // Core: positive overlap (lo < b and hi > a).
                while sc.next < core.len() && core[sc.next].0 < b {
                    let (lo, hi, i) = core[sc.next];
                    sc.active.insert((ns(lo), i));
                    sc.ends.push(std::cmp::Reverse((ns(hi), ns(lo), i)));
                    sc.next += 1;
                }
                while let Some(std::cmp::Reverse((hi, lo, i))) = sc.ends.peek().copied() {
                    if hi > ns(a) {
                        break;
                    }
                    sc.ends.pop();
                    sc.active.remove(&(lo, i));
                }
                // Outer: overlap including its bounds (lo <= b and hi >= a).
                while so.next < outer.len() && outer[so.next].0 <= b {
                    let (lo, hi, i) = outer[so.next];
                    so.active.insert((ns(lo), i));
                    so.ends.push(std::cmp::Reverse((ns(hi), ns(lo), i)));
                    so.next += 1;
                }
                while let Some(std::cmp::Reverse((hi, lo, i))) = so.ends.peek().copied() {
                    if hi >= ns(a) {
                        break;
                    }
                    so.ends.pop();
                    so.active.remove(&(lo, i));
                }
                let core_total = sc.active.len();
                let core_sample: Vec<usize> = sc.active.iter().take(SAMPLE_LIST).map(|x| x.1).collect();
                let boundary_total = so.active.len().saturating_sub(core_total);
                let mut boundary: Vec<usize> = vec![];
                for &(_, i) in so.active.iter().take(BOUNDARY_SCAN) {
                    if boundary.len() >= SAMPLE_LIST {
                        break;
                    }
                    if let Place::Placed { core: c, .. } = self.places[i] {
                        if !(c.0 < c.1 && c.0 < b && c.1 > a) {
                            boundary.push(i);
                        }
                    }
                }
                // Runs that could not be placed but might overlap.
                let f_n = from.partition_point(|x| x.0 <= b);
                let u_n = until.len() - until.partition_point(|x| x.0 < a);
                let unplaced_total = f_n + u_n + nowhere.len();
                let mut unplaced: Vec<usize> = from[..f_n].iter().map(|x| x.1).take(SAMPLE_LIST).collect();
                unplaced.extend(until[until.len() - u_n..].iter().map(|x| x.1).take(SAMPLE_LIST.saturating_sub(unplaced.len())));
                unplaced.extend(nowhere.iter().take(SAMPLE_LIST.saturating_sub(unplaced.len())));
                let names = |v: &[usize]| v.iter().map(|&i| json!(self.names[i])).collect::<Vec<_>>();
                let keys = |v: &[usize]| v.iter().map(|&i| run_key(tr, &tr.runs[i])).collect::<Vec<_>>();
                let mut v = if unplaced_total > 0 {
                    json!({"status": if core_total >= 2 { "ambiguous" } else { "uncertain" },
                           "why": "runs of the region's object that cannot be placed on the media (an end or a start outside the anchors' span, or no end) might overlap the change"})
                } else {
                    match core_total {
                        0 => json!({"status": "none", "why": "no run of the region's object overlaps the change with certainty"}),
                        1 => json!({"status": "run", "run": self.names[core_sample[0]], "run_key": run_key(tr, &tr.runs[core_sample[0]]),
                                     "basis": "the only run of the region's object whose certain interval overlaps the change"}),
                        _ => json!({"status": "ambiguous", "why": "several runs of the region's object overlap the change"}),
                    }
                };
                if core_total >= 2 || (unplaced_total > 0 && core_total > 0) {
                    v["candidates"] = json!(names(&core_sample));
                    v["candidate_keys"] = json!(keys(&core_sample));
                }
                v["candidates_total"] = json!(core_total);
                if boundary_total > 0 {
                    v["boundary"] = json!(names(&boundary));
                    v["boundary_total"] = json!(boundary_total);
                }
                if unplaced_total > 0 {
                    v["unplaced"] = json!(names(&unplaced));
                    v["unplaced_total"] = json!(unplaced_total);
                }
                set(events, ei, v);
            }
        }
    }

    /// Declared runs of declared objects checked against the pixels: exact totals by status
    /// over every run, rows with the progress curve and declared positions for the first
    /// MAX_ROWS of them in trace order. Returns (rows, total, totals by status).
    pub(super) fn claims(&self, regs: &[RegionState]) -> (Vec<Value>, usize, Value) {
        let Some(tr) = self.trace else { return (vec![], 0, json!({})) };
        let pre: Vec<Prefix> = regs.iter().map(Prefix::new).collect();
        let owners = owners(regs);
        let mut rows = vec![];
        let mut totals: HashMap<&'static str, u64> = HashMap::new();
        let mut total = 0;
        for (ri, run) in tr.runs.iter().enumerate() {
            let Some(t) = run.target.map(|s| tr.names.get(s)) else { continue };
            total += 1;
            let listed = rows.len() < MAX_ROWS;
            let (status, row) = self.claim(tr, ri, run, t, regs, &pre, &owners, listed);
            *totals.entry(status).or_default() += 1;
            if let Some(r) = row {
                rows.push(r);
            }
        }
        let mut tj = serde_json::Map::new();
        let mut keys: Vec<_> = totals.into_iter().collect();
        keys.sort();
        for (k, n) in keys {
            tj.insert(k.into(), json!(n));
        }
        (rows, total, Value::Object(tj))
    }

    #[allow(clippy::too_many_arguments)]
    fn claim(
        &self,
        tr: &trace::Trace,
        ri: usize,
        run: &trace::Run,
        t: &str,
        regs: &[RegionState],
        pre: &[Prefix],
        owners: &HashMap<String, Vec<usize>>,
        listed: bool,
    ) -> (&'static str, Option<Value>) {
        let mut row =
            json!({"run": self.names[ri], "run_key": run_key(tr, run), "target": t, "run_status": run.status(), "declared_s": run.dur_s, "region": null});
        let own = owners.get(t).map(Vec::as_slice).unwrap_or(&[]);
        let done = |status: &'static str, mut row: Value, why: Option<&str>| {
            row["status"] = json!(status);
            if let Some(w) = why {
                row["why"] = json!(w);
            }
            (status, listed.then_some(row))
        };
        if own.len() != 1 {
            return done(if own.is_empty() { "no_region" } else { "ambiguous_owner" }, row, None);
        }
        let g = own[0];
        let r = &regs[g];
        row["region"] = json!(r.spec.id);
        if self.fit.is_none() {
            return done("unknown", row, Some("engine time is not aligned to the media"));
        }
        let (Place::Placed { outer, core }, Some(s), Some(e)) =
            (self.places[ri], run.start.as_ref().and_then(|x| self.map(x)), run.end.as_ref().and_then(|x| self.map(x)))
        else {
            return done("unknown", row, Some("the run's start or end is missing, or lies outside the anchors' span"));
        };
        let _ = core;
        row["media_s"] = json!({"start": [r6(s.1), r6(s.2)], "end": [r6(e.1), r6(e.2)]});
        let Some((a, b)) = self.frames_in(outer.0, outer.1) else {
            return done("unknown", row, Some("the run spans fewer than two analysed frames"));
        };
        let p = &pre[g];
        if p.not_visible(a, b + 1) > 0 {
            return done("unknown", row, Some("the region is not fully observed during part of the run"));
        }
        if p.unmeasured(a, b) > 0 {
            return done("unknown", row, Some("the region's motion is not measured on every pair of the run"));
        }
        let (Some(f0), Some(f1)) = (p.first_moving(a, b), p.last_moving(a, b)) else {
            return done("not_visible", row, Some("the region is visible and still throughout the declared run"));
        };
        if !listed {
            return ("visible", None);
        }
        let vs = self.pts[f1 + 1] - self.pts[f0];
        row["status"] = json!("visible");
        row["visible_s"] = json!(r6(vs));
        row["visible_frames"] = json!([self.first + f0, self.first + f1 + 1]);
        row["meaning"] = json!("visible: the region moved while the run was declared; the checks below compare the declaration with the pixels");
        // Duration: against the declared duration, or, for an interrupted run, against the time
        // it actually ran.
        let tol = 2.0 * self.period + (s.2 - s.1) + (e.2 - e.1);
        let interrupted = run.status() == "interrupted";
        let ran = e.0 - s.0;
        match (interrupted, run.dur_s) {
            (true, _) => {
                row["duration_check"] = json!({"against": "the run's own interval (it was interrupted)", "ran_s": r6(ran), "declared_s": run.dur_s,
                    "difference_s": r6(vs - ran), "tolerance_s": r6(tol), "status": if vs <= ran + tol { "consistent" } else { "differs" }});
            }
            (false, Some(d)) => {
                // Motion slower than the still thresholds at a run's ends is not seen: the
                // visible duration a run of `d` seconds shows depends on its curve. The duration
                // is consistent when some supported curve over `d` from the mapped start shows
                // the visible duration measured (the curve itself is checked separately).
                let net = (f0..=f1).fold(([0.0, 0.0], 0.0), |acc, q| {
                    let pr = &r.pairs[q];
                    let dd = pr.d.unwrap_or([0.0, 0.0]);
                    ([acc.0[0] + dd[0], acc.0[1] + dd[1]], acc.1 + pr.scale.map_or(0.0, |x| x.0.ln()))
                });
                let (disp, lsc) = (net.0[0].hypot(net.0[1]), net.1.abs());
                let expected = |f: fn(f64) -> f64| -> Option<f64> {
                    let j0 = self.pts.partition_point(|&t| t < s.0).saturating_sub(1);
                    let j1 = self.pts.partition_point(|&t| t <= s.0 + d).min(self.pts.len() - 1);
                    let u = |t: f64| ((t - s.0) / d).clamp(0.0, 1.0);
                    let mv: Vec<usize> = (j0..j1)
                        .filter(|&k| {
                            let inc = f(u(self.pts[k + 1])) - f(u(self.pts[k]));
                            disp * inc > STILL_PX || lsc * inc > STILL_LOG_SCALE
                        })
                        .collect();
                    Some(self.pts[*mv.last()? + 1] - self.pts[*mv.first()?])
                };
                let net_motion = disp > 2.0 * STILL_PX || lsc > 2.0 * STILL_LOG_SCALE;
                let declared_curve = run.ease.and_then(|x| ease(tr.names.get(x)));
                let mut dc = json!({"against": "the declared duration", "declared_s": d, "visible_s": r6(vs), "tolerance_s": r6(tol)});
                if net_motion {
                    let explaining: Vec<&str> = CURVES.iter().copied().filter(|n| expected(ease(n).unwrap()).is_some_and(|x| (vs - x).abs() <= tol)).collect();
                    dc["expected_visible_s"] = json!(CURVES
                        .iter()
                        .map(|n| (n.to_string(), expected(ease(n).unwrap()).map_or(Value::Null, |x| json!(r6(x)))))
                        .collect::<serde_json::Map<_, _>>());
                    if let Some(f) = declared_curve {
                        dc["expected_visible_s_declared_curve"] = json!(expected(f).map(r6));
                    }
                    dc["curves_explaining"] = json!(explaining);
                    dc["status"] = json!(if explaining.is_empty() { "differs" } else { "consistent" });
                } else {
                    // A motion that ends where it started (a pulse): no curve model; the visible
                    // duration is compared as is.
                    dc["difference_s"] = json!(r6(vs - d));
                    dc["status"] = json!(if (vs - d).abs() <= tol { "consistent" } else { "differs" });
                }
                row["duration_check"] = dc;
            }
            (false, None) => row["duration_check"] = json!({"status": "not_compared", "why": "the run declares no duration"}),
        }
        row["curve_check"] = self.curve(tr, run, r, (s, e), interrupted);
        row["position_check"] = self.positions(tr, r, Some(t), Some((outer.0, outer.1)));
        ("visible", Some(row))
    }

    /// A declared ease against the measured progress, from the run's mapped start to its mapped
    /// end: progress along the line from the region's position at the start to its position at
    /// the end, against the share of the run's time elapsed.
    fn curve(&self, tr: &trace::Trace, run: &trace::Run, r: &RegionState, (s, e): ((f64, f64, f64), (f64, f64, f64)), interrupted: bool) -> Value {
        let declared = run.ease.map(|x| tr.names.get(x).to_string());
        let nc = |why: &str| json!({"status": "not_compared", "ease": declared, "why": why});
        if interrupted {
            return nc("the run was interrupted: its declared curve covers a duration it did not run");
        }
        let Some(dn) = declared.as_deref() else { return nc("the run declares no ease") };
        let Some(df) = ease(dn) else { return nc("this ease has no definition this version can compare") };
        // Frames from the run's start to its end, within the mapping's bounds.
        let a = self.pts.partition_point(|&t| t < s.1 - 1e-9);
        let b = self.pts.partition_point(|&t| t <= e.2 + 1e-9);
        if b < a + 3 {
            return nc("too few frames in the run");
        }
        let b = b - 1;
        if (a..=b).any(|k| r.frames[k].st != St::Visible) {
            return nc("the region is not fully observed during the run");
        }
        let c = |k: usize| [r.frames[k].bx[0] + r.frames[k].bx[2] / 2.0, r.frames[k].bx[1] + r.frames[k].bx[3] / 2.0];
        let (c0, c1) = (c(a), c(b));
        let d = [c1[0] - c0[0], c1[1] - c0[1]];
        let len2 = d[0] * d[0] + d[1] * d[1];
        if len2 < PATH_MIN_PX * PATH_MIN_PX {
            return nc("the region moved too little during the run for a curve");
        }
        // Position error: the pairs' translation standard errors accumulated from the start.
        let mut se2 = 0.0;
        let mut worst_se = 0.0f64;
        let dur = e.0 - s.0;
        // The share of time is known to within half the mapping's widest bound.
        let tu = (s.2 - s.1).max(e.2 - e.1) / 2.0 / dur.max(1e-9);
        let mut obs = vec![];
        for k in a..=b {
            if k > a {
                se2 += r.pairs[k - 1].t_se.unwrap_or(0.1).powi(2);
            }
            worst_se = worst_se.max(se2.sqrt());
            let p = c(k);
            let prog = ((p[0] - c0[0]) * d[0] + (p[1] - c0[1]) * d[1]) / len2;
            let u = ((self.pts[k] - s.0) / dur).clamp(0.0, 1.0);
            obs.push((u, prog));
        }
        let sigma = (worst_se * std::f64::consts::SQRT_2 + 0.5) / len2.sqrt();
        // The supported curves rise at most twice as fast as linear: a time error moves progress by
        // at most twice as much.
        let tol = 3.0 * sigma + 2.0 * tu + CURVE_FLOOR;
        let gap = |f: fn(f64) -> f64| obs.iter().map(|&(u, p)| (p - f(u)).abs()).fold(0.0, f64::max);
        let declared_gap = gap(df);
        let fits: Vec<(&str, f64)> = CURVES.iter().map(|n| (*n, gap(ease(n).unwrap()))).collect();
        let within: Vec<&str> = fits.iter().filter(|x| x.1 <= tol).map(|x| x.0).collect();
        let best = fits.iter().min_by(|x, y| x.1.total_cmp(&y.1)).unwrap();
        json!({
            "status": if declared_gap <= tol { "consistent" } else { "differs" },
            "ease": declared, "max_progress_gap": r4(declared_gap), "tolerance": r4(tol), "progress_se": r4(sigma), "samples": obs.len(),
            "best_fit": {"curve": best.0, "max_progress_gap": r4(best.1)},
            "curves_within_tolerance": within,
            "identifiable": within.len() == 1,
            "note": "progress along the line from the region's box centre at the run's start to its centre at the run's end, against the share of the run's mapped time elapsed",
        })
    }

    /// Declared object boxes (`bbox_px`, media pixels) against the region's observed box at the
    /// frame each sample maps to, within `span` (media seconds) when given.
    ///
    /// Samples are found through a per-object index sorted by mapped time (built once), so a
    /// listed claim looks only at its own interval. Declarations that map to the same frame are
    /// collapsed: equal ones (centres within POSITION_TOL_PX of the frame's first one) count once, different ones are
    /// a conflict of the trace with itself.
    /// The comparison is frame by frame over time (not a median or the endpoints alone): every
    /// stretch of compared frames where the declared centre is off by more than the tolerance is
    /// a deviation, and two such frames in a row, or one beyond twice the tolerance, contradict.
    /// The path compares net displacement and travel along the path (a closed path is not
    /// still).
    pub(super) fn positions(&self, tr: &trace::Trace, r: &RegionState, target: Option<&str>, span: Option<(f64, f64)>) -> Value {
        let nc = |why: &str| json!({"status": "not_compared", "why": why});
        let Some(t) = target else { return nc("the region declares no trace object") };
        if self.fit.is_none() {
            return nc("engine time is not aligned to the media");
        }
        let Some(ix) = self.box_index.get(t) else {
            return json!({"status": "not_compared", "why": "the trace has no sample of this object", "samples": 0,
                          "kept_samples_dropped_by_the_reader": tr.boxes_dropped});
        };
        let mut skipped: HashMap<&'static str, u64> = HashMap::new();
        let (lo_i, hi_i) = match span {
            Some((a, b)) => (ix.mapped.partition_point(|x| x.0 < a), ix.mapped.partition_point(|x| x.0 <= b)),
            None => (0, ix.mapped.len()),
        };
        let mut seen = (hi_i - lo_i) as u64;
        if span.is_none() && ix.unmapped > 0 {
            seen += ix.unmapped;
            skipped.insert("outside_the_anchors_span", ix.unmapped);
        }
        // Each sample in time order to its one frame (within the mapping's bounds).
        let mut at: Vec<(usize, usize)> = vec![];
        for (n, &(_, lo, hi, bi)) in ix.mapped[lo_i..hi_i].iter().enumerate() {
            if n >= POSITION_SAMPLES {
                // The rest, in time order, are not read: counted at once.
                skipped.insert("over_the_sample_limit", (hi_i - lo_i - n) as u64);
                break;
            }
            let fa = self.pts.partition_point(|&x| x < lo - 1e-6);
            let fb = self.pts.partition_point(|&x| x <= hi + 1e-6);
            if fb <= fa {
                *skipped.entry("no_frame_at_that_time").or_default() += 1;
                continue;
            }
            if fb - fa > 1 {
                *skipped.entry("several_frames_within_the_bounds").or_default() += 1;
                continue;
            }
            at.push((fa, bi as usize));
        }
        at.sort_unstable();
        // Per frame: collapse the declarations.
        let (mut vis_conflict, mut agree_hidden, mut collapsed) = (0u64, 0u64, 0u64);
        let mut conflicts: Vec<Value> = vec![];
        let mut conflicts_total = 0u64;
        // Compared frames: (frame, observed centre, declared centre, observed se).
        let mut cmp: Vec<(usize, [f64; 2], [f64; 2], f64)> = vec![];
        let mut i = 0;
        while i < at.len() {
            let k = at[i].0;
            let mut j = i;
            while j < at.len() && at[j].0 == k {
                j += 1;
            }
            let decl: Vec<&trace::BoxSample> = at[i..j].iter().map(|x| &tr.boxes[x.1]).collect();
            collapsed += (decl.len() - 1) as u64;
            i = j;
            let hidden = decl.iter().any(|d| d.vis == Some(false));
            let boxes: Vec<[f64; 2]> =
                decl.iter().filter(|d| d.vis != Some(false)).filter_map(|d| d.bbox.map(|b| [b[0] + b[2] / 2.0, b[1] + b[3] / 2.0])).collect();
            let no_box = decl.iter().filter(|d| d.vis != Some(false) && d.bbox.is_none()).count() as u64;
            if no_box > 0 {
                *skipped.entry("no_bbox_px").or_default() += no_box;
            }
            // Distance of each box from the frame's first declaration (linear in the declarations).
            let spread = boxes.first().map_or(0.0, |a| boxes.iter().map(|b| (a[0] - b[0]).hypot(a[1] - b[1])).fold(0.0, f64::max));
            if (hidden && !boxes.is_empty()) || spread > POSITION_TOL_PX {
                conflicts_total += 1;
                if conflicts.len() < SAMPLE_LIST {
                    conflicts.push(json!({"frame": self.first + k, "pts_s": r6(self.pts[k]), "declarations": decl.len(),
                        "why": if hidden && !boxes.is_empty() { "declared both hidden and with a box" } else { "different boxes for one frame" },
                        "spread_px": r3(spread)}));
                }
                continue;
            }
            let st = r.frames[k].st;
            if hidden {
                if st == St::Visible {
                    vis_conflict += 1;
                } else {
                    agree_hidden += 1;
                }
                continue;
            }
            if boxes.is_empty() {
                continue;
            }
            if st != St::Visible {
                *skipped.entry("region_not_observed").or_default() += boxes.len() as u64;
                continue;
            }
            let n = boxes.len() as f64;
            let d = [boxes.iter().map(|b| b[0]).sum::<f64>() / n, boxes.iter().map(|b| b[1]).sum::<f64>() / n];
            let o = r.frames[k].bx;
            cmp.push((k, [o[0] + o[2] / 2.0, o[1] + o[3] / 2.0], d, r.frames[k].pos_se));
        }
        let mut sk = serde_json::Map::new();
        let mut keys: Vec<_> = skipped.into_iter().collect();
        keys.sort();
        for (k, n) in keys {
            sk.insert(k.into(), json!(n));
        }
        let truncated = sk.contains_key("over_the_sample_limit") || tr.boxes_dropped > 0;
        let mut v = json!({"samples": seen, "compared_frames": cmp.len(), "same_frame_duplicates_collapsed": collapsed, "skipped": sk,
                           "declared_hidden_but_visible_frames": vis_conflict, "declared_hidden_and_not_observed_frames": agree_hidden,
                           "conflicting_frames": conflicts_total, "units": "media pixels (box centres)", "kept_samples_dropped_by_the_reader": tr.boxes_dropped});
        if conflicts_total > 0 {
            v["conflicts"] = json!(conflicts);
        }
        if seen == 0 {
            v["status"] = json!("not_compared");
            v["why"] = json!("no declared sample of the object in the run's time");
            return v;
        }
        // Frame by frame.
        let tol_at = |se: f64| POSITION_TOL_PX + 3.0 * se;
        let errs: Vec<f64> = cmp.iter().map(|(_, o, d, _)| (o[0] - d[0]).hypot(o[1] - d[1])).collect();
        let off: Vec<bool> = cmp.iter().zip(&errs).map(|(c, e)| *e > tol_at(c.3)).collect();
        let mut deviations = vec![];
        let (mut dev_total, mut isolated, mut proven) = (0u64, 0u64, 0u64);
        let mut q = 0;
        while q < cmp.len() {
            if !off[q] {
                q += 1;
                continue;
            }
            let a = q;
            while q < cmp.len() && off[q] {
                q += 1;
            }
            let w = (a..q).max_by(|x, y| errs[*x].total_cmp(&errs[*y])).unwrap();
            let strong = q - a >= 2 || errs[w] > DEVIATION_STRONG * tol_at(cmp[w].3);
            dev_total += 1;
            if strong {
                proven += 1;
            } else {
                isolated += 1;
            }
            if deviations.len() < SAMPLE_LIST {
                let (ka, kb, kw) = (cmp[a].0, cmp[q - 1].0, cmp[w].0);
                deviations.push(json!({
                    "frames": [self.first + ka, self.first + kb], "pts_s": [r6(self.pts[ka]), r6(self.pts[kb])], "compared_frames": q - a,
                    "worst": {"frame": self.first + kw, "distance_px": r3(errs[w]), "tolerance_px": r3(tol_at(cmp[w].3)),
                              "observed_px": [r3(cmp[w].1[0]), r3(cmp[w].1[1])], "declared_px": [r3(cmp[w].2[0]), r3(cmp[w].2[1])]},
                    "proven": strong,
                }));
            }
        }
        if !cmp.is_empty() {
            let max = errs.iter().copied().fold(0.0, f64::max);
            v["centre_error_px"] = json!({"median": r3(median(&errs).unwrap_or(0.0)), "max": r3(max)});
            v["tolerance_px"] = json!({"min": r3(cmp.iter().map(|c| tol_at(c.3)).fold(f64::INFINITY, f64::min)), "max": r3(cmp.iter().map(|c| tol_at(c.3)).fold(0.0, f64::max))});
            let (fk, lk) = (cmp[0].0, cmp[cmp.len() - 1].0);
            let gap = cmp.windows(2).map(|w| w[1].0 - w[0].0).max().unwrap_or(0);
            v["coverage"] = json!({"first_frame": self.first + fk, "last_frame": self.first + lk, "frames_in_between": lk - fk + 1,
                                   "compared_frames": cmp.len(), "largest_gap_frames": gap});
            v["deviations_total"] = json!(dev_total);
            v["deviations"] = json!(deviations);
        }
        let path = (cmp.len() >= POSITION_MIN_SAMPLES).then(|| path_shape(&cmp));
        let mut why = vec![];
        if proven > 0 {
            why.push("the declared box centres leave the observed ones by more than the tolerance (on two compared frames in a row, or by more than twice it on one)");
        }
        if let Some(p) = &path {
            if p["status"] == "differs" {
                why.push("the declared path differs from the observed one");
            }
        }
        if vis_conflict > 0 {
            why.push("samples declare the object hidden while its region is seen");
        }
        let (status, w): (&str, Option<String>) = if !why.is_empty() {
            ("contradicts", Some(why.join("; ")))
        } else if conflicts_total > 0 {
            (
                "conflicting_declarations",
                Some("the trace declares different boxes, or both a box and hidden, for one frame: no agreement can be claimed".into()),
            )
        } else if cmp.len() < POSITION_MIN_SAMPLES {
            ("insufficient", Some(format!("fewer than {POSITION_MIN_SAMPLES} distinct observed frames could be compared")))
        } else if truncated {
            ("partly_compared", Some("no disagreement where compared, but samples were left out (sample limit, or samples the reader dropped)".into()))
        } else {
            ("consistent", (isolated > 0).then(|| format!("{isolated} isolated deviation(s) of one frame within twice the tolerance: not taken as a defect")))
        };
        v["status"] = json!(status);
        if let Some(w) = w {
            v["why"] = json!(w);
        }
        if let Some(p) = path {
            v["path"] = p;
        }
        v["note"] = json!("declared boxes are in media pixels (bbox_px): they are compared as given, never transformed, and never used to track; a region given away from its object's centre shows as an offset");
        v
    }

    /// The response of each released control, against its state just before the press.
    /// Returns (rows, total, totals by status).
    pub(super) fn releases(&self, regs: &[RegionState], has_trace: bool, bare: bool) -> (Vec<Value>, usize, Value) {
        let Some(tr) = self.trace.filter(|_| has_trace) else {
            if bare {
                return (vec![], 0, json!({}));
            }
            let rows: Vec<Value> = regs
                .iter()
                .filter(|r| r.target.is_some())
                .map(|r| json!({"region": r.spec.id, "pointer": null, "target": r.target, "status": "no_trace", "why": "the session has no trace: no release is known"}))
                .collect();
            let n = rows.len();
            return (rows, n, json!({"no_trace": n}));
        };
        let name = |s: Option<trace::Sym>| s.map(|x| tr.names.get(x).to_string());
        // Presses on each object, sorted by their placed time.
        let mut presses: HashMap<String, Vec<f64>> = HashMap::new();
        for g in &tr.gestures {
            if let (Some(t), Some(p)) = (name(g.target).or_else(|| name(g.consumer)), g.press.as_ref().and_then(|p| self.map(p))) {
                presses.entry(t).or_default().push(p.1);
            }
        }
        for v in presses.values_mut() {
            v.sort_by(f64::total_cmp);
        }
        let owners = owners(regs);
        let mut rows = vec![];
        let mut totals: HashMap<&'static str, u64> = HashMap::new();
        let mut total = 0;
        for (gi, gs) in tr.gestures.iter().enumerate() {
            let Some(rel) = gs.release.as_ref() else { continue };
            total += 1;
            let target = name(gs.target).or_else(|| name(gs.consumer));
            let pointer = match gs.pointer {
                trace::Ident::Int(i) => json!(i as i64),
                trace::Ident::Str(s) => json!(tr.names.get(s)),
            };
            let mut row = json!({"gesture": gi, "pointer": pointer, "target": target, "release_kind": gs.release_kind, "region": null});
            let status = self.release(&mut row, gs, rel, target.as_deref(), regs, &owners, &presses);
            *totals.entry(status).or_default() += 1;
            row["status"] = json!(status);
            if rows.len() < MAX_ROWS {
                rows.push(row);
            }
        }
        let mut tj = serde_json::Map::new();
        let mut keys: Vec<_> = totals.into_iter().collect();
        keys.sort();
        for (k, n) in keys {
            tj.insert(k.into(), json!(n));
        }
        (rows, total, Value::Object(tj))
    }

    #[allow(clippy::too_many_arguments)]
    fn release(
        &self,
        row: &mut Value,
        gs: &trace::Gesture,
        rel: &trace::Stamp,
        target: Option<&str>,
        regs: &[RegionState],
        owners: &HashMap<String, Vec<usize>>,
        presses: &HashMap<String, Vec<f64>>,
    ) -> &'static str {
        let own = target.and_then(|t| owners.get(t)).map(Vec::as_slice).unwrap_or(&[]);
        if own.len() != 1 {
            row["why"] = json!(if own.is_empty() { "no region declares the gesture's target" } else { "more than one region declares the gesture's target" });
            if own.len() > 1 {
                row["candidates"] = json!(own.iter().map(|&i| regs[i].spec.id.clone()).collect::<Vec<_>>());
            }
            return if own.is_empty() { "no_region" } else { "ambiguous_owner" };
        }
        let r = &regs[own[0]];
        row["region"] = json!(r.spec.id);
        let Some((est, lo, hi)) = self.map(rel) else {
            row["why"] = json!(if self.fit.is_none() {
                "engine time is not aligned to the media (two consistent anchors are needed)"
            } else {
                "the release lies outside the anchors' span"
            });
            return "unaligned";
        };
        row["release_media_s"] = json!([r6(est), r6(lo), r6(hi)]);
        let consumed = gs.consumed.as_ref().and_then(|c| self.map(c));
        if let Some(c) = consumed {
            row["consumed_media_s"] = json!([r6(c.0), r6(c.1), r6(c.2)]);
        }
        let j0 = self.pts.partition_point(|&t| t <= hi);
        if j0 >= self.pts.len() {
            row["why"] = json!("the release is after the analysed frames");
            return "unknown";
        }
        if j0 == 0 {
            row["why"] = json!("the release is before the analysed frames");
            return "unknown";
        }
        let jr = j0 - 1;
        // The window ends at the next press on the same object, or after RESPONSE_WINDOW_S.
        let next_press = target.and_then(|t| presses.get(t)).and_then(|v| v.get(v.partition_point(|&p| p <= hi)).copied()).unwrap_or(f64::INFINITY);
        let limit = next_press.min(est + RESPONSE_WINDOW_S);
        let wend = self.pts.partition_point(|&t| t < limit);
        row["window"] = json!({"frames": [self.first + jr, self.first + wend], "ended_by": if wend >= self.pts.len() { "end_of_analysis" } else if next_press <= est + RESPONSE_WINDOW_S { "next_press_on_the_same_object" } else { "response_window" }});
        // The state before the press: the last frame before it, observed, at rest.
        let Some(press) = gs.press.as_ref().and_then(|p| self.map(p)) else {
            row["why"] = json!("the press is not in the trace or not placed: no state before it to return to");
            return "no_baseline";
        };
        let pb = self.pts.partition_point(|&t| t < press.1);
        if pb == 0 {
            row["why"] = json!("no analysed frame before the press");
            return "no_baseline";
        }
        let pb = pb - 1;
        let rest_frame = if pb == 0 || r.frames[pb].st != St::Visible || r.frames[pb - 1].st != St::Visible { None } else { Frame::at_rest(&r.pairs[pb - 1]) };
        let Some(fr) = rest_frame else {
            row["why"] = json!("the control is not observed at rest just before the press");
            return "no_baseline";
        };
        row["baseline_frame"] = json!(self.first + pb);
        // Positions are compared in the frame of reference where the control rested before the
        // press: the screen (a screen-fixed control while the picture moves), the picture (a
        // control that moves with a camera or scroll), or both when the picture was still.
        row["rest_frame_of_reference"] = json!(fr.name());
        // The control must stay observed and measured from the baseline to the release.
        let chain = |from: usize, to: usize| -> Option<Chain> { Chain::over(r, from, to) };
        let Some(at_release) = chain(pb, jr) else {
            row["why"] = json!("the control is not observed and measured on every pair from before the press to the release");
            return "unknown";
        };
        // Which of position and scale the press displaced (the press's own effect).
        let disp = |x: Option<([f64; 2], f64)>| x.map(|(p, se)| p[0].hypot(p[1]) > DISPLACED_PX + 3.0 * se);
        let Some(pos_at_release) = fr.pos(&at_release) else {
            row["why"] = json!("the picture's motion is not measured on every pair from before the press to the release: the control's position against the picture is unknown");
            return "unknown";
        };
        let pos_disp = disp(Some(pos_at_release));
        let scale_disp = at_release.scale.map(|(l, se)| l.abs() > DISPLACED_LOG_SCALE + 3.0 * se);
        // At rest in both frames, the picture then moved: the two frames of reference disagree
        // about the position.
        if fr == Frame::Both {
            if let (Some(a), Some(b)) = (pos_disp, disp(at_release.rel)) {
                if a != b {
                    row["why"] = json!(
                        "the picture moved during the press: whether the control's position changed depends on the frame of reference (screen or picture)"
                    );
                    return "unknown";
                }
            }
        }
        let pos_d = pos_disp == Some(true);
        let scale_d = scale_disp == Some(true);
        row["displaced_by_press"] = json!({
            "position_px": [r3(pos_at_release.0[0]), r3(pos_at_release.0[1])], "position": pos_disp,
            "log_scale": at_release.scale.map(|(l, _)| r4(l)), "scale": scale_disp,
        });
        if !pos_d && !scale_d {
            if scale_disp.is_none() {
                row["why"] = json!("the control's scale is not measured on every pair: a press that changed only its size cannot be seen");
                return "unknown";
            }
            row["why"] = json!("the press displaced neither the control's position nor its scale: there is nothing to return from");
            return "not_displaced";
        }
        // After the release: toward or away from the pre-press state, per displaced component,
        // from the change since the release.
        let mut first_return = None;
        let mut seen_end = wend;
        let mut overshoot: f64 = 0.0;
        for k in j0..wend {
            let Some(since) = chain(jr, k) else {
                seen_end = k;
                break;
            };
            let mut toward = false;
            let mut away = false;
            if pos_d {
                let (p0, _) = pos_at_release;
                let Some((dp, se)) = fr.pos(&since) else {
                    seen_end = k;
                    break;
                };
                let n = p0[0].hypot(p0[1]);
                // Toward rest is the direction from the release state back to the baseline.
                let along = -(dp[0] * p0[0] + dp[1] * p0[1]) / n;
                let across = (dp[0] * p0[1] - dp[1] * p0[0]).abs() / n;
                if along > STILL_PX + 3.0 * se {
                    toward = true;
                    overshoot = overshoot.max(along / n - 1.0);
                }
                if along < -(AWAY_PX + 3.0 * se) || across > (AWAY_PX + 3.0 * se).max(0.5 * n) {
                    away = true;
                }
            }
            if scale_d {
                let (l0, _) = at_release.scale.unwrap();
                let Some((dl, se)) = since.scale else {
                    seen_end = k;
                    break;
                };
                let along = -dl * l0.signum();
                if along > STILL_LOG_SCALE + 3.0 * se {
                    toward = true;
                    overshoot = overshoot.max(along / l0.abs() - 1.0);
                }
                if along < -(AWAY_LOG_SCALE + 3.0 * se) {
                    away = true;
                }
            }
            if away {
                row["moved_away_at"] = json!({"frame": self.first + k, "pts_s": r6(self.pts[k])});
                row["why"] = json!("after the release the control moved further from its state before the press");
                return "moved_away";
            }
            if toward && first_return.is_none() {
                first_return = Some(k);
            }
        }
        let latency = |k: usize| {
            let mut v = json!({"frame": self.first + k, "pts_s": r6(self.pts[k]), "after_release_s": [r6(self.pts[k] - hi), r6(self.pts[k] - lo)]});
            if let Some(c) = consumed.filter(|c| c.0 >= lo) {
                v["after_consume_s"] = json!([r6(self.pts[k] - c.2), r6(self.pts[k] - c.1)]);
            }
            v
        };
        let Some(f0) = first_return else {
            if seen_end <= j0 {
                row["why"] = json!("the control is not observed and measured after the release");
                return "not_visible";
            }
            let still_s = self.pts[seen_end - 1] - self.pts[jr];
            if seen_end < wend {
                row["why"] = json!("the control stopped being observed or measured before it moved back");
                return "not_visible";
            }
            if still_s >= SETTLE_MIN_S {
                row["why"] = json!("the control stayed where the press left it");
                return "no_return";
            }
            row["why"] = json!("too short a window after the release");
            return "unknown";
        };
        row["first_return"] = latency(f0);
        if overshoot > 0.0 {
            row["overshoot_share"] = json!(r3(overshoot));
        }
        // Settled: still from m to the end of the observed window, for at least SETTLE_MIN_S.
        let settle = (f0..seen_end).find(|&m| {
            m + 1 < seen_end && self.pts[seen_end - 1] - self.pts[m] >= SETTLE_MIN_S && (m..seen_end - 1).all(|q| fr.still(&r.pairs[q]) == Some(true))
        });
        let Some(m) = settle else {
            row["settle"] = Value::Null;
            row["why"] = json!(if seen_end < wend {
                "the control stopped being observed or measured before it settled"
            } else {
                "the control did not settle within the window"
            });
            return if seen_end < wend { "not_visible" } else { "not_settled" };
        };
        row["settle"] = latency(m);
        // Back at rest? Compare the settled state with the state before the press.
        let Some(rest) = chain(pb, m) else {
            row["why"] = json!("the control is not measured on every pair from before the press to its settling");
            return "unknown";
        };
        let mut off = json!({});
        let mut near = true;
        if pos_d {
            let Some((p, se)) = fr.pos(&rest) else {
                row["why"] = json!("the picture's motion is not measured on every pair to the control's settling");
                return "unknown";
            };
            off["position_px"] = json!([r3(p[0]), r3(p[1])]);
            near &= p[0].hypot(p[1]) <= DISPLACED_PX + 3.0 * se;
        }
        if scale_d {
            match rest.scale {
                Some((l, se)) => {
                    off["log_scale"] = json!(r4(l));
                    near &= l.abs() <= DISPLACED_LOG_SCALE + 3.0 * se;
                }
                None => {
                    row["why"] = json!("the control's scale is not measured on every pair to its settling");
                    return "unknown";
                }
            }
        }
        row["offset_from_rest"] = off;
        if near {
            "returned"
        } else {
            row["why"] = json!("the control settled away from its state before the press");
            "settled_away_from_rest"
        }
    }
}

/// The change of a region over consecutive frames from one to another, from its measured pairs:
/// on-screen displacement of its box centre, displacement against the picture (when the picture's
/// motion is measured on every pair), and log scale (when every pair has one), each with its
/// accumulated standard error.
struct Chain {
    pos: Option<([f64; 2], f64)>,
    rel: Option<([f64; 2], f64)>,
    scale: Option<(f64, f64)>,
}

impl Chain {
    /// `None` when a frame from `from` to `to` is not observed or a pair is not measured.
    fn over(r: &RegionState, from: usize, to: usize) -> Option<Chain> {
        let (mut d, mut g, mut l) = ([0.0, 0.0], Some([0.0, 0.0]), Some(0.0));
        let (mut se2, mut lse2) = (0.0, 0.0);
        for k in from..to {
            if !r.frames[k].st.observed() || !r.frames[k + 1].st.observed() {
                return None;
            }
            let p = &r.pairs[k];
            let pd = p.d?;
            d[0] += pd[0];
            d[1] += pd[1];
            se2 += p.t_se.unwrap_or(0.1).powi(2);
            g = match (g, p.g) {
                (Some(a), Some(b)) => Some([a[0] + b[0], a[1] + b[1]]),
                _ => None,
            };
            match (l, p.scale) {
                (Some(acc), Some((s, sse))) => {
                    l = Some(acc + s.ln());
                    lse2 += (sse / s).powi(2);
                }
                _ => l = None,
            }
        }
        let se = se2.sqrt() + 0.05;
        Some(Chain { pos: Some((d, se)), rel: g.map(|g| ([d[0] - g[0], d[1] - g[1]], se)), scale: l.map(|l| (l, lse2.sqrt() + 0.001)) })
    }
}

/// Regions by the trace object they declare.
fn owners(regs: &[RegionState]) -> HashMap<String, Vec<usize>> {
    let mut m: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, r) in regs.iter().enumerate() {
        if let Some(t) = &r.target {
            m.entry(t.clone()).or_default().push(i);
        }
    }
    m
}

/// Prefix sums over one region's frames and pairs, for checks of any interval in O(1) or
/// O(log n).
struct Prefix {
    not_visible: Vec<u32>,
    unmeasured: Vec<u32>,
    /// Indices of the moving pairs, in order.
    moving: Vec<usize>,
}

impl Prefix {
    fn new(r: &RegionState) -> Prefix {
        let mut not_visible = vec![0u32];
        for f in &r.frames {
            not_visible.push(not_visible.last().unwrap() + (f.st != St::Visible) as u32);
        }
        let mut unmeasured = vec![0u32];
        let mut mv = vec![];
        for (q, p) in r.pairs.iter().enumerate() {
            let m = moving(p);
            unmeasured.push(unmeasured.last().unwrap() + m.is_none() as u32);
            if m == Some(true) {
                mv.push(q);
            }
        }
        Prefix { not_visible, unmeasured, moving: mv }
    }
    /// Frames in [a, b) not visible.
    fn not_visible(&self, a: usize, b: usize) -> u32 {
        self.not_visible[b] - self.not_visible[a]
    }
    /// Pairs in [a, b) not measured.
    fn unmeasured(&self, a: usize, b: usize) -> u32 {
        self.unmeasured[b] - self.unmeasured[a]
    }
    fn first_moving(&self, a: usize, b: usize) -> Option<usize> {
        self.moving.get(self.moving.partition_point(|&q| q < a)).copied().filter(|&q| q < b)
    }
    fn last_moving(&self, a: usize, b: usize) -> Option<usize> {
        let i = self.moving.partition_point(|&q| q < b);
        (i > 0).then(|| self.moving[i - 1]).filter(|&q| q >= a)
    }
}

/// The shape of the observed and declared paths over the compared frames: net displacement
/// (first to last), travel along the path (thinned to steps of at least PATH_MIN_PX, so pixel
/// noise does not add up), and their class: `still` (no travel), `closed` (travel but no net
/// displacement: out and back) or `moving`. Different classes differ; two moving paths must
/// agree in direction (PATH_ANGLE_DEG) and net length (PATH_RATIO); travel lengths must agree
/// within PATH_RATIO when either travels.
fn path_shape(cmp: &[(usize, [f64; 2], [f64; 2], f64)]) -> Value {
    let travel = |pts: &mut dyn Iterator<Item = [f64; 2]>| -> f64 {
        let mut it = pts.peekable();
        let Some(mut last) = it.next() else { return 0.0 };
        let mut sum = 0.0;
        let mut end = last;
        for p in it {
            end = p;
            let d = (p[0] - last[0]).hypot(p[1] - last[1]);
            if d >= PATH_MIN_PX {
                sum += d;
                last = p;
            }
        }
        sum + (end[0] - last[0]).hypot(end[1] - last[1])
    };
    let (f, l) = (&cmp[0], &cmp[cmp.len() - 1]);
    let dobs = [l.1[0] - f.1[0], l.1[1] - f.1[1]];
    let ddec = [l.2[0] - f.2[0], l.2[1] - f.2[1]];
    let (no, nd) = (dobs[0].hypot(dobs[1]), ddec[0].hypot(ddec[1]));
    let (to, td) = (travel(&mut cmp.iter().map(|c| c.1)), travel(&mut cmp.iter().map(|c| c.2)));
    let class = |net: f64, tr: f64| {
        if net >= PATH_MIN_PX {
            "moving"
        } else if tr >= PATH_MIN_PX {
            "closed"
        } else {
            "still"
        }
    };
    let (co, cd) = (class(no, to), class(nd, td));
    let mut v = json!({"observed": {"shape": co, "net_px": [r3(dobs[0]), r3(dobs[1])], "travel_px": r3(to)},
                       "declared": {"shape": cd, "net_px": [r3(ddec[0]), r3(ddec[1])], "travel_px": r3(td)}});
    let mut why = vec![];
    if co != cd {
        why.push("one path is still, closed (out and back) or moving and the other is not");
    } else if co == "moving" {
        let ang = ((dobs[0] * ddec[0] + dobs[1] * ddec[1]) / (no * nd)).clamp(-1.0, 1.0).acos().to_degrees();
        v["angle_deg"] = json!(r3(ang));
        v["net_length_ratio"] = json!(r4(no / nd));
        if ang > PATH_ANGLE_DEG || !(1.0 / PATH_RATIO..=PATH_RATIO).contains(&(no / nd)) {
            why.push("the net displacements differ in direction or length");
        }
    }
    if co != "still" && cd != "still" {
        let tr = to.max(1e-9) / td.max(1e-9);
        v["travel_ratio"] = json!(r4(tr));
        if !(1.0 / PATH_RATIO..=PATH_RATIO).contains(&tr) {
            why.push("the lengths travelled along the paths differ");
        }
    }
    v["status"] = json!(if why.is_empty() { "consistent" } else { "differs" });
    if !why.is_empty() {
        v["why"] = json!(why.join("; "));
    }
    v
}

/// The declared positions of each region's object over the whole trace (rows for the first
/// MAX_ROWS regions; one per region declaring an object).
pub(super) fn declared_positions(al: &Aligned, regs: &[RegionState]) -> Vec<Value> {
    let Some(tr) = al.trace else { return vec![] };
    regs.iter()
        .filter(|r| r.target.is_some())
        .take(MAX_ROWS)
        .map(|r| {
            let mut v = al.positions(tr, r, r.target.as_deref(), None);
            v["region"] = json!(r.spec.id);
            v["target"] = json!(r.target);
            v
        })
        .collect()
}
