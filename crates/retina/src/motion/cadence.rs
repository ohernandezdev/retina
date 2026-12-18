//! `retina motion cadence` (RM-02): timing and recording quality of a session, offline.
//!
//! The report keeps four things apart:
//!
//! 1. **Media timing**: the stored presentation timestamps in their own ticks, their spacing,
//!    whether one constant rate explains them within the time quantization, and which expected
//!    frame period each source of evidence gives (a declared step, render telemetry, the
//!    container). Gaps are counted against an expected period only, never from rounding alone.
//! 2. **Pixels**: exact copies, near-identical changes and the stutter heuristic, from the same
//!    collector as `qa --repeat-details`.
//! 3. **Alignment**: engine time on the media timeline from explicit anchors only
//!    ([`super::align`]), with drift, residuals and bounds.
//! 4. **Attribution**: for each observed hold or timing gap, what the intent, render and capture
//!    telemetry say, independently, and a cause only when they agree: an intentional hold, an
//!    application stall, a recorder gap, or unknown. Pixels alone never establish a cause, and a
//!    fixed simulation step never establishes realtime performance.
//!
//! Nothing here writes a file (except the optional event list), runs a program or calls FFmpeg.

use super::align::{self, Alignment, Anchor, Fit};
use super::session::{ClockKind, Manifest, Mode};
use super::trace::Trace;
use super::validate::{self, Loaded};
use super::SCHEMA;

/// Seconds rounded to the nanosecond, never -0.
fn r9(x: f64) -> f64 {
    super::r9(x) + 0.0
}
use anyhow::Result;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

/// Version of the cadence report.
pub const REPORT_VERSION: u32 = 1;
/// An interval spans a missing frame when it is at least this many expected periods.
pub const GAP_FACTOR: f64 = 1.5;
/// A render interval this many times the median render period is a stall.
pub const STALL_FACTOR: f64 = 2.5;
/// A capture interval this many times the median capture period misses a capture.
pub const CAPTURE_GAP_FACTOR: f64 = 1.5;
/// A hold at least this long is a pause.
pub const PAUSE_S: f64 = 0.5;
/// Drift that moves the clocks this far apart over the media is a loss of sync.
pub const SYNC_S: f64 = 0.040;
/// Fewest telemetry rows that give a cadence.
pub const MIN_ROWS: usize = 8;
/// Events listed per kind; totals count them all.
pub const LISTED: usize = 200;
/// Holds and gaps attributed (the first, in order); the rest are counted.
pub const MAX_ATTRIBUTED: usize = 1000;
/// A run of decoded copies collected for attribution, at most.
const MAX_HOLDS: usize = 10_000;

/// Standard frame rates, for the hint of which ones a constant-rate fit admits.
const RATES: [f64; 14] = [12.0, 15.0, 23.976_023_976, 24.0, 25.0, 29.970_029_97, 30.0, 48.0, 50.0, 59.940_059_94, 60.0, 90.0, 120.0, 144.0];

pub struct Opts {
    pub input: PathBuf,
    pub media: Option<PathBuf>,
    /// Read the timestamps only: no decoding, no pixel evidence.
    pub timing_only: bool,
    pub search_window: Option<usize>,
    pub events: Option<PathBuf>,
    /// Read the session's files through these paths (`motion index`; see `validate::Opts`).
    pub pinned: Option<validate::Pinned>,
}

/// A presented frame's time, in ticks of `tick_s`.
struct Media {
    kind: &'static str,
    tick_s: f64,
    /// Bound on each stored timestamp's rounding, in ticks (0.5, or 0 for numbered images).
    q: f64,
    pts: Vec<i64>,
    /// Presentation end, ticks, when known.
    end: Option<i64>,
    /// Stored sample durations, ticks (MP4, Matroska).
    durs: Vec<i64>,
    default_ns: Option<u64>,
    container: String,
}

impl Media {
    fn s(&self, ticks: i64) -> f64 {
        (ticks - self.pts[0]) as f64 * self.tick_s
    }
    /// Seconds on the media timeline (as stored, from the time origin of the file).
    fn abs_s(&self, ticks: i64) -> f64 {
        ticks as f64 * self.tick_s
    }
}

/// The largest slope from an earlier point (j, y_j + q) to a later one (k, y_k - q): the lower
/// bound on a constant period that explains every timestamp within ±q. O(n log n).
fn max_slope(y: &[f64], q: f64) -> f64 {
    let slope = |a: (f64, f64), b: (f64, f64)| (b.1 - a.1) / (b.0 - a.0);
    let cross = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0);
    let mut hull: Vec<(f64, f64)> = vec![];
    let mut best = f64::NEG_INFINITY;
    for (k, &yk) in y.iter().enumerate() {
        let p = (k as f64, yk - q);
        if !hull.is_empty() {
            let (mut lo, mut hi) = (0, hull.len() - 1);
            while lo < hi {
                let m = (lo + hi) / 2;
                if slope(hull[m], hull[m + 1]) < slope(hull[m], p) {
                    lo = m + 1;
                } else {
                    hi = m;
                }
            }
            best = best.max(slope(hull[lo], p));
        }
        let up = (k as f64, yk + q);
        while hull.len() >= 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], up) <= 0.0 {
            hull.pop();
        }
        hull.push(up);
    }
    best
}

/// The constant periods (ticks) that explain every timestamp within ±q ticks: `None` when none
/// does (true variable spacing, or dropped frames), or with fewer than three frames.
pub fn constant_period(pts: &[i64], q: f64) -> Option<(f64, f64)> {
    if pts.len() < 3 {
        return None;
    }
    // Rounding errors are half-open ([-q, q)): a fit that needs both ends is not one rate
    // rounded one way, so the bound is taken just inside.
    let q = if q > 0.0 { q - 1e-6 } else { q };
    let y: Vec<f64> = pts.iter().map(|&p| (p - pts[0]) as f64).collect();
    let lo = max_slope(&y, q);
    let neg: Vec<f64> = y.iter().map(|v| -v).collect();
    let hi = -max_slope(&neg, q);
    (lo <= hi + 1e-9 && hi > 0.0).then_some((lo.max(0.0), hi))
}

/// One source of an expected frame period.
#[derive(Clone, Debug)]
struct Nominal {
    source: &'static str,
    period_s: f64,
    bound_s: f64,
    /// Evidence that does not come from the media's own timestamps.
    independent: bool,
    note: String,
}

/// The period the gaps are counted against.
#[derive(Clone, Debug)]
struct Expected {
    period_s: f64,
    bound_s: f64,
    source: &'static str,
    /// Count gaps against it (not when it is the timestamps' own constant-rate fit, which
    /// explains every interval by construction).
    classify: bool,
}

/// An interval between presented frames `pos` and `pos + 1` that may span missing frames.
#[derive(Clone, Debug)]
struct Gap {
    pos: usize,
    ticks: i64,
    missing: (u64, u64),
    /// `gap`: missing frames whatever the quantization; `possible_gap`: within quantization.
    status: &'static str,
}

