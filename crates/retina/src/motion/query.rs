//! `retina motion query` (RM-05): evidence for chosen moments of an indexed recording, within an
//! image budget and a byte budget, from the index ([`super::index`]) and a decode of only the
//! frames shown.
//!
//! A query does four things, timed apart:
//!
//! 1. **Input validation**: it finds the session's files (no trace or media is parsed) and reads
//!    them once for their SHA-256.
//! 2. **Index read**: it reads the index, checks its length, hash, fields and references, and
//!    compares the sources, the analysis settings and the versions. A missing, stale, partial,
//!    corrupt or incompatible index is refused (exit status 4) unless `--reindex` rebuilds it.
//! 3. **Decoding**: on the CPU, only the frames of the chosen evidence, each from the key
//!    picture before it (the decoder's own plan); never the whole video for a local window.
//! 4. **Detector work**: none. Every alert, transition, region box and action time comes from
//!    the index.
//!
//! Moments are chosen by time (`--window`, `--frames`), by action (a marker's name or an
//! input's target, with `--occurrence` and a relative window), by animation (`--animation`,
//! `--instance` with a typed run id), by object or by region. Each moment keeps its own key:
//! repeated and overlapping runs are never merged. Evidence is chosen in a fixed order:
//! explicit critical windows (protected), a small overview, then images reserved for transitions
//! that raised no alert, the alerts (critical transitions and timing gaps), ordered consecutive
//! crops around each moment, and the rest of the reserve. Each image is an original-resolution
//! crop (the overview is the whole picture scaled down), encoded as PNG; it is written only when
//! both the image count and the actual encoded bytes still fit. Everything not written is listed
//! with its reason, and the next window to inspect is named. Model tokens are never estimated.

use super::index::{self, Index, Unusable};
use super::validate::UsageError;
use super::{paths, SCHEMA};
use crate::util::Rgb;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const REPORT_VERSION: u32 = 1;
/// Most images per query, and most bytes.
pub const MAX_IMAGES: usize = 64;
pub const MAX_BYTES: u64 = 1 << 30;
/// Candidates encoded beyond the image budget, to fill what a byte limit leaves.
const SPARE: usize = 16;
/// Moments listed per query.
pub const MAX_MOMENTS: usize = 32;
/// Default budget: 6 images, 2 MB.
pub const DEFAULT_IMAGES: usize = 6;
pub const DEFAULT_BYTES: u64 = 2_000_000;
/// Default relative window around an action, milliseconds (the roadmap example's).
pub const DEFAULT_RELATIVE_MS: (f64, f64) = (-250.0, 500.0);
/// The overview's longer side, pixels.
pub const OVERVIEW_SIDE: usize = 320;
/// Smallest PNG this encoder writes (signature, IHDR, IDAT, IEND), bytes.
const MIN_PNG: u64 = 67;
/// A request file is at most this large.
const MAX_REQUEST: u64 = 64 << 10;
/// Lists in the report are cut here (with totals).
const LISTED: usize = 200;
const INCLUDE: [&str; 4] = ["scene_overview", "critical_transitions", "timing_gaps", "ordered_crops"];

#[derive(Default, Clone)]
pub struct Opts {
    pub input: Option<PathBuf>,
    pub media: Option<PathBuf>,
    pub index: Option<PathBuf>,
    pub request: Option<PathBuf>,
    pub window: Option<String>,
    pub frames: Option<String>,
    pub action: Option<String>,
    pub occurrence: Option<usize>,
    pub animation: Option<String>,
    pub instance: Option<String>,
    pub object: Option<String>,
    pub relative_ms: Option<String>,
    pub region: Option<String>,
    pub critical: Vec<String>,
    pub include: Vec<String>,
    pub max_images: Option<usize>,
    pub max_bytes: Option<u64>,
    pub out: Option<PathBuf>,
    pub reindex: bool,
    pub targets: Vec<String>,
    pub method: Option<String>,
    pub max_side: Option<usize>,
}

fn usage(m: impl Into<String>) -> anyhow::Error {
    UsageError(m.into()).into()
}

fn r6(x: f64) -> f64 {
    super::r9((x * 1e6).round() / 1e6)
}

/// `A..B` as two numbers.
fn range_f(s: &str, what: &str) -> Result<(f64, f64)> {
    let err = || usage(format!("{what} `{}`: give A..B", super::quote(s)));
    let (a, b) = s.split_once("..").ok_or_else(err)?;
    let a: f64 = a.trim().parse().map_err(|_| err())?;
    let b: f64 = b.trim().parse().map_err(|_| err())?;
    if !a.is_finite() || !b.is_finite() || b < a {
        return Err(err());
    }
    Ok((a, b))
}

fn pair(v: &Value, what: &str) -> Result<(f64, f64)> {
    let a = v.as_array().filter(|a| a.len() == 2).ok_or_else(|| usage(format!("request `{what}`: give [A, B]")))?;
    let (x, y) = (a[0].as_f64(), a[1].as_f64());
    match (x, y) {
        (Some(x), Some(y)) if x.is_finite() && y.is_finite() && x <= y => Ok((x, y)),
        _ => Err(usage(format!("request `{what}`: two finite numbers, the first not above the second"))),
    }
}

/// A typed run id from the command line: JSON when it parses as a number or a string, else the
/// text itself as a string. `1` is the number, `'"1"'` the string.
fn typed(s: &str) -> Value {
    match serde_json::from_str::<Value>(s) {
        Ok(v @ (Value::Number(_) | Value::String(_))) => v,
        _ => Value::String(s.to_string()),
    }
}

/// The query once the request file and the flags are merged.
#[derive(Default, Debug)]
struct Q {
    input: Option<PathBuf>,
    window_s: Option<(f64, f64)>,
    frames: Option<(usize, usize)>,
    action: Option<String>,
    occurrence: Option<usize>,
    animation: Option<String>,
    instance: Option<Value>,
    object: Option<String>,
    relative_ms: Option<(f64, f64)>,
    region: Option<String>,
    critical_s: Vec<(f64, f64)>,
    include: BTreeSet<String>,
    max_images: usize,
    max_bytes: u64,
}