fn classify_intervals(m: &Media, e: &Expected) -> (Vec<Gap>, u64, u64) {
    let (mut gaps, mut off_grid, mut dup) = (vec![], 0u64, 0u64);
    let p_lo = (e.period_s - e.bound_s).max(e.period_s * 1e-6);
    let p_hi = e.period_s + e.bound_s;
    for (k, w) in m.pts.windows(2).enumerate() {
        let iv = w[1] - w[0];
        if iv == 0 {
            dup += 1;
            continue;
        }
        // The true interval is within 2q ticks of the stored one (exclusive).
        let (t_lo, t_hi) = (((iv as f64) - 2.0 * m.q) * m.tick_s, ((iv as f64) + 2.0 * m.q) * m.tick_s);
        // Frames on a grid of the expected period, some missing: the interval is n periods,
        // for each whole n >= 1 that the bounds admit.
        let (x_lo, x_hi) = (t_lo / p_hi, t_hi / p_lo);
        // Stored times in a trace or a container carry their own rounding (nanoseconds): a
        // whole number of periods within a millionth counts as on the bound.
        let eps = 1e-6;
        let (n_min, n_max) = if m.q > 0.0 {
            (((x_lo + eps).floor() as i64 + 1).max(1), (x_hi - eps).ceil() as i64 - 1)
        } else {
            ((x_lo - eps).ceil().max(1.0) as i64, (x_hi + eps).floor() as i64)
        };
        let (m_lo, m_hi) = if n_min <= n_max {
            ((n_min - 1) as u64, (n_max - 1) as u64)
        } else {
            // Off the grid (jitter, variable spacing): the nearest whole number of periods.
            off_grid += 1;
            let near = |x: f64| ((x + 0.5).floor() as i64 - 1).max(0) as u64;
            (near(x_lo), near(x_hi))
        };
        if m_hi >= 1 {
            gaps.push(Gap { pos: k, ticks: iv, missing: (m_lo, m_hi), status: if m_lo >= 1 { "gap" } else { "possible_gap" } });
        }
    }
    (gaps, off_grid, dup)
}

/// Engine seconds of a trace row: `t`, or `f × step` under a fixed step.
fn engine_s(f: Option<u64>, t: Option<f64>, m: &Manifest) -> Option<f64> {
    t.or_else(|| Some(f? as f64 * m.step_s()?))
}

/// A telemetry channel with a role: its rows' engine times and values, in order.
struct Series {
    channel: String,
    source: &'static str,
    times: Vec<f64>,
    values: Vec<Option<f64>>,
    unplaced: u64,
}

fn series(tr: Option<&Trace>, m: &Manifest, role: &str) -> Option<Series> {
    let i = m.roles.iter().position(|r| *r == Some(role))?;
    let mut s = Series { channel: m.channels[i].clone(), source: m.sources[i], times: vec![], values: vec![], unplaced: 0 };
    for x in tr.map(|t| t.samples.as_slice()).unwrap_or(&[]) {
        if x.channel as usize != i {
            continue;
        }
        match engine_s(x.f, x.t, m) {
            Some(e) => {
                s.times.push(e);
                s.values.push(x.value);
            }
            None => s.unplaced += 1,
        }
    }
    Some(s)
}