fn merge(o: &Opts) -> Result<Q> {
    let mut q = Q::default();
    let mut req: Map<String, Value> = Map::new();
    let mut req_dir: Option<PathBuf> = None;
    if let Some(p) = &o.request {
        let md = std::fs::metadata(p).with_context(|| format!("--request {}", p.display()))?;
        if !md.is_file() {
            return Err(usage(format!("--request {} is not a regular file", p.display())));
        }
        if md.len() > MAX_REQUEST {
            return Err(usage(format!("--request {}: larger than {} KiB", p.display(), MAX_REQUEST >> 10)));
        }
        let bytes = crate::media::read_limited(p, MAX_REQUEST)?;
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| usage(format!("--request {}: not JSON: {e}", p.display())))?;
        let Value::Object(m) = v else { return Err(usage("--request: the request is not a JSON object")) };
        let (paths_, _) = super::label_paths(&Value::Object(m.clone()), 1);
        if !paths_.is_empty() {
            return Err(usage(format!("--request: `{}` is an evaluation label: keep labels out of requests", paths_[0])));
        }
        req = m;
        req_dir = Some(p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf());
    }
    const KEYS: [&str; 14] = [
        "session",
        "action",
        "occurrence",
        "animation",
        "instance",
        "object",
        "region",
        "window_s",
        "frames",
        "window_ms_relative_to_action",
        "critical_s",
        "include",
        "budget",
        "description",
    ];
    if let Some(k) = req.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(usage(format!("--request: unknown key `{}` (known: {})", super::quote(k), KEYS.join(", "))));
    }
    let twice = |k: &str, flag: &str| usage(format!("the request gives `{k}` and the command line gives {flag}: give it once"));
    let s = |k: &str| -> Result<Option<String>> {
        match req.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.is_empty() && s.len() <= index::MAX_NAME => Ok(Some(s.clone())),
            Some(_) => Err(usage(format!("request `{k}`: a non-empty string of at most {} bytes", index::MAX_NAME))),
        }
    };
    // The session: from the command line, or a path in the request relative to its directory.
    q.input = match (&o.input, s("session")?) {
        (Some(_), Some(_)) => return Err(twice("session", "INPUT")),
        (Some(i), None) => Some(i.clone()),
        (None, Some(raw)) => {
            let base = req_dir.clone().unwrap_or_else(|| PathBuf::from("."));
            let rel = paths::check_spelling(&raw).map_err(|e| usage(format!("request `session`: {} ({})", e.message, e.code)))?;
            let root = std::fs::canonicalize(&base).with_context(|| format!("{}", base.display()))?;
            let real = std::fs::canonicalize(base.join(&rel)).map_err(|e| anyhow!("request `session` `{}`: {e}", super::quote(&raw)))?;
            if !real.starts_with(&root) {
                return Err(usage(format!("request `session` `{}` leads outside the request's directory: refused", super::quote(&raw))));
            }
            Some(base.join(rel))
        }
        (None, None) => None,
    };
    if q.input.is_none() {
        return Err(usage("give the session (INPUT), or a request file with `session`"));
    }
    macro_rules! one {
        ($field:ident, $flag:expr, $key:expr, $cli:expr, $from_req:expr) => {
            q.$field = match ($cli, req.get($key).filter(|v| !v.is_null())) {
                (Some(_), Some(_)) => return Err(twice($key, $flag)),
                (Some(c), None) => Some(c),
                (None, Some(v)) => Some($from_req(v)?),
                (None, None) => None,
            };
        };
    }
    let as_name = |k: &'static str| {
        move |v: &Value| -> Result<String> {
            v.as_str()
                .filter(|s| !s.is_empty() && s.len() <= index::MAX_NAME)
                .map(String::from)
                .ok_or_else(|| usage(format!("request `{k}`: a non-empty string")))
        }
    };
    one!(action, "--action", "action", o.action.clone(), as_name("action"));
    one!(animation, "--animation", "animation", o.animation.clone(), as_name("animation"));
    one!(object, "--object", "object", o.object.clone(), as_name("object"));
    one!(region, "--region", "region", o.region.clone(), as_name("region"));
    one!(occurrence, "--occurrence", "occurrence", o.occurrence, |v: &Value| v
        .as_u64()
        .filter(|&k| k >= 1)
        .map(|k| k as usize)
        .ok_or_else(|| usage("request `occurrence`: a whole number from 1")));
    one!(instance, "--instance", "instance", o.instance.as_deref().map(typed), |v: &Value| match v {
        Value::Number(_) | Value::String(_) => Ok(v.clone()),
        _ => Err(usage("request `instance`: a number or a string (the run id as the trace writes it)")),
    });
    let cli_window = o.window.as_deref().map(|w| range_f(w, "--window")).transpose()?;
    one!(window_s, "--window", "window_s", cli_window, |v: &Value| pair(v, "window_s"));
    let cli_frames = o
        .frames
        .as_deref()
        .map(|f| -> Result<(usize, usize)> {
            let (a, b) = range_f(f, "--frames")?;
            if a.fract() != 0.0 || b.fract() != 0.0 || a < 0.0 || b <= a {
                return Err(usage(format!("--frames `{}`: FIRST..END, whole display positions, END above FIRST", super::quote(f))));
            }
            Ok((a as usize, b as usize))
        })
        .transpose()?;
    one!(frames, "--frames", "frames", cli_frames, |v: &Value| -> Result<(usize, usize)> {
        let (a, b) = pair(v, "frames")?;
        if a.fract() != 0.0 || b.fract() != 0.0 || a < 0.0 || b <= a {
            return Err(usage("request `frames`: [FIRST, END), whole display positions"));
        }
        Ok((a as usize, b as usize))
    });
    let cli_rel = o.relative_ms.as_deref().map(|w| range_f(w, "--relative-ms")).transpose()?;
    one!(relative_ms, "--relative-ms", "window_ms_relative_to_action", cli_rel, |v: &Value| pair(v, "window_ms_relative_to_action"));
    // Critical windows: both sources add up.
    for c in &o.critical {
        q.critical_s.push(range_f(c, "--critical")?);
    }
    if let Some(v) = req.get("critical_s").filter(|v| !v.is_null()) {
        let a = v.as_array().ok_or_else(|| usage("request `critical_s`: a list of [A, B] in seconds"))?;
        for x in a {
            q.critical_s.push(pair(x, "critical_s")?);
        }
    }
    if q.critical_s.len() > 16 {
        return Err(usage("at most 16 critical windows"));
    }
    // What to include.
    let mut include: Vec<String> = o.include.iter().flat_map(|s| s.split(',').map(|x| x.trim().to_string())).filter(|x| !x.is_empty()).collect();
    if let Some(v) = req.get("include").filter(|v| !v.is_null()) {
        if !include.is_empty() {
            return Err(twice("include", "--include"));
        }
        let a = v.as_array().ok_or_else(|| usage("request `include`: a list of names"))?;
        for x in a {
            include.push(x.as_str().ok_or_else(|| usage("request `include`: names"))?.to_string());
        }
    }
    for i in &include {
        if !INCLUDE.contains(&i.as_str()) {
            return Err(usage(format!("include `{}`: one of {}", super::quote(i), INCLUDE.join(", "))));
        }
    }
    q.include = if include.is_empty() { INCLUDE.iter().map(|s| s.to_string()).collect() } else { include.into_iter().collect() };
    // Budget.
    let (mut mi, mut mb) = (o.max_images, o.max_bytes);
    if let Some(b) = req.get("budget").filter(|v| !v.is_null()) {
        let b = b.as_object().ok_or_else(|| usage("request `budget`: {\"max_images\": N, \"max_bytes\": N}"))?;
        if let Some(k) = b.keys().find(|k| *k != "max_images" && *k != "max_bytes") {
            return Err(usage(format!("request `budget`: unknown key `{}`", super::quote(k))));
        }
        if let Some(v) = b.get("max_images") {
            if mi.is_some() {
                return Err(twice("budget.max_images", "--max-images"));
            }
            mi = Some(v.as_u64().ok_or_else(|| usage("request `budget.max_images`: a whole number"))? as usize);
        }
        if let Some(v) = b.get("max_bytes") {
            if mb.is_some() {
                return Err(twice("budget.max_bytes", "--max-bytes"));
            }
            mb = Some(v.as_u64().ok_or_else(|| usage("request `budget.max_bytes`: a whole number"))?);
        }
    }
    q.max_images = mi.unwrap_or(DEFAULT_IMAGES);
    q.max_bytes = mb.unwrap_or(DEFAULT_BYTES);
    if q.max_images > MAX_IMAGES {
        return Err(usage(format!("--max-images {}: at most {MAX_IMAGES}", q.max_images)));
    }
    if q.max_bytes > MAX_BYTES {
        return Err(usage(format!("--max-bytes {}: at most {MAX_BYTES}", q.max_bytes)));
    }
    // Moment selectors that cannot be combined.
    let time = q.window_s.is_some() || q.frames.is_some();
    if q.window_s.is_some() && q.frames.is_some() {
        return Err(usage("give --window or --frames, not both"));
    }
    if time && (q.action.is_some() || q.animation.is_some()) {
        return Err(usage("a time window (--window, --frames) and an action or animation choose moments differently: give one"));
    }
    if q.action.is_some() && q.animation.is_some() {
        return Err(usage("give --action or --animation, not both"));
    }
    if q.occurrence.is_some() && q.action.is_none() {
        return Err(usage("--occurrence numbers the matches of --action"));
    }
    if q.instance.is_some() && q.animation.is_none() {
        return Err(usage("--instance is a run id of --animation"));
    }
    if q.relative_ms.is_some() && q.action.is_none() && q.animation.is_none() && q.object.is_none() {
        return Err(usage("--relative-ms is relative to an action or a run: give --action, --animation or --object"));
    }
    Ok(q)
}

/// One moment of the query.
struct Moment {
    kind: &'static str,
    key: Value,
    /// Frames [a, b) on screen during the window; `None` when it cannot be placed.
    frames: Option<(usize, usize)>,
    window_s: Option<(f64, f64)>,
    /// The frame on screen at the moment itself (an action, a run's start, a window's start).
    anchor: Option<usize>,
    placement: Value,
}