fn median(v: &[f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    Some(s[s.len() / 2])
}

/// A frame cadence from rows (render or capture): median period and long intervals.
struct Cadence {
    period: Option<f64>,
    /// (index of the row before, interval) for intervals of at least `factor` periods.
    long: Vec<(usize, f64)>,
    factor: f64,
}

fn cadence_of(times: &[f64], factor: f64) -> Cadence {
    let iv: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    let period = if times.len() >= MIN_ROWS { median(&iv) } else { None };
    let long = match period {
        Some(p) if p > 0.0 => iv.iter().enumerate().filter(|(_, &d)| d >= factor * p).map(|(k, &d)| (k, d)).collect(),
        _ => vec![],
    };
    Cadence { period, long, factor }
}

/// What a channel says about an engine interval.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ev {
    /// Rows continue at the channel's cadence over the whole interval.
    Continuous,
    /// A long interval of the channel covers the event's core.
    Interrupted,
    Unknown(&'static str),
}

fn channel_over(times: &[f64], c: &Cadence, outer: (f64, f64), core: Option<(f64, f64)>) -> Ev {
    let Some(p) = c.period else { return Ev::Unknown("too few rows for a cadence") };
    if times.is_empty() || outer.0 < times[0] - p || outer.1 > times[times.len() - 1] + p {
        return Ev::Unknown("outside the rows' span");
    }
    // Interrupted: one long interval spans the event's whole certain core, but for one period
    // of the channel at each edge (a row lands at most one period from where it would be).
    if let Some((a, b)) = core {
        let (ia, ib) = if b - a > 2.0 * p { (a + p, b - p) } else { ((a + b) / 2.0, (a + b) / 2.0) };
        if c.long.iter().any(|&(k, _)| times[k] <= ia && times[k + 1] >= ib) {
            return Ev::Interrupted;
        }
        if c.long.iter().any(|&(k, _)| times[k + 1] > a && times[k] < b) {
            return Ev::Unknown("interrupted for part of the event only");
        }
    }
    // The longest interval that overlaps the event.
    let worst = times.windows(2).filter(|w| w[1] > outer.0 && w[0] < outer.1).map(|w| w[1] - w[0]).fold(0.0, f64::max);
    if worst < c.factor * p {
        Ev::Continuous
    } else {
        Ev::Unknown("interrupted for part of the event")
    }
}

/// What the application intended over an engine interval.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Intent {
    Hold,
    Motion,
    Mixed,
    Unknown(&'static str),
}

struct IntentModel {
    /// Explicit intent rows: (engine s, 1 motion / 0 hold / None unknown).
    explicit: Option<Vec<(f64, Option<bool>)>>,
    /// Animation runs: engine [start, end].
    runs: Vec<(f64, f64)>,
    /// Outside every run, the trace says nothing ran (a complete trace of a valid session).
    runs_complete: bool,
    end: Option<f64>,
}

impl IntentModel {
    fn over(&self, (a, b): (f64, f64)) -> (Intent, &'static str) {
        if let Some(rows) = &self.explicit {
            if rows.is_empty() || a < rows[0].0 || self.end.is_some_and(|e| b > e) {
                return (Intent::Unknown("outside the intent rows"), "intent_motion");
            }
            // The value in force at a, and every change before b.
            let first = rows.partition_point(|r| r.0 <= a).saturating_sub(1);
            let mut vals: Vec<Option<bool>> = vec![rows[first].1];
            vals.extend(rows.iter().filter(|r| r.0 > a && r.0 < b).map(|r| r.1));
            return (
                if vals.iter().any(Option::is_none) {
                    Intent::Unknown("an intent row is null")
                } else if vals.iter().all(|v| *v == Some(false)) {
                    Intent::Hold
                } else if vals.iter().all(|v| *v == Some(true)) {
                    Intent::Motion
                } else {
                    Intent::Mixed
                },
                "intent_motion",
            );
        }
        if self.runs.iter().any(|r| r.0 <= a && r.1 >= b) {
            return (Intent::Motion, "animation_runs");
        }
        if self.runs.iter().any(|r| r.0 < b && r.1 > a) {
            return (Intent::Mixed, "animation_runs");
        }
        if self.runs_complete {
            return (Intent::Hold, "animation_runs (complete trace: nothing ran)");
        }
        (Intent::Unknown("no intent telemetry and an incomplete trace"), "none")
    }
}

fn ev_json(e: Ev, source: &str) -> Value {
    match e {
        Ev::Continuous => json!({"state": "continuous", "source": source}),
        Ev::Interrupted => json!({"state": "interrupted", "source": source}),
        Ev::Unknown(why) => json!({"state": "unknown", "why": why, "source": source}),
    }
}

fn intent_json(i: Intent, source: &str) -> Value {
    match i {
        Intent::Hold => json!({"state": "hold", "source": source}),
        Intent::Motion => json!({"state": "motion", "source": source}),
        Intent::Mixed => json!({"state": "mixed", "source": source}),
        Intent::Unknown(why) => json!({"state": "unknown", "why": why, "source": source}),
    }
}

/// Engine times whose admissible media times reach `m`, (earliest, latest), by bisection on
/// the enclosure of [`Fit::map`] (monotone in engine time).
fn engine_range(fit: &Fit, m: f64) -> (f64, f64) {
    let est = fit.e_ref + (m - fit.a) / fit.b.max(1e-9);
    let search = |f: &dyn Fn(f64) -> bool| -> f64 {
        // The smallest e with f(e) true.
        let (mut lo, mut hi) = (est - 1.0, est + 1.0);
        let mut w = 1.0;
        while f(lo) && w < 1e9 {
            w *= 2.0;
            lo = est - w;
        }
        w = 1.0;
        while !f(hi) && w < 1e9 {
            w *= 2.0;
            hi = est + w;
        }
        for _ in 0..80 {
            let mid = (lo + hi) / 2.0;
            if f(mid) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        hi
    };
    let earliest = search(&|e| fit.map(e).2 >= m);
    let latest = search(&|e| fit.map(e).1 > m);
    (earliest, latest)
}

/// Reads a session and reports its timing and recording quality. Returns (report, valid).
pub fn cadence(o: &Opts) -> Result<(Value, bool)> {
    let l = validate::load(&validate::Opts { input: o.input.clone(), media: o.media.clone(), timeline: false, pinned: o.pinned.clone() }, true)?;
    let Loaded { report: vr, valid, manifest: m, video, media_path, sequence, trace: tr, bare, manifest_path, trace_path, sequence_files } = l;
    // The event file is checked against everything the session reads before anything is
    // written: the manifest, the trace, the video (or the --media override) and an image
    // sequence's files.
    let req = crate::repeats::Request { search_window: o.search_window, events: o.events.clone() };
    if !o.timing_only {
        let seq = |n: &std::path::Path| {
            sequence_files.as_ref().is_some_and(|(dir, p)| {
                n.parent() == Some(crate::repeats::normalize(dir).as_path()) && n.file_name().and_then(|f| f.to_str()).is_some_and(|f| p.number(f).is_some())
            })
        };
        let inputs: Vec<PathBuf> = [manifest_path.clone(), trace_path.clone(), media_path.clone(), o.media.clone(), Some(o.input.clone())]
            .into_iter()
            .flatten()
            .filter(|p| p.is_file())
            .collect();
        req.check(&crate::repeats::Claims { inputs, outputs: vec![], dirs: vec![], other: Some(&seq) })?;
    }
    let live = matches!(m.mode, Mode::RealtimeDevice | Mode::Imported) && matches!(m.clock, ClockKind::Monotonic | ClockKind::Wall);
    let mut notes: Vec<String> = vec![];

    // ---- media timing ----
    let media: Option<Media> = match (&video, &sequence) {
        (Some(v), _) if !v.frames.is_empty() => Some(Media {
            kind: "video",
            tick_s: v.tb.0 as f64 / v.tb.1 as f64,
            q: 0.5,
            pts: v.frames.iter().map(|f| f.pts).collect(),
            end: v.frames.last().map(|f| f.pts + f.dur),
            durs: v.frames.iter().map(|f| f.dur).collect(),
            default_ns: v.default_ns,
            container: v.container.clone(),
        }),
        (None, Some(s)) if !s.numbers.is_empty() && m.step.is_some() => Some(Media {
            kind: "image_sequence",
            tick_s: m.step_s().unwrap(),
            q: 0.0,
            pts: s.numbers.iter().map(|&n| n as i64).collect(),
            end: s.numbers.last().map(|&n| n as i64 + 1),
            durs: vec![],
            default_ns: None,
            container: "image_sequence".into(),
        }),
        _ => None,
    };

    // ---- telemetry ----
    let trc = tr.as_ref();
    let render = series(trc, &m, "render_frame");
    let capture = series(trc, &m, "capture_frame");
    let intent_rows = series(trc, &m, "intent_motion");
    let render_c = render.as_ref().map(|s| cadence_of(&s.times, STALL_FACTOR));
    let capture_c = capture.as_ref().map(|s| cadence_of(&s.times, CAPTURE_GAP_FACTOR));

    // ---- alignment ----
    let tick_s = media.as_ref().map_or(0.0, |md| md.tick_s * md.q);
    let anchors: Vec<Anchor> = m
        .anchors
        .iter()
        .enumerate()
        .map(|(i, a)| Anchor { engine_s: a.engine_s, media_s: a.media_pts_s, bound_s: a.uncertainty_s + tick_s, index: i })
        .collect();
    let al = if valid { align::align(&anchors) } else { Alignment::None };
    let fit: Option<&Fit> = match &al {
        Alignment::Fitted { fit, .. } => Some(fit),
        _ => None,
    };
    let mut alignment = align::report(&al, anchors.len(), tick_s * 2.0, m.clock == ClockKind::Wall);
    if !valid {
        alignment["status"] = json!("unknown");
        alignment["why"] = json!("the session is invalid: nothing is aligned");
    }

    // ---- expected period ----
    let mut nominals: Vec<Nominal> = vec![];
    let fit_ticks = media.as_ref().and_then(|md| constant_period(&md.pts, md.q));
    if let (Some(st), Mode::FixedOffscreen) = (m.step_s(), m.mode) {
        nominals.push(Nominal { source: "manifest_step", period_s: st, bound_s: 0.0, independent: true, note: "declared: one engine step per frame".into() });
    }
    // On the media clock: an engine period times the aligned rate, when the drift is material
    // (a tenth of a percent); below that the engine period is used as it is.
    let rate = fit.map_or(1.0, |f| f.b).clamp(0.0, f64::MAX);
    let rate = if (rate - 1.0).abs() > 1e-3 { rate } else { 1.0 };
    let telemetry_period = |s: &Series, c: &Cadence| -> Option<(f64, f64)> {
        let p = c.period?;
        let iv: Vec<f64> = s.times.windows(2).map(|w| w[1] - w[0]).filter(|d| *d < c.factor * p).collect();
        let spread = iv.iter().map(|d| (d - p).abs()).fold(0.0, f64::max);
        Some((p * rate, (spread * rate).min(p / 4.0)))
    };
    // The capture rows describe the recording's own cadence.
    if let (Some(s), Some(c)) = (&capture, &capture_c) {
        if let Some((p, b)) = telemetry_period(s, c) {
            nominals.push(Nominal {
                source: "capture_telemetry",
                period_s: p,
                bound_s: b,
                independent: true,
                note: format!(
                    "median interval of {} capture_frame rows{}",
                    s.times.len(),
                    if rate != 1.0 { ", at the aligned rate" } else { ", on the engine clock" }
                ),
            });
        }
    }
    // The render rows describe the application, not the recording: a recorder may keep every
    // second frame of a 60 Hz application. They give the media's period only as a whole multiple
    // that the media's own median interval confirms.
    let mut render_cadence = Value::Null;
    if let (Some(s), Some(c), Some(md)) = (&render, &render_c, &media) {
        if let Some((p, b)) = telemetry_period(s, c) {
            let mut iv: Vec<i64> = md.pts.windows(2).map(|w| w[1] - w[0]).filter(|&d| d > 0).collect();
            iv.sort_unstable();
            let med = iv.get(iv.len() / 2).map(|&d| d as f64 * md.tick_s);
            let k = med.map(|m| (m / p).round()).filter(|&k| k >= 1.0);
            let matched = med.zip(k).filter(|&(m, k)| (m - k * p).abs() <= 2.0 * md.q * md.tick_s + k * b + 1e-6 * m);
            render_cadence = json!({
                "period_s": r9(p), "rate_fps": r9(1.0 / p), "rows": s.times.len(),
                "media_median_interval_s": med.map(r9),
                "media_per_render": med.map(|m| r9(m / p)),
                "whole_multiple": matched.map(|(_, k)| k as u64),
                "subsampled": matched.is_some_and(|(_, k)| k >= 2.0),
                "note": "the recording may keep one frame in k of the application's; the render period is never the media's period on its own",
            });
            if let Some((_, k)) = matched {
                nominals.push(Nominal {
                    source: "render_telemetry_multiple",
                    period_s: k * p,
                    bound_s: k * b,
                    independent: true,
                    note: format!("{k} render periods ({} render_frame rows), matching the media's median interval", s.times.len()),
                });
            }
        }
    }
    if let Some(md) = &media {
        if let Some(dd) = md.default_ns {
            let tick_ns = (md.tick_s * 1e9).round() as u64;
            let rounded = tick_ns > 1 && dd % tick_ns == 0;
            nominals.push(Nominal {
                source: "matroska_default_duration",
                period_s: dd as f64 / 1e9,
                bound_s: if rounded { md.tick_s / 2.0 } else { 0.5e-9 },
                independent: false,
                note: if rounded { "a whole number of ticks: possibly rounded to the tick".into() } else { "stored rounded to the nanosecond".into() },
            });
        } else if md.container == "mp4" && md.durs.len() >= 2 {
            let mut h: std::collections::BTreeMap<i64, usize> = Default::default();
            for &d in &md.durs[..md.durs.len() - 1] {
                *h.entry(d).or_default() += 1;
            }
            let n = (md.durs.len() - 1) as f64;
            let (&d, &c) = h.iter().max_by_key(|(d, c)| (**c, **d)).unwrap();
            // Two neighbouring durations that both recur: a rate the timescale cannot hold.
            let alt = h.iter().filter(|(&k, &v)| (k - d).abs() == 1 && v as f64 >= 0.1 * n).map(|(&k, &v)| (k, v)).next();
            let (period, bound, note) = match alt {
                Some((k, v)) if (c as f64) >= 0.1 * n => (
                    ((d * c as i64 + k * v as i64) as f64 / (c + v) as f64) * md.tick_s,
                    md.tick_s / 2.0,
                    "two neighbouring sample durations: a rate rounded to the timescale",
                ),
                _ => (d as f64 * md.tick_s, 0.0, "the most common sample duration"),
            };
            if d > 0 {
                nominals.push(Nominal { source: "mp4_sample_duration", period_s: period, bound_s: bound, independent: false, note: note.into() });
            }
        }
    }
    let fit_range_s = fit_ticks.zip(media.as_ref()).map(|((lo, hi), md)| (lo * md.tick_s, hi * md.tick_s));
    let consistent_with_fit = |n: &Nominal| fit_range_s.is_none_or(|(lo, hi)| n.period_s + n.bound_s >= lo - 1e-12 && n.period_s - n.bound_s <= hi + 1e-12);
    // Gaps are counted only when one constant rate at the expected period cannot explain the
    // timestamps: otherwise every interval is that rate, rounded.
    let classify = |n: &Nominal| fit_range_s.is_none() || !consistent_with_fit(n);
    // A container period (Matroska DefaultDuration, the MP4 sample durations) is written by the
    // muxer, not measured: on timestamps that fit no constant rate it may be a nominal rate of a
    // variable-rate file, so it is used only when a constant rate confirms it. Otherwise what it
    // would imply is listed as ambiguous, never as missing frames.
    let confirmed = |n: &Nominal| fit_range_s.is_some() && consistent_with_fit(n);
    let expected: Option<Expected> = if let Some(n) = nominals.iter().find(|n| n.independent) {
        Some(Expected { period_s: n.period_s, bound_s: n.bound_s, source: n.source, classify: classify(n) })
    } else if let Some(n) = nominals.iter().find(|n| confirmed(n)) {
        Some(Expected { period_s: n.period_s, bound_s: n.bound_s, source: n.source, classify: classify(n) })
    } else if let Some((lo, hi)) = fit_range_s {
        Some(Expected { period_s: (lo + hi) / 2.0, bound_s: (hi - lo) / 2.0, source: "timestamps_constant_rate", classify: false })
    } else {
        None
    };

    // ---- pixels ----
    let mut repeat: Value;
    let mut holds: Vec<(usize, usize)> = vec![];
    let mut holds_total = 0u64;
    let mut events: Option<crate::repeats::Pending> = None;
    if o.timing_only {
        repeat = json!({"status": "not_measured", "why": "--timing-only"});
    } else if let (Some(p), Some(v)) = (&media_path, &video) {
        // A decoding limit makes the pixel evidence unknown; an output failure fails the command.
        match pixel_evidence(p, v.frames.len(), &req)? {
            Pixels::Measured(d, runs, e) => {
                holds_total = d["exact_adjacent"]["runs_total"].as_u64().unwrap_or(0);
                holds = runs;
                repeat = d;
                events = Some(e);
            }
            Pixels::Unknown(why) => {
                repeat = json!({"status": "unknown", "why": why});
            }
        }
    } else if sequence.is_some() {
        repeat = json!({"status": "unknown", "why": "image sequences are read by their file numbers only; their pictures are not compared in this version"});
    } else {
        repeat = json!({"status": "unknown", "why": "no media"});
    }
    // Requested events that no picture comparison produced: said so, and no file is touched.
    if o.events.is_some() && events.is_none() {
        repeat["events_written"] = json!(false);
        repeat["events_why"] = json!(format!(
            "no events were produced ({}); the --repeat-events file was not written and an existing one is unchanged",
            repeat["why"].as_str().unwrap_or("pictures not compared")
        ));
    }

    // ---- observations ----
    let mut obs = Map::new();
    let mut gaps: Vec<Gap> = vec![];
    let mut alt_gaps: Vec<(Gap, &'static str)> = vec![];
    if let Some(md) = &media {
        let mut hist: std::collections::BTreeMap<i64, u64> = Default::default();
        for w in md.pts.windows(2) {
            *hist.entry(w[1] - w[0]).or_default() += 1;
        }
        let mut top: Vec<(i64, u64)> = hist.iter().map(|(&k, &v)| (k, v)).collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut off_grid = Value::Null;
        let dup;
        if let Some(e) = expected.as_ref().filter(|e| e.classify) {
            let (g, og, d) = classify_intervals(md, e);
            gaps = g;
            off_grid = json!(og);
            dup = d;
        } else {
            dup = md.pts.windows(2).filter(|w| w[1] == w[0]).count() as u64;
        }
        // A container period that the timestamps contradict, or that no constant rate confirms
        // while nothing independent gives the period: what it would imply, as ambiguous.
        let unconfirmed_basis = expected.is_none();
        for n in nominals.iter().filter(|n| !n.independent && (!consistent_with_fit(n) || (unconfirmed_basis && !confirmed(n)))) {
            let (g, _, _) = classify_intervals(md, &Expected { period_s: n.period_s, bound_s: n.bound_s, source: n.source, classify: true });
            alt_gaps.extend(g.into_iter().map(|g| (g, n.source)));
        }
        let rates: Vec<f64> =
            fit_range_s.map(|(lo, hi)| RATES.iter().copied().filter(|r| 1.0 / r >= lo - 1e-12 && 1.0 / r <= hi + 1e-12).collect()).unwrap_or_default();
        obs.insert(
            "timing".into(),
            json!({
                "kind": md.kind,
                "container": md.container,
                "tick_s": md.tick_s,
                "frames": md.pts.len(),
                "first_pts": md.pts[0],
                "first_pts_s": r9(md.abs_s(md.pts[0])),
                "end_s": md.end.map(|e| r9(md.abs_s(e))),
                "quantization": {"per_timestamp_ticks": md.q, "interval_ticks": 2.0 * md.q,
                    "assumption": if md.q > 0.0 { "each stored time is the true time rounded to the tick: an interval is within one tick of the true one" } else { "image numbers are exact indices of the fixed step" }},
                "intervals": {
                    "min_ticks": hist.keys().next(), "max_ticks": hist.keys().next_back(), "distinct": hist.len(),
                    "most_common": top.iter().take(16).map(|&(d, c)| json!({"ticks": d, "s": r9(d as f64 * md.tick_s), "count": c})).collect::<Vec<_>>(),
                    "within_one_tick": hist.keys().next().zip(hist.keys().next_back()).map(|(a, b)| b - a <= 1),
                    "duplicate_timestamps": dup,
                    "off_grid": off_grid,
                },
                "render_cadence": render_cadence,
                "constant_rate": match fit_range_s {
                    Some((lo, hi)) => json!({"status": "consistent", "period_s": [r9(lo), r9(hi)], "rate_fps": [json!(r9(1.0 / hi)), if lo > 0.0 { json!(r9(1.0 / lo)) } else { Value::Null }], "standard_rates_admitted": rates}),
                    None if md.pts.len() < 3 => json!({"status": "too_few_frames"}),
                    None => json!({"status": "inconsistent", "why": "no single constant rate explains every timestamp within its quantization: variable spacing or missing frames"}),
                },
                "expected_period": {
                    "candidates": nominals.iter().map(|n| json!({"source": n.source, "period_s": r9(n.period_s), "bound_s": r9(n.bound_s), "rate_fps": r9(1.0 / n.period_s),
                        "independent_of_timestamps": n.independent, "consistent_with_timestamps": consistent_with_fit(n), "note": n.note})).collect::<Vec<_>>(),
                    "used": expected.as_ref().map(|e| json!({"source": e.source, "period_s": r9(e.period_s), "bound_s": r9(e.bound_s), "gaps_counted": e.classify})),
                    "why_none": if expected.is_none() {
                        if nominals.is_empty() {
                            json!("no declared step, no capture or render telemetry, no container period and no constant rate: gaps cannot be counted")
                        } else {
                            json!("no declared step and no capture or render telemetry; the container's nominal period is not confirmed by a constant rate: gaps cannot be counted (see timing_gaps.ambiguous_against_container)")
                        }
                    } else {
                        Value::Null
                    },
                },
            }),
        );
        let gap_json = |g: &Gap| {
            json!({
                "status": g.status,
                "frames": [g.pos, g.pos + 1],
                "pts": [md.pts[g.pos], md.pts[g.pos + 1]],
                "start_s": r9(md.s(md.pts[g.pos])), "end_s": r9(md.s(md.pts[g.pos + 1])),
                "interval_ticks": g.ticks,
                "missing_frames": [g.missing.0, g.missing.1],
            })
        };
        let certain: Vec<&Gap> = gaps.iter().filter(|g| g.status == "gap").collect();
        let possible: Vec<&Gap> = gaps.iter().filter(|g| g.status == "possible_gap").collect();
        obs.insert(
            "timing_gaps".into(),
            json!({
                "basis": expected.as_ref().map(|e| if e.classify { format!("against the expected period from {}", e.source) } else { "none counted: one constant rate at the expected period explains every timestamp".into() }),
                "threshold": format!("frames on a grid of the expected period: an interval is n periods within the quantization; off the grid, at least {GAP_FACTOR} periods"),
                "gaps_total": certain.len(), "missing_frames_min": certain.iter().map(|g| g.missing.0).sum::<u64>(), "missing_frames_max": certain.iter().map(|g| g.missing.1).sum::<u64>(),
                "possible_total": possible.len(),
                "gaps": certain.iter().take(LISTED).map(|g| gap_json(g)).collect::<Vec<_>>(),
                "possible": possible.iter().take(LISTED).map(|g| gap_json(g)).collect::<Vec<_>>(),
                "ambiguous_against_container": {
                    "total": alt_gaps.len(),
                    "note": if fit_range_s.is_some() {
                        "intervals that would span missing frames at a container period the timestamps contradict: the timestamps also fit one constant rate"
                    } else {
                        "intervals that would span missing frames at the container's nominal period: the timestamps fit no constant rate and the container's period is written by the muxer, not measured, so these are conditional counts, not missing frames"
                    },
                    "listed": alt_gaps.iter().take(LISTED).map(|(g, src)| { let mut v = gap_json(g); v["period_source"] = json!(src); v }).collect::<Vec<_>>(),
                },
            }),
        );
        if !holds.is_empty() || holds_total > 0 {
            let hold_json: Vec<Value> = holds
                .iter()
                .take(LISTED)
                .map(|&(s, e)| {
                    let a = md.pts[s - 1];
                    let b = if e < md.pts.len() { md.pts[e] } else { md.end.unwrap_or(md.pts[e - 1]) };
                    let d = (b - a) as f64 * md.tick_s;
                    json!({"frame_range": [s, e], "previous_frame": s - 1, "start_s": r9(md.s(a)), "end_s": r9(md.s(b)), "duration_s": r9(d), "pause": d >= PAUSE_S})
                })
                .collect();
            let pauses = holds
                .iter()
                .filter(|&&(s, e)| {
                    let b = if e < md.pts.len() { md.pts[e] } else { md.end.unwrap_or(md.pts[e - 1]) };
                    (b - md.pts[s - 1]) as f64 * md.tick_s >= PAUSE_S
                })
                .count();
            obs.insert("holds".into(), json!({"basis": "exact adjacent copies of the decoded samples", "pause_threshold_s": PAUSE_S, "holds_total": holds_total, "pauses_total": pauses, "holds": hold_json}));
        }
    }

    // ---- attribution ----
    let trace_complete = vr["trace"]["complete"] == json!(true);
    let intent = IntentModel {
        explicit: intent_rows.as_ref().map(|s| s.times.iter().zip(&s.values).map(|(&t, v)| (t, v.map(|x| x != 0.0))).collect()),
        runs: tr
            .as_ref()
            .map(|t| t.runs.iter().filter_map(|r| Some((engine_s(r.start?.f, r.start?.t, &m)?, engine_s(r.end?.f, r.end?.t, &m)?))).collect())
            .unwrap_or_default(),
        runs_complete: trace_complete && valid && m.animations.is_some(),
        end: tr.as_ref().and_then(|t| t.last_t.or_else(|| Some(t.last_f? as f64 * m.step_s()?))),
    };
    let mut attributed: Vec<Value> = vec![];
    let mut counts: std::collections::BTreeMap<&'static str, u64> = Default::default();
    let mut not_attributed = 0u64;
    // Timing gaps, as media intervals: a mapping is never extrapolated across one.
    let breaks: Vec<(f64, f64)> =
        media.as_ref().map(|md| gaps.iter().map(|g| (md.abs_s(md.pts[g.pos]), md.abs_s(md.pts[g.pos + 1]))).collect()).unwrap_or_default();
    if let Some(md) = &media {
        let mut events: Vec<(&'static str, usize, usize, i64, i64, Option<(u64, u64)>, &'static str)> = vec![];
        for g in &gaps {
            events.push(("timing_gap", g.pos, g.pos + 1, md.pts[g.pos], md.pts[g.pos + 1], Some(g.missing), g.status));
        }
        for &(s, e) in &holds {
            let b = if e < md.pts.len() { md.pts[e] } else { md.end.unwrap_or(md.pts[e - 1]) };
            events.push(("hold", s, e, md.pts[s - 1], b, None, "exact copies"));
        }
        events.sort_by_key(|x| (x.3, x.1));
        for (kind, a, b, pa, pb, missing, status) in events {
            if attributed.len() >= MAX_ATTRIBUTED {
                not_attributed += 1;
                continue;
            }
            let (ms, me) = (md.abs_s(pa), md.abs_s(pb));
            let mut v = json!({"observation": kind, "status": status, "frames": [a, b], "start_s": r9(md.s(pa)), "end_s": r9(md.s(pb))});
            if let Some(x) = missing {
                v["missing_frames"] = json!([x.0, x.1]);
            }
            let (cause, why, ev) = attribute(kind, (ms, me), &m, live, valid, bare, fit, &intent, &render, &render_c, &capture, &capture_c, &breaks);
            *counts.entry(cause).or_default() += 1;
            v["cause"] = json!(cause);
            v["why"] = json!(why);
            v["evidence"] = ev;
            attributed.push(v);
        }
    }
    let attribution = json!({
        "rules": {
            "intentional_hold": "intent says hold over the event",
            "app_stall": "intent says motion, the render rows stop across the event's core, on a live clock",
            "recorder_gap": "the render rows continue across the event, and the capture rows stop (or, for a timing gap, the media has no frame there)",
            "unknown": "anything else; pixels alone never settle a cause",
        },
        "totals": counts,
        "not_attributed": not_attributed,
        "events": attributed,
    });

    // ---- coverage ----
    let engine_span: Option<(f64, f64)> = tr.as_ref().and_then(|t| {
        let a = t.first_t.or_else(|| Some(t.first_f? as f64 * m.step_s()?))?;
        let b = t.last_t.or_else(|| Some((t.last_f? + 1) as f64 * m.step_s()?))?;
        Some((a, b))
    });
    let coverage = coverage_json(media.as_ref(), engine_span, fit, &gaps, expected.as_ref());

    // ---- clock quality ----
    let span_s = media.as_ref().map(|md| md.abs_s(md.end.unwrap_or(*md.pts.last().unwrap())) - md.abs_s(md.pts[0]));
    let sync = match (&al, span_s) {
        (Alignment::Fitted { fit, rejected, omitted }, Some(span)) => {
            let lo = if fit.b_lo <= 1.0 && fit.b_hi >= 1.0 { 0.0 } else { (fit.b_lo - 1.0).abs().min((fit.b_hi - 1.0).abs()) * span };
            let hi = (fit.b_lo - 1.0).abs().max((fit.b_hi - 1.0).abs()) * span;
            let worst = fit.residuals().iter().map(|r| r.1.abs()).fold(0.0, f64::max);
            json!({
                "status": if !rejected.is_empty() || !omitted.inconsistent.is_empty() || lo > SYNC_S { "detected" } else if hi <= SYNC_S { "none_detected" } else { "possible" },
                "threshold_s": SYNC_S,
                "drift_over_media_s": [r9(lo), r9(hi)],
                "max_abs_residual_s": r9(worst),
                "why": if !rejected.is_empty() || !omitted.inconsistent.is_empty() { "an anchor lies beyond its bound from the others: the clocks jumped apart there" } else { "the drift bounds over the media's span" },
            })
        }
        (Alignment::Contradictory { reason, .. }, _) => json!({"status": "detected", "threshold_s": SYNC_S, "why": reason}),
        _ => json!({"status": "unknown", "threshold_s": SYNC_S, "why": "drift needs at least two consistent anchors"}),
    };
    let render_json = |s: &Option<Series>, c: &Option<Cadence>, what: &str| -> Value {
        match (s, c) {
            (Some(s), Some(c)) => json!({
                "channel": s.channel, "source": s.source, "rows": s.times.len(), "unplaced_rows": s.unplaced,
                "period_s": c.period.map(r9), "threshold": format!("an interval of at least {} periods", c.factor),
                "long_intervals_total": c.long.len(),
                "long_intervals": c.long.iter().take(LISTED).map(|&(k, d)| json!({"engine_s": [r9(s.times[k]), r9(s.times[k + 1])], "duration_s": r9(d)})).collect::<Vec<_>>(),
                "clock": m.clock.name(),
            }),
            _ => json!({"status": "absent", "why": format!("no telemetry channel with role {what}")}),
        }
    };
    let telemetry = json!({
        "render_frame": render_json(&render, &render_c, "render_frame"),
        "capture_frame": render_json(&capture, &capture_c, "capture_frame"),
        "intent_motion": match &intent_rows { Some(s) => json!({"channel": s.channel, "rows": s.times.len()}), None => json!({"status": "absent", "fallback": "animation runs"}) },
        "values_dropped": tr.as_ref().map(|t| t.samples_dropped),
    });
    if m.mode == Mode::FixedOffscreen && render.is_some() {
        notes.push("render rows on a simulation clock show authored frames, not realtime presentation: no stall is attributed".into());
    }
    let claims = json!({
        "interactive_performance": match m.mode {
            Mode::FixedOffscreen => "not_supported: a fixed simulation step cannot establish realtime device performance",
            _ if render.is_some() && live => "render cadence measured from render_frame rows on the live engine clock",
            _ => "unknown: no render telemetry on a live clock",
        },
        "causality": "a cause is given only where independent intent, render and capture evidence agree; pixels alone never establish one",
        "dropped_frames": "counted against an expected period only; an interval that quantization can explain is a possible gap, never a drop",
    });
    let report = json!({
        "retina_motion": SCHEMA,
        "report": "cadence",
        "report_version": REPORT_VERSION,
        "preview": "development preview of Retina Motion RM-02; not part of a release",
        "command": "motion cadence",
        "session_valid": valid,
        "validation": {"errors": vr["issue_counts"]["errors"], "warnings": vr["issue_counts"]["warnings"],
            "error_codes": vr["errors"].as_array().map(|a| a.iter().filter_map(|e| e["code"].as_str()).collect::<std::collections::BTreeSet<_>>()).unwrap_or_default()},
        "input": vr["input"],
        "mode": m.mode.name(),
        "clock": vr["clock"],
        "thresholds": {"gap_factor": GAP_FACTOR, "stall_factor": STALL_FACTOR, "capture_gap_factor": CAPTURE_GAP_FACTOR, "pause_s": PAUSE_S,
            "sync_s": SYNC_S, "min_telemetry_rows": MIN_ROWS, "listed": LISTED, "near_identical_max_score": crate::repeats::NEAR_MAX},
        "observations": obs,
        "repeat_details": repeat,
        "alignment": alignment,
        "clock_quality": {"drift": alignment["drift"].clone(), "loss_of_sync": sync},
        "capture_coverage": coverage,
        "telemetry": telemetry,
        "attribution": attribution,
        "claims": claims,
        "notes": notes,
        "errors": vr["errors"],
        "warnings": vr["warnings"],
    });
    if let Some(e) = events {
        e.commit()?;
    }
    Ok((report, valid))
}

/// The pixel evidence of a video, or why there is none.
enum Pixels {
    /// The shared repeat details, every exact run (up to [`MAX_HOLDS`]), the pending event file.
    Measured(Value, Vec<(usize, usize)>, crate::repeats::Pending),
    Unknown(String),
}

fn pixel_evidence(path: &std::path::Path, frames: usize, req: &crate::repeats::Request) -> Result<Pixels> {
    let mut v = match crate::media::decode::Video::open(path) {
        Ok(v) => v,
        Err(e) => return Ok(Pixels::Unknown(format!("the video could not be opened for decoding: {e:#}"))),
    };
    if v.frames() != frames {
        return Ok(Pixels::Unknown(format!("the decoder sees {} frames and the timestamps {frames}", v.frames())));
    }
    crate::repeats::prepare(&mut v);
    let (src, _) = crate::video::source_of(&v, path);
    let (mut col, pending) = req.collector(&src, (0, src.frames()), "full")?;
    col.keep_exact_runs(MAX_HOLDS);
    let (w, h) = crate::fast::scan_size(&src);
    let hash = col.wants_hash();
    let mut prev: Option<crate::media::frame::Yuv> = None;
    let decoded = crate::video::decode_yuv_tapped(
        &v,
        w,
        h,
        (0, src.frames()),
        crate::video::native_bytes(&v),
        |n| crate::repeats::native_of(n, hash),
        |k, y, native| {
            let s = prev.as_ref().map_or(0.0, |p| crate::fast::frame_differences([&p.y, &p.u, &p.v], [&y.y, &y.u, &y.v]).1);
            col.push(k, s, native);
            prev = Some(y);
        },
    );
    // Writing the events can fail here (exit status 1), whatever the decoding did.
    let (d, runs) = col.finish_with_runs(src.frames())?;
    match decoded {
        Ok(_) => Ok(Pixels::Measured(d, runs, pending)),
        // The pending event file is dropped (removed): the destination keeps what it had.
        Err(e) => Ok(Pixels::Unknown(format!("the video could not be decoded: {e:#}"))),
    }
}

#[allow(clippy::too_many_arguments)]
fn attribute(
    kind: &str,
    media: (f64, f64),
    m: &Manifest,
    live: bool,
    valid: bool,
    bare: bool,
    fit: Option<&Fit>,
    intent: &IntentModel,
    render: &Option<Series>,
    render_c: &Option<Cadence>,
    capture: &Option<Series>,
    capture_c: &Option<Cadence>,
    breaks: &[(f64, f64)],
) -> (&'static str, String, Value) {
    if bare {
        return ("unknown", "a video alone: pixels and timestamps cannot establish a cause".into(), json!({}));
    }
    if !valid {
        return ("unknown", "the session is invalid: nothing is attributed".into(), json!({}));
    }
    let Some(fit) = fit else {
        return (
            "unknown",
            "engine time is not aligned to the media (two consistent anchors are needed): telemetry cannot be placed on the event".into(),
            json!({}),
        );
    };
    // Outside the anchors, the line is extrapolated: not across a timing gap, where the clocks
    // may have been cut.
    let amin = fit.anchors.iter().map(|a| a.media_s).fold(f64::INFINITY, f64::min);
    let amax = fit.anchors.iter().map(|a| a.media_s).fold(f64::NEG_INFINITY, f64::max);
    let across = |x: f64, y: f64| breaks.iter().any(|&(g0, g1)| g0 >= x.min(y) && g1 <= x.max(y));
    if (media.0 < amin && across(media.0, amin)) || (media.1 > amax && across(amax, media.1)) {
        return ("unknown", "the event lies beyond the anchors, past a timing gap: the alignment is not extrapolated across it".into(), json!({}));
    }
    let (a_lo, a_hi) = engine_range(fit, media.0);
    let (b_lo, b_hi) = engine_range(fit, media.1);
    let outer = (a_lo, b_hi);
    let core = (a_hi < b_lo).then_some((a_hi, b_lo));
    let mut ev = json!({
        "engine_s": {"outer": [r9(outer.0), r9(outer.1)], "core": core.map(|c| json!([r9(c.0), r9(c.1)]))},
    });
    let (it, isrc) = intent.over(outer);
    ev["intent"] = intent_json(it, isrc);
    let rd = match (render, render_c) {
        (Some(s), Some(c)) => channel_over(&s.times, c, outer, core),
        _ => Ev::Unknown("no render_frame telemetry"),
    };
    let cp = match (capture, capture_c) {
        (Some(s), Some(c)) => channel_over(&s.times, c, outer, core),
        _ => Ev::Unknown("no capture_frame telemetry"),
    };
    ev["render"] = ev_json(rd, render.as_ref().map_or("none", |s| s.channel.as_str()));
    ev["capture"] = ev_json(cp, capture.as_ref().map_or("none", |s| s.channel.as_str()));
    if core.is_none() {
        ev["alignment_note"] = json!("the alignment bound is wider than the event: the event has no certain core");
    }
    // A timing gap is itself evidence that the media lacks frames there.
    let fixed = m.mode == Mode::FixedOffscreen;
    let (cause, why): (&'static str, String) = if kind == "timing_gap" {
        // Missing timestamps: an intended hold cannot explain them; the channels decide.
        match (rd, cp, it) {
            (Ev::Continuous, Ev::Interrupted, _) => ("recorder_gap", "the application kept rendering while the recorder's capture rows stopped".into()),
            (Ev::Continuous, Ev::Unknown(_), _) => {
                ("recorder_gap", "the application kept rendering while the media has no frame for this interval (counted at the media's own period)".into())
            }
            (Ev::Continuous, Ev::Continuous, _) => {
                ("unknown", "the capture rows continue but the media has no frame here: the recorder's rows and the media disagree".into())
            }
            (Ev::Interrupted, _, _) if fixed => ("unknown", "render rows stop on a simulation clock: a fixed step cannot establish a realtime stall".into()),
            (Ev::Interrupted, _, Intent::Motion) if live => ("app_stall", "motion was intended and the application stopped rendering across the gap".into()),
            (Ev::Interrupted, _, Intent::Hold) => {
                ("unknown", "the application stopped rendering during an intended hold; an intended hold does not explain missing timestamps".into())
            }
            (Ev::Interrupted, _, Intent::Motion) => ("unknown", "render rows stop, but the clock is not a live clock".into()),
            (Ev::Interrupted, _, Intent::Unknown(w)) => ("unknown", format!("render rows stop and the intent is unknown ({w})")),
            (Ev::Interrupted, _, Intent::Mixed) => ("unknown", "render rows stop and the intent changes during the gap".into()),
            (Ev::Unknown(w), _, _) => ("unknown", format!("render evidence unknown ({w})")),
        }
    } else {
        // Repeated pictures.
        match (it, rd, cp) {
            (Intent::Hold, _, Ev::Interrupted) => {
                ("unknown", "a hold was intended, but the recorder's capture rows also stop: the repeated pictures may be recorder copies".into())
            }
            (Intent::Hold, _, _) => ("intentional_hold", "the intent rows say hold over the whole event".into()),
            (Intent::Motion, Ev::Interrupted, _) if fixed => {
                ("unknown", "render rows stop on a simulation clock: a fixed step cannot establish a realtime stall".into())
            }
            (Intent::Motion, Ev::Interrupted, Ev::Interrupted) => ("unknown", "both the render rows and the capture rows stop across the hold".into()),
            (Intent::Motion, Ev::Interrupted, _) if live => ("app_stall", "motion was intended and the application stopped rendering across the hold".into()),
            (Intent::Motion, Ev::Interrupted, _) => ("unknown", "render rows stop, but the clock is not a live clock".into()),
            (Intent::Motion | Intent::Unknown(_) | Intent::Mixed, Ev::Continuous, Ev::Interrupted) => {
                ("recorder_gap", "the application kept rendering while the recorder's capture rows stopped: the recorder repeated its last frame".into())
            }
            (_, Ev::Continuous, _) => (
                "unknown",
                "the application kept rendering and the picture repeats; without a capture gap, unchanged content and recorder copies cannot be told apart"
                    .into(),
            ),
            (Intent::Unknown(w), _, _) => ("unknown", format!("intent unknown ({w})")),
            (Intent::Mixed, _, _) => ("unknown", "intent changes during the event".into()),
            (_, Ev::Unknown(w), _) => ("unknown", format!("render evidence unknown ({w})")),
        }
    };
    (cause, why, ev)
}

fn coverage_json(media: Option<&Media>, engine: Option<(f64, f64)>, fit: Option<&Fit>, gaps: &[Gap], expected: Option<&Expected>) -> Value {
    let Some(md) = media else {
        return json!({"status": "unknown", "why": "no media"});
    };
    let m0 = md.abs_s(md.pts[0]);
    let m1 = md.abs_s(md.end.unwrap_or(*md.pts.last().unwrap()));
    // Without an expected period, missing frames cannot be counted: the time they would take
    // is unknown, and so is the covered fraction.
    let inner: Option<(f64, f64)> = expected.map(|e| {
        let lo: f64 = gaps.iter().filter(|g| g.status == "gap").map(|g| g.missing.0 as f64 * e.period_s).sum();
        let hi: f64 = gaps.iter().map(|g| g.missing.1 as f64 * e.period_s).sum();
        (lo, hi)
    });
    let mut v = json!({
        "media_s": [r9(m0), r9(m1)],
        "missing_inside_media_s": inner.map(|(lo, hi)| json!([r9(lo), r9(hi)])),
        "engine_s": engine.map(|(a, b)| json!([r9(a), r9(b)])),
    });
    match (engine, fit) {
        (Some((e0, e1)), Some(f)) if e1 > e0 => {
            let (_, a_lo, a_hi) = f.map(e0);
            let (_, b_lo, b_hi) = f.map(e1);
            // Uncovered time at the head and tail of the engine's span, as bounds.
            let head = ((m0 - a_hi).max(0.0), (m0 - a_lo).max(0.0));
            let tail = ((b_lo - m1).max(0.0), (b_hi - m1).max(0.0));
            let span = (b_lo - a_hi, b_hi - a_lo);
            let (s0, s1) = f.span();
            v["extrapolated"] = json!(e0 < s0 || e1 > s1);
            v["engine_on_media_s"] = json!([[r9(a_lo), r9(a_hi)], [r9(b_lo), r9(b_hi)]]);
            v["uncovered_head_s"] = json!([r9(head.0), r9(head.1)]);
            v["uncovered_tail_s"] = json!([r9(tail.0), r9(tail.1)]);
            let Some((inner_lo, inner_hi)) = inner else {
                v["status"] = json!("partial");
                v["covered_fraction"] = Value::Null;
                v["why"] = json!(
                    "no expected period: frames missing inside the media cannot be counted, so the covered fraction is unknown; the head and tail are measured"
                );
                return v;
            };
            let covered_lo = (span.0 - head.1 - tail.1 - inner_hi).max(0.0);
            let covered_hi = (span.1 - head.0 - tail.0 - inner_lo).max(0.0);
            v["status"] = json!("measured");
            v["covered_fraction"] = json!([r9((covered_lo / span.1.max(1e-12)).min(1.0)), r9((covered_hi / span.0.max(1e-12)).min(1.0))]);
        }
        (Some(_), None) => {
            v["status"] = json!("unknown");
            v["why"] = json!("the engine's span cannot be placed on the media without an alignment");
        }
        _ => {
            v["status"] = json!("unknown");
            v["why"] = json!("no engine span: no trace with times");
        }
    }
    v
}

/// A short plain-text summary.
pub fn text(r: &Value) -> String {
    let mut s = String::new();
    s += &format!("cadence ({}, session {})\n", r["mode"].as_str().unwrap_or("?"), if r["session_valid"] == json!(true) { "valid" } else { "INVALID" });
    let t = &r["observations"]["timing"];
    if t.is_object() {
        s += &format!(
            "  media: {} frames, tick {} s, constant rate {}\n",
            t["frames"],
            t["tick_s"],
            match t["constant_rate"]["status"].as_str() {
                Some("consistent") => format!("{}..{} fps", t["constant_rate"]["rate_fps"][0], t["constant_rate"]["rate_fps"][1]),
                Some(x) => x.to_string(),
                None => "?".into(),
            }
        );
        let u = &t["expected_period"]["used"];
        s += &format!(
            "  expected period: {}\n",
            if u.is_object() { format!("{} s from {}", u["period_s"], u["source"].as_str().unwrap_or("?")) } else { "unknown".into() }
        );
    }
    let g = &r["observations"]["timing_gaps"];
    if g.is_object() {
        s += &format!(
            "  timing gaps: {} ({}..{} missing frames), {} possible within quantization, {} ambiguous against the container\n",
            g["gaps_total"], g["missing_frames_min"], g["missing_frames_max"], g["possible_total"], g["ambiguous_against_container"]["total"]
        );
    }
    let h = &r["observations"]["holds"];
    if h.is_object() {
        s += &format!("  holds (exact copies): {}, pauses: {}\n", h["holds_total"], h["pauses_total"]);
    }
    let a = &r["alignment"];
    s += &format!("  alignment: {} (confidence {})", a["status"].as_str().unwrap_or("?"), a["confidence"].as_str().unwrap_or("?"));
    if a["drift"]["ppm"].is_number() {
        s += &format!(", drift {} ppm [{}, {}]", a["drift"]["ppm"], a["drift"]["ppm_low"], a["drift"]["ppm_high"]);
    }
    s += "\n";
    s += &format!("  loss of sync: {}\n", r["clock_quality"]["loss_of_sync"]["status"].as_str().unwrap_or("?"));
    let c = &r["capture_coverage"];
    s += &format!(
        "  capture coverage: {}{}\n",
        c["status"].as_str().unwrap_or("?"),
        if c["covered_fraction"].is_array() { format!(" {}..{}", c["covered_fraction"][0], c["covered_fraction"][1]) } else { String::new() }
    );
    for e in r["attribution"]["events"].as_array().into_iter().flatten().take(20) {
        s += &format!(
            "  {} frames {}..{} ({}..{} s): {} ({})\n",
            e["observation"].as_str().unwrap_or("?"),
            e["frames"][0],
            e["frames"][1],
            e["start_s"],
            e["end_s"],
            e["cause"].as_str().unwrap_or("?"),
            e["why"].as_str().unwrap_or("")
        );
    }
    let n = r["attribution"]["events"].as_array().map_or(0, |a| a.len());
    if n > 20 {
        s += &format!("  ... {} more (see --json)\n", n - 20);
    }
    for e in r["errors"].as_array().into_iter().flatten() {
        s += &format!("  error {}: {}\n", e["code"].as_str().unwrap_or(""), e["message"].as_str().unwrap_or(""));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_constant_rate_fit_is_exact() {
        // 30 fps on a 30 Hz clock: exactly one tick.
        let pts: Vec<i64> = (0..60).collect();
        let (lo, hi) = constant_period(&pts, 0.5).unwrap();
        assert!(lo <= 1.0 && hi >= 1.0 && hi - lo < 0.05, "{lo} {hi}");
        // 24 fps rounded to a 30 Hz clock: 1, 1, 2, 1 ... ticks, explained by 1.25.
        let pts: Vec<i64> = (0..96).map(|k| (k as f64 * 1.25).round() as i64).collect();
        let (lo, hi) = constant_period(&pts, 0.5).unwrap();
        assert!(lo <= 1.25 && hi >= 1.25 && !(lo..=hi).contains(&1.0), "{lo} {hi}");
        // One interval of 2 ticks among 59 of 1: a constant rate slightly below 30 fps also
        // explains it, exactly 30 fps does not.
        let mut pts: Vec<i64> = (0..60).collect();
        for p in pts.iter_mut().skip(30) {
            *p += 1;
        }
        let (lo, hi) = constant_period(&pts, 0.5).unwrap();
        assert!(lo > 1.0 && hi < 1.05, "{lo} {hi}");
        // 30 fps with irregular drops: no constant rate.
        let mut pts: Vec<i64> = (0..60).collect();
        for (k, p) in pts.iter_mut().enumerate() {
            *p += if k >= 10 { 1 } else { 0 } + if k >= 12 { 1 } else { 0 } + if k >= 50 { 3 } else { 0 };
        }
        assert!(constant_period(&pts, 0.5).is_none());
    }

    #[test]
    fn gaps_are_not_inferred_from_rounding() {
        let md =
            |pts: Vec<i64>, tick: f64| Media { kind: "video", tick_s: tick, q: 0.5, pts, end: None, durs: vec![], default_ns: None, container: "mkv".into() };
        let e = Expected { period_s: 1.0 / 30.0, bound_s: 0.0, source: "x", classify: true };
        // 30 fps at 1 ms ticks: 33 and 34 ms are regular; 67 ms spans one missing frame.
        let pts: Vec<i64> = vec![0, 33, 67, 100, 167, 200];
        let (g, og, _) = classify_intervals(&md(pts, 0.001), &e);
        assert_eq!(og, 0);
        assert_eq!(g.len(), 1);
        assert_eq!((g[0].pos, g[0].missing, g[0].status), (3, (1, 1), "gap"));
        // At 30 ticks a second and exactly 30 fps every stored interval is exact: 2 ticks is
        // one missing frame, 1 tick none.
        let (g, _, _) = classify_intervals(&md(vec![0, 1, 2, 4, 5], 1.0 / 30.0), &e);
        assert_eq!((g.len(), g[0].status, g[0].missing), (1, "gap", (1, 1)));
        // At 24 fps on that clock, 2 ticks may be one period rounded (1.25 ticks) or two.
        let e24 = Expected { period_s: 1.0 / 24.0, bound_s: 0.0, source: "x", classify: true };
        let (g, _, _) = classify_intervals(&md(vec![0, 1, 2, 4, 5], 1.0 / 30.0), &e24);
        assert_eq!((g.len(), g[0].status, g[0].missing), (1, "possible_gap", (0, 1)));
    }
}