/// The frames on screen at some time inside [t0, t1]: a frame is shown from its timestamp to the
/// next one's.
fn frames_in(ix: &Index, t0: f64, t1: f64) -> Option<(usize, usize)> {
    let n = ix.frames();
    let pts: Vec<f64> = (0..n).map(|k| ix.pts_s(k)).collect();
    if t1 < pts[0] || t0 >= ix.end_s() {
        return None;
    }
    let a = pts.partition_point(|&t| t <= t0 + 1e-9).saturating_sub(1);
    let b = pts.partition_point(|&t| t <= t1 + 1e-9).max(a + 1);
    Some((a, b.min(n)))
}

fn on_screen(ix: &Index, t: f64) -> usize {
    let n = ix.frames();
    (0..n).map(|k| ix.pts_s(k)).collect::<Vec<_>>().partition_point(|&x| x <= t + 1e-9).saturating_sub(1).min(n - 1)
}

/// Pads a box by a quarter of its longer side (at least 16 px) and clips it to the picture.
fn pad(b: [f64; 4], w: u32, h: u32) -> [u32; 4] {
    let m = (0.25 * b[2].max(b[3])).max(16.0);
    let x0 = (b[0] - m).floor().clamp(0.0, w as f64 - 1.0);
    let y0 = (b[1] - m).floor().clamp(0.0, h as f64 - 1.0);
    let x1 = (b[0] + b[2] + m).ceil().clamp(x0 + 1.0, w as f64);
    let y1 = (b[1] + b[3] + m).ceil().clamp(y0 + 1.0, h as f64);
    [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32]
}

fn union_f(a: Option<[f64; 4]>, b: [f64; 4]) -> [f64; 4] {
    match a {
        None => b,
        Some(a) => {
            let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
            let (x1, y1) = ((a[0] + a[2]).max(b[0] + b[2]), (a[1] + a[3]).max(b[1] + b[3]));
            [x0, y0, x1 - x0, y1 - y0]
        }
    }
}

/// The selected region: its id when the index holds it, its box, its tracked boxes.
struct RegionSel<'a> {
    id: Option<String>,
    bbox: [f64; 4],
    ix: Option<&'a index::RegionIx>,
    source: &'static str,
}

fn region_sel<'a>(ix: &'a Index, raw: &str) -> Result<RegionSel<'a>> {
    if let Some(r) = ix.regions.iter().find(|r| r.id == raw) {
        return Ok(RegionSel { id: Some(r.id.clone()), bbox: r.bbox, ix: Some(r), source: if r.tracked { "index_tracked" } else { "index_declared" } });
    }
    if raw.contains(',') {
        let spec = super::regions::parse_spec(raw, "region", 0, None)?;
        let (w, h) = (ix.media.width as f64, ix.media.height as f64);
        let b = spec.bx;
        if b[2] < 1.0 || b[3] < 1.0 || b[0] < 0.0 || b[1] < 0.0 || b[0] + b[2] > w || b[1] + b[3] > h {
            return Err(usage(format!("--region `{}` is not a box inside the {w}x{h} picture", super::quote(raw))));
        }
        let tracked = ix.regions.iter().find(|r| r.id == spec.id && r.bbox == b);
        return Ok(RegionSel { id: Some(spec.id), bbox: b, ix: tracked, source: if tracked.is_some() { "index_tracked" } else { "box" } });
    }
    let known: Vec<&str> = ix.regions.iter().map(|r| r.id.as_str()).collect();
    Err(usage(format!("--region `{}`: the index holds no such region (regions: {}); give X,Y,W,H in media pixels", super::quote(raw), known.join(", "))))
}

/// The crop for frames [a, b): the region's boxes, the changed area, or the whole picture.
fn crop_for(ix: &Index, region: Option<&RegionSel>, a: usize, b: usize) -> ([u32; 4], &'static str) {
    let (w, h) = (ix.media.width, ix.media.height);
    let full = [0, 0, w, h];
    if let Some(r) = region {
        let mut u: Option<[f64; 4]> = None;
        if let Some(t) = r.ix.filter(|t| t.tracked) {
            for o in t.obs.iter().filter(|o| o.pos >= a && o.pos < b && (o.state == "visible" || o.state == "partly_visible")) {
                u = Some(union_f(u, o.bbox));
            }
        }
        return match u {
            Some(u) => (pad(u, w, h), "tracked_region_boxes"),
            None => (pad(r.bbox, w, h), "region_box"),
        };
    }
    let mut u: Option<[f64; 4]> = None;
    for k in a..b.min(ix.frames()) {
        if ix.activity.changed[k] >= index::ACTIVITY_MIN_PX {
            if let Some(bb) = ix.activity.bbox[k] {
                u = Some(union_f(u, bb.map(|x| x as f64)));
            }
        }
    }
    match u {
        None => (full, "whole_picture: nothing changed in the window"),
        Some(u) if u[2] * u[3] > 0.5 * w as f64 * h as f64 => (full, "whole_picture: the change covers most of it"),
        Some(u) => {
            let p = pad(u, w, h);
            if p[2] as f64 * p[3] as f64 > 0.6 * w as f64 * h as f64 {
                (full, "whole_picture: the change covers most of it")
            } else {
                (p, "changed_area")
            }
        }
    }
}

/// How an action's or a run's engine time is placed, as JSON.
fn place_json(p: &index::Place) -> Value {
    match p.media_s {
        Some(m) => json!({"status": "placed", "engine_s": p.engine_s, "media_s": r6(m[0]), "media_bounds_s": [r6(m[1]), r6(m[2])]}),
        None => json!({"status": "unplaced", "engine_s": p.engine_s, "why": p.why}),
    }
}

/// Builds the moments of the query from the index.
fn moments(ix: &Index, q: &Q) -> Result<(Vec<Moment>, usize)> {
    let n = ix.frames();
    let mut out = vec![];
    let rel = q.relative_ms.unwrap_or(if q.action.is_some() { DEFAULT_RELATIVE_MS } else { (0.0, 0.0) });
    let (r0, r1) = (rel.0 / 1000.0, rel.1 / 1000.0);
    let need_trace = |what: &str| -> Result<&index::TraceIx> {
        ix.trace.as_ref().ok_or_else(|| {
            usage(format!(
                "{what} needs a trace, and this {} has none: choose moments by time (--window, --frames) instead",
                if ix.source.kind == "bare_video" { "video" } else { "session" }
            ))
        })
    };
    if let Some((a, b)) = q.frames {
        if a >= n || b > n {
            return Err(usage(format!("--frames {a}..{b}: the video has {n} frames")));
        }
        let b = b.min(n);
        out.push(Moment {
            kind: "frames",
            key: json!({"frames": [a, b]}),
            frames: Some((a, b)),
            window_s: Some((ix.pts_s(a), if b < n { ix.pts_s(b) } else { ix.end_s() })),
            anchor: Some(a),
            placement: json!({"status": "given"}),
        });
    } else if let Some((t0, t1)) = q.window_s {
        let f = frames_in(ix, t0, t1);
        out.push(Moment {
            kind: "window",
            key: json!({"window_s": [t0, t1]}),
            frames: f,
            window_s: Some((t0, t1)),
            anchor: f.map(|x| x.0),
            placement: match f {
                Some(_) => json!({"status": "given"}),
                None => json!({"status": "outside", "why": "the window lies outside the presentation"}),
            },
        });
    } else if let Some(name) = &q.action {
        let t = need_trace("--action")?;
        let all: Vec<&index::ActionIx> = t.actions.iter().filter(|a| a.name.as_deref() == Some(name.as_str())).collect();
        if all.is_empty() {
            let mut names: Vec<String> = t.actions.iter().filter_map(|a| a.name.as_ref().map(|n| format!("{} {}", a.kind, n))).collect();
            names.sort();
            names.dedup();
            names.truncate(20);
            return Err(usage(format!("--action `{}`: no marker or input target of that name in the trace (known: {})", super::quote(name), names.join(", "))));
        }
        let picked: Vec<&index::ActionIx> = all.iter().copied().filter(|a| q.occurrence.is_none_or(|k| a.occurrence == k)).collect();
        if picked.is_empty() {
            return Err(usage(format!("--occurrence {}: `{}` occurs {} times", q.occurrence.unwrap_or(0), super::quote(name), all.len())));
        }
        for a in picked {
            let key = json!({"kind": a.kind, "name": a.name, "occurrence": a.occurrence, "line": a.line});
            match a.at.media_s {
                Some(m) => {
                    let (lo, hi) = (m[1] + r0, m[2] + r1);
                    let f = frames_in(ix, lo, hi);
                    out.push(Moment {
                        kind: "action",
                        key,
                        frames: f,
                        window_s: Some((lo, hi)),
                        anchor: f.map(|_| on_screen(ix, m[0])),
                        placement: json!({"at": place_json(&a.at), "relative_ms": [rel.0, rel.1],
                                          "window": "from the action's earliest media time plus the first offset to its latest plus the second: the alignment's bounds widen it",
                                          "release": a.release.as_ref().map(place_json), "release_kind": a.release_kind}),
                    });
                }
                None => out.push(Moment { kind: "action", key, frames: None, window_s: None, anchor: None, placement: json!({"at": place_json(&a.at)}) }),
            }
        }
    } else if q.animation.is_some() || (q.object.is_some() && ix.trace.as_ref().is_some_and(|t| t.runs.iter().any(|r| r.target == q.object))) {
        let t = need_trace("--animation")?;
        let runs: Vec<&index::RunIx> = t
            .runs
            .iter()
            .filter(|r| q.animation.as_ref().is_none_or(|a| &r.animation == a))
            .filter(|r| q.instance.as_ref().is_none_or(|i| &r.run == i))
            .filter(|r| q.object.as_ref().is_none_or(|o| r.target.as_ref() == Some(o)))
            .collect();
        if runs.is_empty() {
            let mut known: Vec<String> = t.runs.iter().map(|r| format!("{}#{}", r.animation, r.run)).collect();
            known.truncate(20);
            return Err(usage(format!(
                "no run matches (animation {:?}, instance {}, object {:?}); runs: {}",
                q.animation,
                q.instance.as_ref().map_or("any".to_string(), |v| v.to_string()),
                q.object,
                known.join(", ")
            )));
        }
        for r in runs {
            let key = json!({"animation": r.animation, "run": r.run, "line": r.line, "status": r.status, "target": r.target});
            let s = r.start.as_ref().and_then(|p| p.media_s);
            let e = r.end.as_ref().and_then(|p| p.media_s);
            let mut notes = vec![];
            let lo = match s {
                Some(m) => m[1] + r0,
                None => {
                    notes.push(if r.start.is_none() {
                        "the trace has no start for this run: the window starts with the recording"
                    } else {
                        "its start is not placed: the window starts with the recording"
                    });
                    ix.pts_s(0)
                }
            };
            let hi = match e {
                Some(m) => m[2] + r1,
                None => {
                    notes.push(if r.end.is_none() {
                        "the trace has no end for this run: the window runs to the end of the recording"
                    } else {
                        "its end is not placed: the window runs to the end of the recording"
                    });
                    ix.end_s()
                }
            };
            let placed = s.is_some() || e.is_some();
            let f = if placed { frames_in(ix, lo, hi) } else { None };
            out.push(Moment {
                kind: "run",
                key,
                frames: f,
                window_s: placed.then_some((lo, hi)),
                anchor: f.map(|f| s.map_or(f.0, |m| on_screen(ix, m[0]))),
                placement: json!({"start": r.start.as_ref().map(place_json), "end": r.end.as_ref().map(place_json), "relative_ms": [rel.0, rel.1], "notes": notes,
                                  "overlapped_runs_at_start": r.overlapped}),
            });
        }
    } else {
        out.push(Moment {
            kind: "recording",
            key: json!({"recording": true}),
            frames: Some((0, n)),
            window_s: Some((ix.pts_s(0), ix.end_s())),
            anchor: Some(0),
            placement: json!({"status": "whole recording"}),
        });
    }
    let total = out.len();
    out.truncate(MAX_MOMENTS);
    Ok((out, total))
}

/// One image the query may write.
#[derive(Clone)]
struct Cand {
    pos: usize,
    overview: bool,
    rect: [u32; 4],
    class: &'static str,
    reasons: Vec<String>,
    moments: BTreeSet<usize>,
    alerts: BTreeSet<usize>,
    transition: Option<usize>,
    basis: &'static str,
}

fn rank(a: &index::Alert) -> u8 {
    match (a.status.as_str(), a.scope.as_str()) {
        ("candidate", "region") => 0,
        ("candidate", _) => 1,
        (_, _) if a.source == "cadence" && a.class != "timing_gap" => 2,
        ("gap", _) => 2,
        ("undetermined", _) => 3,
        _ => 4,
    }
}

fn overlaps(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// Whether an alert concerns the query: every alert without a region; with a region chosen, its
/// own alerts, the global ones and those whose box meets it.
fn relevant(a: &index::Alert, sel: Option<&RegionSel>) -> bool {
    if !a.alert {
        return false;
    }
    match (sel, &a.region) {
        (None, _) | (Some(_), None) => true,
        (Some(s), Some(r)) => {
            s.id.as_deref() == Some(r.as_str())
                || a.bbox.is_some_and(|b| {
                    overlaps((b[0] as usize, (b[0] + b[2]) as usize + 1), (s.bbox[0] as usize, (s.bbox[0] + s.bbox[2]) as usize + 1))
                        && overlaps((b[1] as usize, (b[1] + b[3]) as usize + 1), (s.bbox[1] as usize, (s.bbox[1] + s.bbox[3]) as usize + 1))
                })
        }
    }
}

/// Whether a relevant alert lies in a transition (or starts on the frame after its last).
fn alerted(ix: &Index, t: &index::Transition, sel: Option<&RegionSel>) -> bool {
    ix.alerts.iter().any(|a| relevant(a, sel) && overlaps((a.first.saturating_sub(1), a.end), (t.first, t.end)))
}

struct Plan {
    order: Vec<Cand>,
    reserve: usize,
}

fn plan(ix: &Index, q: &Q, ms: &[Moment], sel: Option<&RegionSel>, critical: &[(usize, usize)]) -> Plan {
    let n = ix.frames();
    let full = [0, 0, ix.media.width, ix.media.height];
    let crops: Vec<Option<([u32; 4], &'static str)>> = ms.iter().map(|m| m.frames.map(|(a, b)| crop_for(ix, sel, a, b))).collect();
    let inc = |s: &str| q.include.contains(s);
    let in_moments =
        |k: usize| -> BTreeSet<usize> { ms.iter().enumerate().filter(|(_, m)| m.frames.is_some_and(|(a, b)| a <= k && k < b)).map(|(i, _)| i).collect() };
    // The framing of the first moment that overlaps frames [a, b): an alert's or a transition's
    // frames before and after keep the framing of its moment.
    let span_crop = |a: usize, b: usize| -> ([u32; 4], &'static str) {
        ms.iter().enumerate().find(|(_, m)| m.frames.is_some_and(|w| overlaps(w, (a, b)))).and_then(|(i, _)| crops[i]).unwrap_or((full, "whole_picture"))
    };
    let first_crop = |k: usize| span_crop(k, k + 1);
    // Critical windows (protected), round-robin across windows.
    let mut p = vec![];
    let longest = critical.iter().map(|c| c.1 - c.0).max().unwrap_or(0);
    for i in 0..longest {
        for (ci, c) in critical.iter().enumerate() {
            let k = c.0 + i;
            if k < c.1 {
                let (rect, basis) = match sel {
                    Some(_) => crop_for(ix, sel, c.0, c.1),
                    None => first_crop(k),
                };
                p.push(Cand {
                    pos: k,
                    overview: false,
                    rect,
                    class: "critical_window",
                    reasons: vec![format!("inside critical window {ci} (protected)")],
                    moments: in_moments(k),
                    alerts: BTreeSet::new(),
                    transition: None,
                    basis,
                });
            }
        }
    }
    // The overview.
    let mut ov = vec![];
    if inc("scene_overview") {
        let at = ms.iter().find_map(|m| m.anchor).or(critical.first().map(|c| c.0));
        if let Some(k) = at {
            ov.push(Cand {
                pos: k,
                overview: true,
                rect: full,
                class: "overview",
                reasons: vec!["the whole picture, scaled down, at the first moment".into()],
                moments: in_moments(k),
                alerts: BTreeSet::new(),
                transition: None,
                basis: "whole_picture",
            });
        }
    }
    // Alerts in the moments (and the region's), in rank order, round-robin over passes.
    let wins: Vec<(usize, usize)> = ms.iter().filter_map(|m| m.frames).collect();
    let mut al: Vec<&index::Alert> = ix
        .alerts
        .iter()
        .filter(|a| relevant(a, sel) && wins.iter().any(|w| overlaps(*w, (a.first, a.end))))
        .filter(|a| if a.class == "timing_gap" { inc("timing_gaps") } else { inc("critical_transitions") || inc("ordered_crops") })
        .collect();
    al.sort_by_key(|a| (rank(a), a.first, a.id));
    let mut av = vec![];
    for pass in 0..3 {
        for a in &al {
            let k = match pass {
                0 => Some(a.first),
                1 => a.first.checked_sub(1),
                _ => Some(a.first + 1).filter(|&k| k < n),
            };
            let Some(k) = k else { continue };
            let (rect, basis) = match (sel, a.bbox, a.scope.as_str()) {
                (None, Some(b), "region") => (pad(b, ix.media.width, ix.media.height), "alert_box"),
                _ => span_crop(a.first, a.end),
            };
            let what = ["at its first frame", "the frame before it", "the frame after its first"][pass];
            av.push(Cand {
                pos: k,
                overview: false,
                rect,
                class: if a.class == "timing_gap" { "timing_gap" } else { "alert" },
                reasons: vec![format!("{} {} ({}, frames {}..{}): {what}", a.class, a.status, a.source, a.first, a.end)],
                moments: in_moments(k),
                alerts: [a.id].into(),
                transition: None,
                basis,
            });
        }
    }
    // Transitions without alerts in the moments.
    let mut uv = vec![];
    if inc("critical_transitions") || inc("ordered_crops") {
        let quiet: Vec<(usize, &index::Transition)> = ix
            .transitions
            .iter()
            .enumerate()
            .filter(|(_, t)| wins.iter().any(|w| overlaps(*w, (t.first, t.end))))
            .filter(|(_, t)| !alerted(ix, t, sel))
            .collect();
        for pass in 0..2 {
            for (ti, t) in &quiet {
                let k = if pass == 0 { Some(t.first) } else { t.first.checked_sub(1) };
                let Some(k) = k else { continue };
                let (rect, basis) = match sel {
                    Some(_) => span_crop(t.first, t.end),
                    None => {
                        let b = t.bbox.map(|x| x as f64);
                        let p = pad(b, ix.media.width, ix.media.height);
                        if p[2] as f64 * p[3] as f64 > 0.6 * ix.media.width as f64 * ix.media.height as f64 {
                            (full, "whole_picture")
                        } else {
                            (p, "transition_area")
                        }
                    }
                };
                uv.push(Cand {
                    pos: k,
                    overview: false,
                    rect,
                    class: "unalerted_transition",
                    reasons: vec![format!(
                        "transition {}..{} raised no alert: {}",
                        t.first,
                        t.end,
                        if pass == 0 { "its first changed frame" } else { "the frame before it" }
                    )],
                    moments: in_moments(k),
                    alerts: BTreeSet::new(),
                    transition: Some(*ti),
                    basis,
                });
            }
        }
    }
    // Ordered crops around each moment's anchor: anchor, +1, -1, +2, -2...
    let mut ov_crops = vec![];
    if inc("ordered_crops") {
        let longest = ms.iter().filter_map(|m| m.frames.map(|(a, b)| b - a)).max().unwrap_or(0);
        for step in 0..(2 * longest) {
            for (mi, m) in ms.iter().enumerate() {
                let (Some((a, b)), Some(c)) = (m.frames, m.anchor) else { continue };
                let off = step.div_ceil(2) as i64 * if step % 2 == 1 { 1 } else { -1 };
                let k = c as i64 + off;
                if k < a as i64 || k >= b as i64 {
                    continue;
                }
                let (rect, basis) = crops[mi].unwrap_or((full, "whole_picture"));
                ov_crops.push(Cand {
                    pos: k as usize,
                    overview: false,
                    rect,
                    class: "ordered",
                    reasons: vec![format!("moment {mi}: {} frame{} from its anchor {c}", off.abs(), if off.abs() == 1 { "" } else { "s" })],
                    moments: [mi].into(),
                    alerts: BTreeSet::new(),
                    transition: None,
                    basis,
                });
            }
            if ov_crops.len() > 4 * MAX_IMAGES {
                break;
            }
        }
    }
    let s = q.max_images.saturating_sub(p.len() + ov.len());
    let firsts = uv.iter().filter(|c| c.reasons[0].ends_with("its first changed frame")).count();
    let reserve = if firsts == 0 || s < 2 { 0 } else { firsts.min((s / 3).max(1)) };
    let mut order: Vec<Cand> = vec![];
    let mut seen: BTreeMap<(usize, bool, [u32; 4]), usize> = BTreeMap::new();
    let mut add = |c: Cand, order: &mut Vec<Cand>| match seen.get(&(c.pos, c.overview, c.rect)) {
        Some(&i) => {
            let o: &mut Cand = &mut order[i];
            o.reasons.extend(c.reasons);
            o.moments.extend(c.moments);
            o.alerts.extend(c.alerts);
            o.transition = o.transition.or(c.transition);
        }
        None => {
            seen.insert((c.pos, c.overview, c.rect), order.len());
            order.push(c);
        }
    };
    let (u_first, u_rest) = uv.split_at(reserve.min(uv.len()));
    for c in p.into_iter().chain(ov).chain(u_first.iter().cloned()).chain(av).chain(ov_crops).chain(u_rest.iter().cloned()) {
        add(c, &mut order);
        if order.len() > 8 * MAX_IMAGES {
            break;
        }
    }
    Plan { order, reserve }
}

/// PNG bytes of an image (deterministic for the same pixels).
fn png(img: &Rgb) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(img.data.len() / 2 + 1024);
    {
        let mut enc = png::Encoder::new(&mut bytes, img.w as u32, img.h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Default);
        let mut w = enc.write_header()?;
        w.write_image_data(&img.data)?;
        w.finish()?;
    }
    Ok(bytes)
}

fn crop_rgb(img: &Rgb, r: [u32; 4]) -> Rgb {
    let rect = crate::util::Rect::new(r[0] as i32, r[1] as i32, (r[0] + r[2]) as i32, (r[1] + r[3]) as i32);
    img.crop(&rect)
}

/// The overview's size: the picture scaled to at most OVERVIEW_SIDE on its longer side.
fn overview_size(w: usize, h: usize) -> (usize, usize) {
    let k = (OVERVIEW_SIDE as f64 / w.max(h) as f64).min(1.0);
    (((w as f64 * k).round() as usize).max(1), ((h as f64 * k).round() as usize).max(1))
}

/// What the index check found, as JSON.
fn unusable_json(path: &Path, u: &Unusable) -> Value {
    json!({"file": file_name(path), "status": u.status(), "reasons": u.reasons()})
}

/// A path's last component only: reports never carry the directories a user's files are in.
fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `retina motion query`: (report, exit status).
pub fn query(o: &Opts) -> Result<(Value, i32)> {
    let t_all = Instant::now();
    let q = merge(o)?;
    let out = o.out.clone().ok_or_else(|| usage("give --out DIR: a new directory for the evidence"))?;
    if std::fs::symlink_metadata(&out).is_ok() {
        return Err(usage(format!("--out {} exists: give a new path; the evidence is published there only when complete, never over anything", out.display())));
    }
    let input = q.input.clone().expect("merge checks the session");
    // 1. Input validation: the session's files and their fingerprints.
    let t = Instant::now();
    let src = index::resolve(&input, o.media.as_deref())?;
    let ipath = o.index.clone().unwrap_or_else(|| src.default_index.clone());
    index::check_index_path(&ipath, &src)?;
    let t_resolve = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let cur = index::source_of(&src)?;
    let t_hash = t.elapsed().as_secs_f64();
    let asked = !o.targets.is_empty() || o.method.is_some() || o.max_side.is_some();
    let want = if asked { Some(index::settings(o.method.as_deref(), o.max_side, &o.targets)?) } else { None };
    // 2. Index read.
    let t = Instant::now();
    let mut read = index::read(&ipath).and_then(|(ix, bytes)| {
        let why = index::stale_reasons(&ix, &cur, want.as_ref());
        if why.is_empty() {
            Ok((ix, bytes))
        } else {
            Err(Unusable::Stale(why))
        }
    });
    let mut t_read = t.elapsed().as_secs_f64();
    let mut rebuilt: Option<Value> = None;
    if let Err(u) = &read {
        if !o.reindex {
            let (cpu, rss) = index::usage();
            return Ok((
                json!({
                    "retina_motion": SCHEMA, "preview": index::PREVIEW, "command": "motion query", "report_version": REPORT_VERSION,
                    "error": format!("the index cannot be used ({}): run `retina motion index` again, or add --reindex", u.status()),
                    "index": unusable_json(&ipath, u),
                    "cost": {"stages_s": {"input_validation": r6(t_resolve), "hashing": r6(t_hash), "index_read": r6(t_read)}, "decoded_samples": 0, "cpu_s": cpu.map(r6), "max_rss_kib": rss},
                }),
                4,
            ));
        }
        // Rebuild with the settings asked for, else those of the unusable index when it could be read.
        let old = match u {
            Unusable::Stale(_) => index::read(&ipath).ok().map(|x| x.0.settings),
            _ => None,
        };
        let s = want.clone().or(old).unwrap_or(index::settings(None, None, &[])?);
        let (r, code) = index::index_cmd(&index::BuildOpts {
            input: input.clone(),
            media: o.media.clone(),
            index: Some(ipath.clone()),
            targets: s.targets.clone(),
            method: Some(s.method.clone()),
            max_side: Some(s.max_side),
            force: true,
        })?;
        if code != 0 {
            return Ok((r, code));
        }
        rebuilt = Some(json!({"previous": unusable_json(&ipath, u), "build": {"summary": r["summary"], "coverage": r["coverage"], "cost": r["cost"]}}));
        let t = Instant::now();
        read = index::read(&ipath).and_then(|(ix, bytes)| {
            let why = index::stale_reasons(&ix, &cur, Some(&s));
            if why.is_empty() {
                Ok((ix, bytes))
            } else {
                Err(Unusable::Stale(why))
            }
        });
        t_read = t.elapsed().as_secs_f64();
    }
    let (ix, ix_bytes) = read.map_err(|u| anyhow!("the rebuilt index cannot be used: {:?}", u.reasons()))?;
    let n = ix.frames();

    // Moments and the plan, from the index alone.
    let sel = match (&q.region, &q.object) {
        (Some(r), _) => Some(region_sel(&ix, r)?),
        (None, Some(obj)) => {
            let rs: Vec<&index::RegionIx> = ix.regions.iter().filter(|r| r.target.as_deref() == Some(obj.as_str())).collect();
            if rs.is_empty() && !ix.trace.as_ref().is_some_and(|t| t.runs.iter().any(|r| r.target.as_deref() == Some(obj.as_str()))) {
                return Err(usage(format!("--object `{}`: no region of the index and no run of the trace declares it", super::quote(obj))));
            }
            rs.first().map(|r| RegionSel {
                id: Some(r.id.clone()),
                bbox: r.bbox,
                ix: Some(r),
                source: if r.tracked { "index_tracked" } else { "index_declared" },
            })
        }
        _ => None,
    };
    let (ms, moments_total) = moments(&ix, &q)?;
    let mut critical = vec![];
    for &(a, b) in &q.critical_s {
        match frames_in(&ix, a, b) {
            Some(f) => critical.push(f),
            None => return Err(usage(format!("--critical {a}..{b}: outside the presentation ({:.6}..{:.6} s)", ix.pts_s(0), ix.end_s()))),
        }
    }
    let pl = plan(&ix, &q, &ms, sel.as_ref(), &critical);

    // 3. Decoding and encoding: the candidates that may still fit, in one pass.
    let attempt: Vec<usize> = if q.max_images == 0 || q.max_bytes < MIN_PNG { vec![] } else { (0..pl.order.len().min(q.max_images + SPARE)).collect() };
    let want_pos: Vec<usize> = attempt.iter().map(|&i| pl.order[i].pos).collect::<BTreeSet<_>>().into_iter().collect();
    let t = Instant::now();
    let mut sizes: BTreeMap<usize, (Vec<u8>, [usize; 2])> = BTreeMap::new();
    let mut decoded_samples = 0usize;
    let mut delivered = 0usize;
    let mut t_encode = 0.0;
    if !want_pos.is_empty() {
        let mut v = crate::media::decode::Video::open(&src.media).with_context(|| format!("cannot decode {}", src.media.display()))?;
        v.hwaccel = crate::media::hwdec::Request::parse(Some("none"), None).expect("none is a known hwaccel");
        if v.frames() != n {
            bail!("the decoder sees {} frames and the index {n}: the media cannot be read as indexed", v.frames());
        }
        let tol = ix.tick_s().max(1e-3);
        if let Some(k) = (0..n).find(|&k| (v.pts[k] - ix.pts_s(k)).abs() > tol) {
            bail!("the decoder places frame {k} at {:.6} s and the index at {:.6} s: the media cannot be read as indexed", v.pts[k], ix.pts_s(k));
        }
        let work = v.work(&want_pos);
        let per = v.info.width as u64 * v.info.height as u64;
        decoded_samples = if per > 0 { (work.pixels / per) as usize } else { 0 };
        let (full, matrix) = (v.info.full_range, v.info.matrix);
        let (mw, mh) = (v.width as usize, v.height as usize);
        let by_pos: BTreeMap<usize, Vec<usize>> = attempt.iter().fold(BTreeMap::new(), |mut m, &i| {
            m.entry(pl.order[i].pos).or_default().push(i);
            m
        });
        let mut err: Option<anyhow::Error> = None;
        v.decode(
            &want_pos,
            mw * mh * 3,
            |_, p| crate::media::frame::to_rgb(p, full, matrix),
            |d, img| {
                delivered += 1;
                let te = Instant::now();
                for &i in by_pos.get(&d).map(|v| v.as_slice()).unwrap_or(&[]) {
                    let c = &pl.order[i];
                    let pic = if c.overview {
                        let (w, h) = overview_size(img.w, img.h);
                        img.resize(w, h)
                    } else {
                        crop_rgb(&img, c.rect)
                    };
                    match png(&pic) {
                        Ok(b) => {
                            sizes.insert(i, (b, [pic.w, pic.h]));
                        }
                        Err(e) => err = Some(e),
                    }
                }
                t_encode += te.elapsed().as_secs_f64();
            },
        )
        .with_context(|| format!("cannot decode {}", src.media.display()))?;
        if let Some(e) = err {
            return Err(e);
        }
        if delivered != want_pos.len() {
            bail!("{delivered} of the {} frames chosen could be decoded: the media may be truncated or damaged", want_pos.len());
        }
    }
    let t_decode = t.elapsed().as_secs_f64() - t_encode;

    // Acceptance in priority order: the image count, then the actual bytes.
    let mut accepted: Vec<usize> = vec![];
    let mut omitted: Vec<Value> = vec![];
    let mut omitted_total = 0usize;
    let mut omitted_by: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut used = 0u64;
    let mut first_omitted: Vec<usize> = vec![];
    for (i, c) in pl.order.iter().enumerate() {
        let reason: Option<(&'static str, String)> = if accepted.len() >= q.max_images {
            Some(("max_images", format!("the image budget ({}) is spent", q.max_images)))
        } else if q.max_bytes.saturating_sub(used) < MIN_PNG {
            Some(("max_bytes", format!("{} bytes left: no PNG is that small", q.max_bytes.saturating_sub(used))))
        } else if let Some((b, _)) = sizes.get(&i) {
            if used + b.len() as u64 <= q.max_bytes {
                used += b.len() as u64;
                accepted.push(i);
                None
            } else {
                Some(("max_bytes", format!("its {} bytes exceed the {} left", b.len(), q.max_bytes - used)))
            }
        } else {
            Some(("not_attempted", format!("below the {} candidates encoded for this budget", q.max_images + SPARE)))
        };
        if let Some((code, why)) = reason {
            omitted_total += 1;
            *omitted_by.entry(code).or_default() += 1;
            if first_omitted.len() < q.max_images.max(3) {
                first_omitted.push(i);
            }
            if omitted.len() < LISTED {
                omitted.push(
                    json!({"pos": c.pos, "pts": ix.media.pts[c.pos], "pts_s": r6(ix.pts_s(c.pos)), "class": c.class, "rank": i, "reason": code, "why": why,
                                    "selected_for": c.reasons, "bytes": sizes.get(&i).map(|s| s.0.len())}),
                );
            }
        }
    }
    accepted.sort_by_key(|&i| (pl.order[i].pos, !pl.order[i].overview, pl.order[i].rect));

    // Write and publish.
    let t = Instant::now();
    let mut evidence = vec![];
    for (j, &i) in accepted.iter().enumerate() {
        let c = &pl.order[i];
        let (b, size) = &sizes[&i];
        let name = format!("images/e{j:02}_f{:06}_{}.png", c.pos, if c.overview { "overview" } else { "crop" });
        evidence.push(json!({
            "file": name, "pos": c.pos, "pts": ix.media.pts[c.pos], "pts_s": r6(ix.pts_s(c.pos)),
            "kind": if c.overview { "overview" } else { "crop" },
            "crop": c.rect, "crop_basis": c.basis,
            "size": size, "scale": if c.overview { r6(size[0] as f64 / ix.media.width as f64) } else { 1.0 },
            "class": c.class, "rank": i, "reasons": c.reasons,
            "moments": c.moments, "alerts": c.alerts, "transition": c.transition,
            "bytes": b.len(),
        }));
    }
    // Sequences: crops of one framing in display order, with every skipped frame and timing gap.
    let median = ix.median_interval_s();
    let mut groups: BTreeMap<[u32; 4], Vec<usize>> = BTreeMap::new();
    for &i in &accepted {
        if !pl.order[i].overview {
            groups.entry(pl.order[i].rect).or_default().push(pl.order[i].pos);
        }
    }
    let sequences: Vec<Value> = groups
        .iter()
        .map(|(rect, ps)| {
            let steps: Vec<Value> = ps
                .windows(2)
                .map(|w| {
                    let gap = (w[0] + 1..=w[1]).any(|k| median > 0.0 && ix.pts_s(k) - ix.pts_s(k - 1) > 1.5 * median);
                    json!({"from": w[0], "to": w[1], "frames_not_shown": w[1] - w[0] - 1, "interval_s": r6(ix.pts_s(w[1]) - ix.pts_s(w[0])), "timing_gap_between": gap})
                })
                .collect();
            json!({"crop": rect, "frames": ps, "consecutive": ps.windows(2).all(|w| w[1] == w[0] + 1), "steps": steps})
        })
        .collect();
    let shown: BTreeSet<usize> = accepted.iter().map(|&i| pl.order[i].pos).collect();
    let moment_json: Vec<Value> = ms.iter().enumerate().map(|(mi, m)| moment_report(&ix, mi, m, &shown, sel.as_ref(), &accepted, &pl)).collect();
    let next = next_window(&ix, &pl, &first_omitted, &ms);
    let report_core = json!({
        "retina_motion": SCHEMA,
        "preview": index::PREVIEW,
        "command": "motion query",
        "report_version": REPORT_VERSION,
        "index": {"file": file_name(&ipath), "status": if rebuilt.is_some() { "rebuilt" } else { "fresh" }, "bytes": ix_bytes, "format": index::FORMAT, "algorithm": ix.algorithm,
                  "settings": ix.settings, "coverage": ix.coverage, "rebuilt": rebuilt},
        "media": {"name": ix.source.media_name, "width": ix.media.width, "height": ix.media.height, "frames": n, "time_base": format!("{}/{}", ix.media.time_base[0], ix.media.time_base[1]),
                  "first_pts_s": r6(ix.pts_s(0)), "end_s": r6(ix.end_s()), "median_interval_s": r6(median)},
        "query": {
            "window_s": q.window_s.map(|w| [w.0, w.1]), "frames": q.frames.map(|f| [f.0, f.1]), "action": q.action, "occurrence": q.occurrence,
            "animation": q.animation, "instance": q.instance, "object": q.object, "relative_ms": q.relative_ms.map(|r| [r.0, r.1]),
            "region": sel.as_ref().map(|s| json!({"id": s.id, "box": s.bbox, "source": s.source})),
            "critical_s": q.critical_s.iter().map(|c| [c.0, c.1]).collect::<Vec<_>>(), "critical_frames": critical.iter().map(|c| [c.0, c.1]).collect::<Vec<_>>(),
            "include": q.include, "budget": {"max_images": q.max_images, "max_bytes": q.max_bytes},
        },
        "moments": moment_json,
        "moments_total": moments_total,
        "evidence": evidence,
        "sequences": sequences,
        "budget": {"max_images": q.max_images, "max_bytes": q.max_bytes, "images": accepted.len(), "bytes": used,
                   "reserved_for_unalerted_transitions": pl.reserve,
                   "counted": "every image file in images/ (the overview included); evidence.json is metadata, counted apart"},
        "omitted": omitted,
        "omitted_total": omitted_total,
        "omitted_by_reason": omitted_by,
        "candidates_total": pl.order.len(),
        "next_window": next,
        "tokens": {"measured": false, "estimate": null, "why": "no model received these images; image token counts depend on the model's encoder and are measured apart, from a real request (RM-12)"},
        "claims": [
            "every image is a crop of a decoded frame at its original resolution, except the overview, which is the whole picture scaled down; no frame is blended, interpolated or skipped inside a listed sequence without being listed",
            "alerts, transitions, region boxes and action times come from the index: this query ran no detector",
            "an action or a run is placed on the media only through the index's alignment from two or more anchors; an unplaced one shows nothing",
        ],
    });
    let mut core = report_core;
    let meta_bytes = std::cell::Cell::new(0u64);
    let files: Vec<(String, Vec<u8>)> =
        accepted.iter().zip(&evidence).map(|(&i, e)| (e["file"].as_str().unwrap_or_default().to_string(), sizes[&i].0.clone())).collect();
    let core_for_file = core.clone();
    super::rm03::publish_new_as(&out, "retina-query", "images", |stage| {
        std::fs::create_dir(stage.join("images"))?;
        for (name, b) in &files {
            let p = stage.join(name);
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&p).with_context(|| format!("{}", p.display()))?;
            std::io::Write::write_all(&mut f, b)?;
            f.sync_all()?;
        }
        let meta = serde_json::to_vec_pretty(&core_for_file)?;
        meta_bytes.set(meta.len() as u64 + 1);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(stage.join("evidence.json"))?;
        std::io::Write::write_all(&mut f, &meta)?;
        std::io::Write::write_all(&mut f, b"\n")?;
        f.sync_all()?;
        Ok(Value::Null)
    })?;
    let t_write = t.elapsed().as_secs_f64();
    // What is on disk, counted again.
    let mut disk_images = 0usize;
    let mut disk_bytes = 0u64;
    for e in std::fs::read_dir(out.join("images"))? {
        let e = e?;
        if e.file_type()?.is_file() {
            disk_images += 1;
            disk_bytes += e.metadata()?.len();
        }
    }
    if disk_images != accepted.len() || disk_bytes != used {
        bail!("internal: {} images ({} bytes) on disk against {} ({used}) reported", disk_images, disk_bytes, accepted.len());
    }
    let (cpu, rss) = index::usage();
    core["metadata"] = json!({"file": "evidence.json", "bytes": meta_bytes.get(), "counted_in_max_bytes": false,
                               "note": "evidence.json holds this report without `metadata`, `output` and `cost`; its size is not part of the image budget"});
    core["output"] = json!({"dir": file_name(&out), "images_on_disk": disk_images, "image_bytes_on_disk": disk_bytes});
    core["cost"] = json!({
        "stages_s": {"input_validation": r6(t_resolve), "hashing": r6(t_hash), "index_read": r6(t_read), "decode": r6(t_decode.max(0.0)), "encode": r6(t_encode),
                     "detector": 0.0, "write": r6(t_write), "total": r6(t_all.elapsed().as_secs_f64())},
        "detector_s": 0.0,
        "media_bytes_hashed": cur.media.bytes,
        "index_bytes_read": ix_bytes,
        "decoded_samples": decoded_samples,
        "decoded_samples_basis": "the samples the decoder's plan reads for the frames shown: each from the key picture before it",
        "frames_delivered": delivered,
        "frames_total": n,
        "cpu_s": cpu.map(r6),
        "max_rss_kib": rss,
    });
    Ok((core, 0))
}

fn moment_report(ix: &Index, mi: usize, m: &Moment, shown: &BTreeSet<usize>, sel: Option<&RegionSel>, accepted: &[usize], pl: &Plan) -> Value {
    let mut j = json!({"index": mi, "kind": m.kind, "key": m.key, "placement": m.placement});
    let Some((a, b)) = m.frames else {
        j["status"] = json!(if m.placement.get("status") == Some(&json!("outside")) { "outside" } else { "unplaced" });
        j["coverage"] = json!({"frames": 0, "frames_shown": 0, "why": "the moment has no frames on the media: nothing is shown for it"});
        return j;
    };
    j["status"] = json!("placed");
    j["frames"] = json!([a, b]);
    j["pts_s"] = json!([r6(ix.pts_s(a)), r6(if b < ix.frames() { ix.pts_s(b) } else { ix.end_s() })]);
    j["window_s"] = json!(m.window_s.map(|w| [r6(w.0), r6(w.1)]));
    j["anchor"] = json!(m.anchor);
    let in_w: Vec<usize> = shown.iter().copied().filter(|&k| a <= k && k < b).collect();
    let alerts: Vec<&index::Alert> = ix.alerts.iter().filter(|x| relevant(x, sel) && overlaps((a, b), (x.first, x.end))).collect();
    let alerts_shown = alerts.iter().filter(|x| in_w.iter().any(|&k| x.first <= k && k < x.end)).count();
    let trans: Vec<&index::Transition> = ix.transitions.iter().filter(|t| overlaps((a, b), (t.first, t.end))).collect();
    let quiet_t: Vec<&&index::Transition> = trans.iter().filter(|t| !alerted(ix, t, sel)).collect();
    let t_shown = |ts: &[&index::Transition]| ts.iter().filter(|t| in_w.iter().any(|&k| t.first.saturating_sub(1) <= k && k < t.end)).count();
    let quiet_frames = (a..b).filter(|&k| k > 0 && ix.activity.changed[k] < index::ACTIVITY_MIN_PX).count();
    let mut by_class: BTreeMap<&str, usize> = BTreeMap::new();
    for x in &alerts {
        *by_class.entry(x.class.as_str()).or_default() += 1;
    }
    let gaps: Vec<Value> = ix
        .alerts
        .iter()
        .filter(|x| x.class == "timing_gap" && overlaps((a, b), (x.first, x.end)))
        .take(LISTED)
        .map(|x| json!({"frames": [x.first, x.end], "source": x.source, "status": x.status, "note": x.note}))
        .collect();
    let holds: Vec<Value> = ix
        .holds
        .iter()
        .filter(|h| overlaps((a, b), (h.first, h.end)))
        .take(LISTED)
        .map(|h| json!({"frames": [h.first, h.end], "pause": h.pause, "cause": h.cause}))
        .collect();
    let cov = |c: &index::Analysed, what: &str| -> Value {
        if c.status == "not_run" {
            json!({"status": "not_analysed", "why": c.why})
        } else if b <= c.complete_until && b <= c.frames[1] {
            json!({"status": "complete"})
        } else {
            json!({"status": "partial", "why": c.why.clone().unwrap_or_else(|| format!("{what} lists are complete only before frame {}", c.complete_until))})
        }
    };
    let region_cov = match sel {
        None => Value::Null,
        Some(s) => match s.ix {
            Some(r) if r.tracked => json!({"status": "tracked", "observations_until": r.obs_until}),
            Some(r) => json!({"status": "not_tracked", "why": r.why_not_tracked}),
            None => {
                json!({"status": "not_tracked", "why": "a box given at query time: the index has no track or region events for it (rebuild the index with --target for them)"})
            }
        },
    };
    let ids: BTreeSet<usize> = accepted.iter().filter(|&&i| pl.order[i].moments.contains(&mi)).copied().collect();
    j["coverage"] = json!({
        "frames": b - a,
        "frames_shown": in_w.len(),
        "shown": in_w,
        "images": ids.len(),
        "quiet_frames": quiet_frames,
        "transitions": {"total": trans.len(), "shown": t_shown(&trans), "without_alerts": quiet_t.len(), "without_alerts_shown": t_shown(&quiet_t.iter().map(|t| **t).collect::<Vec<_>>())},
        "alerts": {"total": alerts.len(), "shown": alerts_shown, "by_class": by_class},
        "timing_gaps": gaps,
        "holds": holds,
        "alert_lists": {"track": cov(&ix.coverage.track, "motion track"), "cadence": cov(&ix.coverage.cadence, "motion cadence")},
        "region": region_cov,
        "denominators": "frames: frames on screen in the window; shown: of them, frames with an image; transitions and alerts: those overlapping the window, shown when an image lies inside them",
    });
    j
}

fn next_window(ix: &Index, pl: &Plan, first_omitted: &[usize], ms: &[Moment]) -> Value {
    if !first_omitted.is_empty() {
        let ps: Vec<usize> = first_omitted.iter().map(|&i| pl.order[i].pos).collect();
        let (a, b) = (*ps.iter().min().unwrap(), *ps.iter().max().unwrap() + 1);
        return json!({"frames": [a, b], "pts_s": [r6(ix.pts_s(a)), r6(if b < ix.frames() { ix.pts_s(b) } else { ix.end_s() })],
                      "why": "the highest-ranked evidence the budget left out", "classes": first_omitted.iter().map(|&i| pl.order[i].class).collect::<BTreeSet<_>>()});
    }
    let end = ms.iter().filter_map(|m| m.frames.map(|f| f.1)).max();
    if let Some(e) = end {
        if let Some(t) = ix.transitions.iter().find(|t| t.first >= e) {
            return json!({"frames": [t.first, t.end], "pts_s": [r6(ix.pts_s(t.first)), r6(if t.end < ix.frames() { ix.pts_s(t.end) } else { ix.end_s() })],
                          "why": "everything chosen was shown: the next transition after the window"});
        }
    }
    json!({"frames": null, "why": "everything chosen was shown and no transition follows the window"})
}

/// A plain-text summary of a query report.
pub fn text(r: &Value) -> String {
    let mut s = String::new();
    if let Some(e) = r.get("error") {
        s.push_str(&format!("{}\n", e.as_str().unwrap_or("")));
        if let Some(rs) = r["index"]["reasons"].as_array() {
            for x in rs {
                s.push_str(&format!("  {}\n", x.as_str().unwrap_or("")));
            }
        }
        return s;
    }
    s.push_str(&format!(
        "index {} ({})  images {}/{}  bytes {}/{}  decoded samples {} of {} frames\n",
        r["index"]["file"].as_str().unwrap_or(""),
        r["index"]["status"].as_str().unwrap_or(""),
        r["budget"]["images"],
        r["budget"]["max_images"],
        r["budget"]["bytes"],
        r["budget"]["max_bytes"],
        r["cost"]["decoded_samples"],
        r["cost"]["frames_total"]
    ));
    for m in r["moments"].as_array().into_iter().flatten() {
        s.push_str(&format!(
            "moment {} {} {}: frames {} shown {}/{}  alerts {}/{}\n",
            m["index"],
            m["kind"].as_str().unwrap_or(""),
            m["key"],
            m["frames"],
            m["coverage"]["frames_shown"],
            m["coverage"]["frames"],
            m["coverage"]["alerts"]["shown"],
            m["coverage"]["alerts"]["total"]
        ));
    }
    for e in r["evidence"].as_array().into_iter().flatten() {
        s.push_str(&format!(
            "  {}  pos {}  {} s  crop {}  {} ({} bytes)\n",
            e["file"].as_str().unwrap_or(""),
            e["pos"],
            e["pts_s"],
            e["crop"],
            e["class"].as_str().unwrap_or(""),
            e["bytes"]
        ));
    }
    s.push_str(&format!("omitted {}  next window {}\ntokens: not measured\n", r["omitted_total"], r["next_window"]["frames"]));
    s
}
