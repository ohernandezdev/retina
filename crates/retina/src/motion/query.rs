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
use sha2::{Digest, Sha256};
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

/// A candidate image: its frame, whether it is the overview, and its crop.
type Key = (usize, bool, [u32; 4]);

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

impl Cand {
    fn key(&self) -> Key {
        (self.pos, self.overview, self.rect)
    }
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

/// For each transition, whether a relevant alert lies in it (or starts on the frame after its
/// last): one sweep over the alerts sorted by start, O((transitions + alerts) log alerts).
fn alerted_flags(ix: &Index, sel: Option<&RegionSel>) -> Vec<bool> {
    let mut iv: Vec<(usize, usize)> = ix.alerts.iter().filter(|a| relevant(a, sel)).map(|a| (a.first.saturating_sub(1), a.end)).collect();
    iv.sort_unstable();
    let mut max_end = Vec::with_capacity(iv.len());
    let mut m = 0usize;
    for &(_, e) in &iv {
        m = m.max(e);
        max_end.push(m);
    }
    ix.transitions
        .iter()
        .map(|t| {
            let k = iv.partition_point(|x| x.0 < t.end);
            k > 0 && max_end[k - 1] > t.first
        })
        .collect()
}

/// Merges intervals `[a, b)` (sorted afterwards); returns them disjoint.
fn merge_iv(mut v: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    v.sort_unstable();
    let mut out: Vec<(usize, usize)> = vec![];
    for (a, b) in v {
        match out.last_mut() {
            Some(l) if a <= l.1 => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// What the plan needs, computed once.
struct Ctx<'a> {
    ix: &'a Index,
    ms: &'a [Moment],
    sel: Option<&'a RegionSel<'a>>,
    crops: Vec<Option<([u32; 4], &'static str)>>,
    full: [u32; 4],
    alerted: Vec<bool>,
}

impl Ctx<'_> {
    /// The framing of the first moment that overlaps frames [a, b).
    fn span_crop(&self, a: usize, b: usize) -> ([u32; 4], &'static str) {
        self.ms
            .iter()
            .enumerate()
            .find(|(_, m)| m.frames.is_some_and(|w| overlaps(w, (a, b))))
            .and_then(|(i, _)| self.crops[i])
            .unwrap_or((self.full, "whole_picture"))
    }
    fn in_moments(&self, k: usize) -> BTreeSet<usize> {
        self.ms.iter().enumerate().filter(|(_, m)| m.frames.is_some_and(|(a, b)| a <= k && k < b)).map(|(i, _)| i).collect()
    }
    /// The first moment window that overlaps [a, b).
    fn window_of(&self, a: usize, b: usize) -> Option<(usize, usize)> {
        self.ms.iter().filter_map(|m| m.frames).find(|w| overlaps(*w, (a, b)))
    }
}

/// The candidates of a query, ranked, and how many there are in all.
struct Plan {
    /// The first candidates in rank order, each once (at most LIST_LIMIT).
    listed: Vec<Cand>,
    /// Distinct candidates of the whole request (listed or not).
    total: usize,
    /// Distinct critical frames, and how many images were reserved for unalerted transitions.
    critical_frames: usize,
    reserve: usize,
}

/// Candidates listed (ranked, with reasons) at most; the rest are counted.
const LIST_LIMIT: usize = MAX_IMAGES + SPARE + LISTED;
/// Steps the lazy streams may take while listing (the totals are counted apart).
const LIST_STEPS: usize = 4_000_000;

fn plan(cx: &Ctx, q: &Q, critical: &[(usize, usize)]) -> Plan {
    let ix = cx.ix;
    let n = ix.frames();
    let inc = |s: &str| q.include.contains(s);
    let pad_or_full = |b: [f64; 4]| {
        let p = pad(b, ix.media.width, ix.media.height);
        if p[2] as f64 * p[3] as f64 > 0.6 * ix.media.width as f64 * ix.media.height as f64 {
            (cx.full, "whole_picture")
        } else {
            (p, "transition_area")
        }
    };
    // Critical windows, merged: each frame once. Its crop: the region's over the merged window,
    // or the framing of the first moment holding the frame.
    let cw = merge_iv(critical.to_vec());
    let cw_crop: Vec<Option<([u32; 4], &'static str)>> = cw.iter().map(|&(a, b)| cx.sel.map(|_| crop_for(ix, cx.sel, a, b))).collect();
    let crit_rect = |ci: usize, k: usize| cw_crop[ci].unwrap_or_else(|| cx.span_crop(k, k + 1));
    let critical_frames: usize = cw.iter().map(|c| c.1 - c.0).sum();
    // The moment windows.
    let wins: Vec<(usize, usize)> = cx.ms.iter().filter_map(|m| m.frames).collect();
    // Unalerted transitions (first changed frame, then the frame before), inside their window.
    let mut u0 = vec![];
    let mut u1 = vec![];
    if inc("critical_transitions") || inc("ordered_crops") {
        for (ti, t) in ix.transitions.iter().enumerate() {
            if cx.alerted[ti] {
                continue;
            }
            let Some(w) = cx.window_of(t.first, t.end) else { continue };
            let (rect, basis) = match cx.sel {
                Some(_) => cx.span_crop(t.first, t.end),
                None => pad_or_full(t.bbox.map(|x| x as f64)),
            };
            let k0 = t.first.max(w.0);
            let mk = |k: usize, what: &str| Cand {
                pos: k,
                overview: false,
                rect,
                class: "unalerted_transition",
                reasons: vec![format!("transition {}..{} raised no alert: {what}", t.first, t.end)],
                moments: cx.in_moments(k),
                alerts: BTreeSet::new(),
                transition: Some(ti),
                basis,
            };
            u0.push(mk(k0, if k0 == t.first { "its first changed frame" } else { "its first frame in the window" }));
            if k0 > w.0 {
                u1.push(mk(k0 - 1, "the frame before it"));
            }
        }
    }
    // Alerts in the moments, in rank order, in passes: first frame, frame before, frame after,
    // each inside the window that holds the alert.
    let mut al: Vec<&index::Alert> = ix
        .alerts
        .iter()
        .filter(|a| relevant(a, cx.sel) && wins.iter().any(|w| overlaps(*w, (a.first, a.end))))
        .filter(|a| if a.class == "timing_gap" { inc("timing_gaps") } else { inc("critical_transitions") || inc("ordered_crops") })
        .collect();
    al.sort_by_key(|a| (rank(a), a.first, a.id));
    let mut av = vec![];
    for pass in 0..3 {
        for a in &al {
            let Some(w) = cx.window_of(a.first, a.end) else { continue };
            let k0 = a.first.max(w.0);
            let k = match pass {
                0 => Some(k0),
                1 => k0.checked_sub(1).filter(|&k| k >= w.0),
                _ => Some(k0 + 1).filter(|&k| k < w.1 && k < n),
            };
            let Some(k) = k else { continue };
            let (rect, basis) = match (cx.sel, a.bbox, a.scope.as_str()) {
                (None, Some(b), "region") => (pad(b, ix.media.width, ix.media.height), "alert_box"),
                _ => cx.span_crop(a.first, a.end),
            };
            let what = ["at its first frame in the window", "the frame before it", "the frame after it"][pass];
            av.push(Cand {
                pos: k,
                overview: false,
                rect,
                class: if a.class == "timing_gap" { "timing_gap" } else { "alert" },
                reasons: vec![format!("{} {} ({}, frames {}..{}): {what}", a.class, a.status, a.source, a.first, a.end)],
                moments: cx.in_moments(k),
                alerts: [a.id].into(),
                transition: None,
                basis,
            });
        }
    }
    let ov: Option<Cand> = inc("scene_overview").then(|| cx.ms.iter().find_map(|m| m.anchor).or(cw.first().map(|c| c.0))).flatten().map(|k| Cand {
        pos: k,
        overview: true,
        rect: cx.full,
        class: "overview",
        reasons: vec!["the whole picture, scaled down, at the first moment".into()],
        moments: cx.in_moments(k),
        alerts: BTreeSet::new(),
        transition: None,
        basis: "whole_picture",
    });
    let s = q.max_images.saturating_sub(critical_frames + ov.is_some() as usize);
    let reserve = if u0.is_empty() || s < 2 { 0 } else { u0.len().min((s / 3).max(1)) };
    let ordered = inc("ordered_crops");

    // Every candidate key, counted exactly: critical frames and ordered crops as intervals per
    // crop, the explicit ones (overview, reserve, alerts) one by one.
    let mut by_rect: BTreeMap<[u32; 4], Vec<(usize, usize)>> = BTreeMap::new();
    for (ci, &(a, b)) in cw.iter().enumerate() {
        match cw_crop[ci] {
            Some((r, _)) => by_rect.entry(r).or_default().push((a, b)),
            None => {
                // Split where the first moment holding a frame changes.
                let mut cuts: Vec<usize> = vec![a, b];
                for w in &wins {
                    for x in [w.0, w.1] {
                        if a < x && x < b {
                            cuts.push(x);
                        }
                    }
                }
                cuts.sort_unstable();
                cuts.dedup();
                for p in cuts.windows(2) {
                    by_rect.entry(cx.span_crop(p[0], p[0] + 1).0).or_default().push((p[0], p[1]));
                }
            }
        }
    }
    if ordered {
        for (mi, m) in cx.ms.iter().enumerate() {
            if let (Some(w), Some(_)) = (m.frames, m.anchor) {
                by_rect.entry(cx.crops[mi].map_or(cx.full, |c| c.0)).or_default().push(w);
            }
        }
    }
    let by_rect: BTreeMap<[u32; 4], Vec<(usize, usize)>> = by_rect.into_iter().map(|(r, v)| (r, merge_iv(v))).collect();
    let covered = |k: &Key| {
        !k.1 && by_rect.get(&k.2).is_some_and(|v| {
            let i = v.partition_point(|x| x.1 <= k.0);
            i < v.len() && v[i].0 <= k.0
        })
    };
    let mut explicit: std::collections::HashSet<Key> = Default::default();
    for c in ov.iter().chain(&u0).chain(&u1).chain(&av) {
        if !covered(&c.key()) {
            explicit.insert(c.key());
        }
    }
    let total = by_rect.values().flatten().map(|x| x.1 - x.0).sum::<usize>() + explicit.len();

    // The ranked list, lazily: critical frames (one per merged window in turn), the overview, the
    // reserve, the alerts, the ordered crops (one per moment in turn), the rest of the reserve.
    let mut listed: Vec<Cand> = vec![];
    let mut at: std::collections::HashMap<Key, usize> = Default::default();
    let mut steps = 0usize;
    let mut add = |c: Cand, listed: &mut Vec<Cand>| -> bool {
        steps += 1;
        match at.get(&c.key()) {
            Some(&i) => {
                let o = &mut listed[i];
                if o.reasons.len() < 8 {
                    o.reasons.extend(c.reasons);
                }
                o.moments.extend(c.moments);
                o.alerts.extend(c.alerts);
                o.transition = o.transition.or(c.transition);
            }
            None => {
                at.insert(c.key(), listed.len());
                listed.push(c);
            }
        }
        listed.len() < LIST_LIMIT && steps < LIST_STEPS
    };
    'fill: {
        let longest = cw.iter().map(|c| c.1 - c.0).max().unwrap_or(0);
        for i in 0..longest {
            for (ci, c) in cw.iter().enumerate() {
                let k = c.0 + i;
                if k < c.1 {
                    let (rect, basis) = crit_rect(ci, k);
                    let cand = Cand {
                        pos: k,
                        overview: false,
                        rect,
                        class: "critical_window",
                        reasons: vec![format!("inside critical window {}..{} (protected)", c.0, c.1)],
                        moments: cx.in_moments(k),
                        alerts: BTreeSet::new(),
                        transition: None,
                        basis,
                    };
                    if !add(cand, &mut listed) {
                        break 'fill;
                    }
                }
            }
        }
        let (u_first, u_rest): (Vec<Cand>, Vec<Cand>) = {
            let all: Vec<Cand> = u0.iter().chain(&u1).cloned().collect();
            let r = reserve.min(all.len());
            (all[..r].to_vec(), all[r..].to_vec())
        };
        for c in ov.clone().into_iter().chain(u_first).chain(av.iter().cloned()) {
            if !add(c, &mut listed) {
                break 'fill;
            }
        }
        if ordered {
            let longest = cx.ms.iter().filter_map(|m| m.frames.map(|(a, b)| b - a)).max().unwrap_or(0);
            for step in 0..(2 * longest + 1) {
                for (mi, m) in cx.ms.iter().enumerate() {
                    let (Some((a, b)), Some(c)) = (m.frames, m.anchor) else { continue };
                    let off = step.div_ceil(2) as i64 * if step % 2 == 1 { 1 } else { -1 };
                    let k = c as i64 + off;
                    if k < a as i64 || k >= b as i64 {
                        continue;
                    }
                    let (rect, basis) = cx.crops[mi].unwrap_or((cx.full, "whole_picture"));
                    let cand = Cand {
                        pos: k as usize,
                        overview: false,
                        rect,
                        class: "ordered",
                        reasons: vec![format!("moment {mi}: {} frame{} from its anchor {c}", off.abs(), if off.abs() == 1 { "" } else { "s" })],
                        moments: [mi].into(),
                        alerts: BTreeSet::new(),
                        transition: None,
                        basis,
                    };
                    if !add(cand, &mut listed) {
                        break 'fill;
                    }
                }
            }
        }
        for c in u_rest {
            if !add(c, &mut listed) {
                break 'fill;
            }
        }
    }
    Plan { listed, total, critical_frames, reserve }
}

/// A writer that refuses bytes past `cap`: the encoder then stops (`over`).
struct Capped {
    buf: Vec<u8>,
    cap: u64,
    over: bool,
}

impl std::io::Write for Capped {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.buf.len() as u64 + b.len() as u64 > self.cap {
            self.over = true;
            return Err(std::io::Error::other("over the byte cap"));
        }
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// An encoded image, or how far it got before it could not fit.
enum Png {
    Fits(Vec<u8>),
    /// It needs more than this many bytes (the first number); the second is how many were held
    /// in memory when it stopped.
    Over(u64, u64),
}

/// The size of the chunks a PNG's compressed data goes out in.
const PNG_CHUNK: u64 = 64 << 10;

/// Writes the PNG of `img` into `w`, deterministic for the same pixels, its compressed data in
/// chunks of [`PNG_CHUNK`] bytes.
fn png_into(img: &Rgb, w: &mut impl std::io::Write) -> std::result::Result<(), png::EncodingError> {
    use std::io::Write;
    let mut enc = png::Encoder::new(w, img.w as u32, img.h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Default);
    let mut hw = enc.write_header()?;
    let mut sw = hw.stream_writer_with_size(PNG_CHUNK as usize)?;
    sw.write_all(&img.data).map_err(png::EncodingError::from)?;
    sw.finish()?;
    Ok(())
}

/// PNG of an image, stopping as soon as it passes `cap` bytes (the work spent on an image that
/// cannot fit is bounded by the cap plus one chunk).
fn png_capped(img: &Rgb, cap: u64) -> Result<Png> {
    let mut out = Capped { buf: Vec::new(), cap, over: false };
    let r = png_into(img, &mut out);
    // A refused write is never taken as done, even when the encoder reports success (it may
    // swallow the error of its last write): what it wrote then is incomplete.
    match r {
        _ if out.over => Ok(Png::Over(cap + 1, out.buf.len() as u64)),
        Ok(()) => Ok(Png::Fits(out.buf)),
        Err(e) => Err(anyhow!("cannot encode a PNG: {e}")),
    }
}

/// A writer into a file that takes exactly `len` bytes and hashes them: the second encoding of an
/// image goes straight to its file and must equal the first, byte for byte.
struct Exact<'a> {
    f: &'a mut std::fs::File,
    len: u64,
    n: u64,
    h: Sha256,
    /// Why a write was refused or failed (the encoder may swallow the error of its last write).
    failed: Option<String>,
}

impl std::io::Write for Exact<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.n + b.len() as u64 > self.len {
            self.failed = Some(format!("more than the {} bytes of the first encoding", self.len));
            return Err(std::io::Error::other("longer than the first encoding"));
        }
        if let Err(e) = self.f.write_all(b) {
            self.failed = Some(e.to_string());
            return Err(e);
        }
        self.h.update(b);
        self.n += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.f.flush()
    }
}

/// Encodes `img` again into the new file `f`; fails unless the bytes are those of the first
/// encoding (`len` bytes with SHA-256 `digest`).
fn png_exact(img: &Rgb, f: &mut std::fs::File, len: u64, digest: &[u8; 32]) -> std::result::Result<(), String> {
    let mut w = Exact { f, len, n: 0, h: Sha256::new(), failed: None };
    let r = png_into(img, &mut w);
    if let Some(why) = w.failed.take() {
        return Err(why);
    }
    r.map_err(|e| e.to_string())?;
    let got: [u8; 32] = w.h.finalize().into();
    if w.n != len || &got != digest {
        return Err(format!("{} bytes that differ from the first encoding's {len}", w.n));
    }
    Ok(())
}

/// Creates the new file `p`, fills it and syncs it.
fn write_new(p: &Path, fill: impl FnOnce(&mut std::fs::File) -> Result<()>) -> Result<()> {
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(p).with_context(|| format!("cannot create {}", file_name(p)))?;
    fill(&mut f)?;
    f.sync_all().with_context(|| format!("cannot write {}", file_name(p)))?;
    Ok(())
}

/// Encoded bytes held in memory during a query: the cache of finished images, and the one image
/// being encoded.
#[derive(Default)]
struct Held {
    cache: u64,
    cache_peak: u64,
    image_peak: u64,
    live_peak: u64,
}

impl Held {
    /// An image in progress holds `n` bytes besides the cache.
    fn image(&mut self, n: u64) {
        self.image_peak = self.image_peak.max(n);
        self.live_peak = self.live_peak.max(self.cache + n);
    }
    fn add(&mut self, n: u64) {
        self.cache += n;
        self.cache_peak = self.cache_peak.max(self.cache);
        self.live_peak = self.live_peak.max(self.cache);
    }
    fn release(&mut self, n: u64) {
        self.cache -= n;
    }
}

/// A crop of a decoded picture; the rectangle must lie inside it (never clamped silently).
fn crop_rgb(img: &Rgb, r: [u32; 4]) -> Result<Rgb> {
    if r[2] == 0 || r[3] == 0 || r[0] as usize + r[2] as usize > img.w || r[1] as usize + r[3] as usize > img.h {
        bail!("internal: the crop {r:?} does not lie inside the {}x{} picture", img.w, img.h);
    }
    let rect = crate::util::Rect::new(r[0] as i32, r[1] as i32, (r[0] + r[2]) as i32, (r[1] + r[3]) as i32);
    let c = img.crop(&rect);
    if (c.w, c.h) != (r[2] as usize, r[3] as usize) {
        bail!("internal: the crop {r:?} gave {}x{}", c.w, c.h);
    }
    Ok(c)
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

/// Encoded bytes kept in memory between encoding and writing, at most; past it, an accepted
/// image is encoded again (same pixels, same bytes) when it is written.
const CACHE_BYTES: u64 = 64 << 20;

/// `retina motion query`: (report, exit status).
pub fn query(o: &Opts) -> Result<(Value, i32)> {
    query_with(o, None)
}

/// [`query`], telling `obs` each stage (tests).
pub fn query_with(o: &Opts, obs: index::Observer) -> Result<(Value, i32)> {
    query_with_cache(o, obs, CACHE_BYTES)
}

/// [`query_with`] with a cache of encoded images smaller than the 64 MiB one (tests that need
/// a second pass on small pictures); a larger value is taken as 64 MiB.
pub fn query_with_cache(o: &Opts, obs: index::Observer, cache_bytes: u64) -> Result<(Value, i32)> {
    let cache_limit = cache_bytes.min(CACHE_BYTES);
    let t_all = Instant::now();
    let q = merge(o)?;
    let out = o.out.clone().ok_or_else(|| usage("give --out DIR: a new directory for the evidence"))?;
    if std::fs::symlink_metadata(&out).is_ok() {
        return Err(usage(format!(
            "--out {} exists: give a new path; the evidence is published there only when complete, never over anything",
            file_name(&out)
        )));
    }
    let input = q.input.clone().expect("merge checks the session");
    // 1. Input validation: the session's files, held open, and their fingerprints.
    let t = Instant::now();
    let src = index::resolve(&input, o.media.as_deref())?;
    let ipath = o.index.clone().unwrap_or_else(|| src.default_index.clone());
    let protect = index::Protect { request: o.request.clone(), out: Some(out.clone()) };
    if o.reindex {
        // A rebuild may replace only a Retina index: anything else is refused before any work.
        index::preflight(&ipath, &src, &protect)?;
    } else {
        index::check_index_path(&ipath, &src, &protect)?;
    }
    let pins = super::pin::Pins::open(&src)?;
    index::tell(obs, index::Stage::Held);
    let t_resolve = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let cur = pins.source(&src)?;
    index::tell(obs, index::Stage::Hashed);
    let t_hash = t.elapsed().as_secs_f64();
    let asked = !o.targets.is_empty() || o.method.is_some() || o.max_side.is_some();
    let want = if asked { Some(index::settings(o.method.as_deref(), o.max_side, &o.targets)?) } else { None };
    // 2. Index read.
    let t = Instant::now();
    let fresh_against = |r: Result<(Index, u64), Unusable>, w: Option<&index::Settings>| {
        r.and_then(|(ix, bytes)| {
            let why = index::stale_reasons(&ix, &cur, w);
            if why.is_empty() {
                Ok((ix, bytes))
            } else {
                Err(Unusable::Stale(why))
            }
        })
    };
    let mut read = fresh_against(index::read(&ipath), want.as_ref());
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
        // Rebuild from the same held files, with the settings asked for, else those of the
        // unusable index when it could be read.
        let old = match u {
            Unusable::Stale(_) => index::read(&ipath).ok().map(|x| x.0.settings),
            _ => None,
        };
        let s = want.clone().or(old).unwrap_or(index::settings(None, None, &[])?);
        let (r, code) = index::index_cmd_with(
            &index::BuildOpts {
                input: input.clone(),
                media: o.media.clone(),
                index: Some(ipath.clone()),
                targets: s.targets.clone(),
                method: Some(s.method.clone()),
                max_side: Some(s.max_side),
                force: true,
                protect: protect.clone(),
            },
            Some(&pins),
            obs,
        )?;
        if code != 0 {
            return Ok((r, code));
        }
        rebuilt = Some(json!({"previous": unusable_json(&ipath, u), "build": {"summary": r["summary"], "coverage": r["coverage"], "cost": r["cost"]}}));
        let t = Instant::now();
        read = fresh_against(index::read(&ipath), Some(&s));
        t_read = t.elapsed().as_secs_f64();
    }
    let (ix, ix_bytes) = read.map_err(|u| anyhow!("the rebuilt index cannot be used: {:?}", u.reasons()))?;
    let n = ix.frames();

    // The media as indexed, before any planning: frames, timestamps and picture size.
    let mut v = crate::media::decode::Video::open(&pins.media.read_path).with_context(|| format!("cannot decode {}", file_name(&src.media)))?;
    v.hwaccel = crate::media::hwdec::Request::parse(Some("none"), None).expect("none is a known hwaccel");
    // Decoded pictures wait for the encoder in a queue of at most 64 MiB, as in motion track.
    v.mapped_buffer = Some(super::regions::QUEUE_BYTES);
    v.strict_queue = true;
    if v.frames() != n {
        bail!("the decoder sees {} frames and the index {n}: the media cannot be read as indexed", v.frames());
    }
    if (v.width, v.height) != (ix.media.width, ix.media.height) {
        bail!("the decoder sees {}x{} pictures and the index {}x{}: the media cannot be read as indexed", v.width, v.height, ix.media.width, ix.media.height);
    }
    let tol = ix.tick_s().max(1e-3);
    if let Some(k) = (0..n).find(|&k| (v.pts[k] - ix.pts_s(k)).abs() > tol) {
        bail!("the decoder places frame {k} at {:.6} s and the index at {:.6} s: the media cannot be read as indexed", v.pts[k], ix.pts_s(k));
    }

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
    let cx = Ctx {
        ix: &ix,
        ms: &ms,
        sel: sel.as_ref(),
        crops: ms.iter().map(|m| m.frames.map(|(a, b)| crop_for(&ix, sel.as_ref(), a, b))).collect(),
        full: [0, 0, ix.media.width, ix.media.height],
        alerted: alerted_flags(&ix, sel.as_ref()),
    };
    let pl = plan(&cx, &q, &critical);

    // 3. Decoding and encoding, pass 1: the candidates that may fit, each encoded only until it
    // passes the byte limit. Finished images are kept in memory up to `cache_limit` bytes; the
    // others keep only their size and SHA-256, and are encoded again when they are written.
    let attempt: Vec<usize> = if q.max_images == 0 || q.max_bytes < MIN_PNG { vec![] } else { (0..pl.listed.len().min(q.max_images + SPARE)).collect() };
    let t = Instant::now();
    let mut sizes: BTreeMap<usize, (Option<u64>, Option<u64>, [usize; 2])> = BTreeMap::new();
    let mut cache: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let mut digests: BTreeMap<usize, [u8; 32]> = BTreeMap::new();
    let mut held = Held::default();
    let mut decoded_samples = 0usize;
    let mut delivered = 0usize;
    let mut t_encode = 0.0;
    let (full, matrix) = (v.info.full_range, v.info.matrix);
    let (mw, mh) = (v.width as usize, v.height as usize);
    let per = v.info.width as u64 * v.info.height as u64;
    let decode = |want: &[usize], f: &mut dyn FnMut(usize, Rgb) -> Result<()>| -> Result<(usize, usize)> {
        if want.is_empty() {
            return Ok((0, 0));
        }
        let work = v.work(want);
        let mut got = 0usize;
        let mut err: Option<anyhow::Error> = None;
        v.decode(
            want,
            mw * mh * 3,
            |_, p| crate::media::frame::to_rgb(p, full, matrix),
            |d, img| {
                got += 1;
                if err.is_none() {
                    if let Err(e) = f(d, img) {
                        err = Some(e);
                    }
                }
            },
        )
        .with_context(|| format!("cannot decode {}", file_name(&src.media)))?;
        if let Some(e) = err {
            return Err(e);
        }
        if got != want.len() {
            bail!("{got} of the {} frames chosen could be decoded: the media may be truncated or damaged", want.len());
        }
        Ok((if per > 0 { (work.pixels / per) as usize } else { 0 }, got))
    };
    let picture = |c: &Cand, img: &Rgb| -> Result<Rgb> {
        if c.overview {
            let (w, h) = overview_size(img.w, img.h);
            Ok(img.resize(w, h))
        } else {
            crop_rgb(img, c.rect)
        }
    };
    let by_pos = |set: &[usize]| -> BTreeMap<usize, Vec<usize>> {
        set.iter().fold(BTreeMap::new(), |mut m, &i| {
            m.entry(pl.listed[i].pos).or_default().push(i);
            m
        })
    };
    {
        let groups = by_pos(&attempt);
        let want_pos: Vec<usize> = groups.keys().copied().collect();
        let (ds, got) = decode(&want_pos, &mut |d, img| {
            let te = Instant::now();
            for &i in groups.get(&d).map(|x| x.as_slice()).unwrap_or(&[]) {
                let pic = picture(&pl.listed[i], &img)?;
                match png_capped(&pic, q.max_bytes)? {
                    Png::Fits(b) => {
                        let len = b.len() as u64;
                        held.image(len);
                        if held.cache + len <= cache_limit {
                            held.add(len);
                            cache.insert(i, b);
                        } else {
                            digests.insert(i, Sha256::digest(&b).into());
                        }
                        sizes.insert(i, (Some(len), None, [pic.w, pic.h]));
                    }
                    Png::Over(at_least, kept) => {
                        held.image(kept);
                        sizes.insert(i, (None, Some(at_least), [pic.w, pic.h]));
                    }
                }
            }
            t_encode += te.elapsed().as_secs_f64();
            Ok(())
        })?;
        decoded_samples += ds;
        delivered += got;
    }
    index::tell(obs, index::Stage::Decoded);
    let t_pass1 = t.elapsed().as_secs_f64();

    // Acceptance in rank order: the image count, then the actual bytes.
    let mut accepted: Vec<usize> = vec![];
    let mut omitted: Vec<Value> = vec![];
    let mut omitted_total = 0usize;
    let mut omitted_by: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut used = 0u64;
    let mut first_omitted: Vec<usize> = vec![];
    let state_reason = |accepted: usize, used: u64| -> (&'static str, String) {
        if accepted >= q.max_images {
            ("max_images", format!("the image budget ({}) is spent", q.max_images))
        } else if q.max_bytes.saturating_sub(used) < MIN_PNG {
            ("max_bytes", format!("{} bytes left: no PNG is that small", q.max_bytes.saturating_sub(used)))
        } else {
            ("not_attempted", format!("ranked below the {} candidates encoded for this budget", q.max_images + SPARE))
        }
    };
    for (i, c) in pl.listed.iter().enumerate() {
        let reason: Option<(&'static str, String)> = if accepted.len() >= q.max_images || q.max_bytes.saturating_sub(used) < MIN_PNG {
            Some(state_reason(accepted.len(), used))
        } else {
            match sizes.get(&i) {
                Some((Some(len), _, _)) if used + len <= q.max_bytes => {
                    used += len;
                    accepted.push(i);
                    None
                }
                Some((Some(len), _, _)) => Some(("max_bytes", format!("its {len} bytes exceed the {} left", q.max_bytes - used))),
                Some((None, Some(at_least), _)) => Some(("max_bytes", format!("it needs more than {} bytes: more than the whole byte limit", at_least - 1))),
                _ => Some(state_reason(accepted.len(), used)),
            }
        };
        if let Some((code, why)) = reason {
            omitted_total += 1;
            *omitted_by.entry(code).or_default() += 1;
            if first_omitted.len() < 16 {
                first_omitted.push(i);
            }
            if omitted.len() < LISTED {
                let sz = sizes.get(&i);
                omitted.push(
                    json!({"pos": c.pos, "pts": ix.media.pts[c.pos], "pts_s": r6(ix.pts_s(c.pos)), "class": c.class, "rank": i, "reason": code, "why": why,
                                    "selected_for": c.reasons, "bytes": sz.and_then(|s| s.0), "bytes_at_least": sz.and_then(|s| s.1)}),
                );
            }
        }
    }
    // Candidates past the list: counted, with the reason the final state gives them.
    let unlisted = pl.total.saturating_sub(pl.listed.len());
    if unlisted > 0 {
        let (code, _) = state_reason(accepted.len(), used);
        omitted_total += unlisted;
        *omitted_by.entry(code).or_default() += unlisted;
    }
    accepted.sort_by_key(|&i| (pl.listed[i].pos, !pl.listed[i].overview, pl.listed[i].rect));

    // Only what will be written stays: the bytes of images not accepted are released now.
    let keep: BTreeSet<usize> = accepted.iter().copied().collect();
    cache.retain(|i, b| {
        let k = keep.contains(i);
        if !k {
            held.release(b.len() as u64);
        }
        k
    });
    digests.retain(|i, _| keep.contains(i));

    // Everything read came from the held files: a change made to them in place fails the run.
    pins.check()?;

    // Write and publish.
    let t = Instant::now();
    let mut evidence = vec![];
    for (j, &i) in accepted.iter().enumerate() {
        let c = &pl.listed[i];
        let (len, _, size) = sizes[&i];
        let name = format!("images/e{j:02}_f{:06}_{}.png", c.pos, if c.overview { "overview" } else { "crop" });
        evidence.push(json!({
            "file": name, "pos": c.pos, "pts": ix.media.pts[c.pos], "pts_s": r6(ix.pts_s(c.pos)),
            "kind": if c.overview { "overview" } else { "crop" },
            "crop": c.rect, "crop_basis": c.basis,
            "size": size, "scale": if c.overview { r6(size[0] as f64 / ix.media.width as f64) } else { 1.0 },
            "class": c.class, "rank": i, "reasons": c.reasons,
            "moments": c.moments, "alerts": c.alerts, "transition": c.transition,
            "bytes": len,
        }));
    }
    // Sequences: crops of one framing in display order, with every skipped frame and timing gap.
    let median = ix.median_interval_s();
    let mut groups: BTreeMap<[u32; 4], Vec<usize>> = BTreeMap::new();
    for &i in &accepted {
        if !pl.listed[i].overview {
            groups.entry(pl.listed[i].rect).or_default().push(pl.listed[i].pos);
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
    let shown: BTreeSet<usize> = accepted.iter().map(|&i| pl.listed[i].pos).collect();
    let moment_json: Vec<Value> = ms.iter().enumerate().map(|(mi, m)| moment_report(&cx, mi, m, &shown, &accepted, &pl)).collect();
    let next = next_window(&ix, &pl, &first_omitted, &ms);
    let mut core = json!({
        "retina_motion": SCHEMA,
        "preview": index::PREVIEW,
        "command": "motion query",
        "report_version": REPORT_VERSION,
        "index": {"file": file_name(&ipath), "status": if rebuilt.is_some() { "rebuilt" } else { "fresh" }, "bytes": ix_bytes, "format": index::FORMAT, "algorithm": ix.algorithm,
                  "settings": ix.settings, "coverage": ix.coverage, "rebuilt": rebuilt},
        "media": {"name": ix.source.media_name, "width": ix.media.width, "height": ix.media.height, "frames": n, "time_base": format!("{}/{}", ix.media.time_base[0], ix.media.time_base[1]),
                  "first_pts_s": r6(ix.pts_s(0)), "end_s": r6(ix.end_s()), "median_interval_s": r6(median), "read_through_descriptor": super::pin::by_descriptor()},
        "query": {
            "window_s": q.window_s.map(|w| [w.0, w.1]), "frames": q.frames.map(|f| [f.0, f.1]), "action": q.action, "occurrence": q.occurrence,
            "animation": q.animation, "instance": q.instance, "object": q.object, "relative_ms": q.relative_ms.map(|r| [r.0, r.1]),
            "region": sel.as_ref().map(|s| json!({"id": s.id, "box": s.bbox, "source": s.source})),
            "critical_s": q.critical_s.iter().map(|c| [c.0, c.1]).collect::<Vec<_>>(), "critical_frames": merge_iv(critical.clone()).iter().map(|c| [c.0, c.1]).collect::<Vec<_>>(),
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
        "candidates_total": pl.total,
        "candidates_listed": pl.listed.len(),
        "critical_frames_total": pl.critical_frames,
        "candidates_note": format!("candidates are distinct (frame, crop) pairs; the first {} in rank order are ranked and listed with their reasons, the rest are counted, with the reason the budget's final state gives them", LIST_LIMIT),
        "next_window": next,
        "tokens": {"measured": false, "estimate": null, "why": "no model received these images; image token counts depend on the model's encoder and are measured apart, from a real request (RM-12)"},
        "claims": [
            "every image is a crop of a decoded frame at its original resolution, except the overview, which is the whole picture scaled down; no frame is blended, interpolated or skipped inside a listed sequence without being listed",
            "alerts, transitions, region boxes and action times come from the index: this query ran no detector",
            "an action or a run is placed on the media only through the index's alignment from two or more anchors; an unplaced one shows nothing",
            "the index and the pixels come from the same held media file; a change made to it in place while the query ran fails the query",
        ],
    });
    let meta_bytes = std::cell::Cell::new(0u64);
    let names: Vec<(usize, String)> = accepted.iter().zip(&evidence).map(|(&i, e)| (i, e["file"].as_str().unwrap_or_default().to_string())).collect();
    let core_for_file = core.clone();
    let mut t_pass2 = 0.0;
    let mut reencoded = 0usize;
    index::tell(obs, index::Stage::BeforePublish);
    // Into this run's private staging directory: first the cached images, each released once
    // written; then pass 2, the other accepted images encoded again from their frames straight
    // into their files, each checked against its first encoding (length and SHA-256). At most
    // the cache and one image are held at once; nothing is published unless every file is there.
    super::rm03::publish_new_as(&out, "retina-query", "images", |stage| {
        std::fs::create_dir(stage.join("images"))?;
        let mut written = 0usize;
        for (i, name) in &names {
            if let Some(b) = cache.remove(i) {
                write_new(&stage.join(name), |f| std::io::Write::write_all(f, &b).with_context(|| format!("cannot write {name}")))?;
                held.release(b.len() as u64);
                written += 1;
            }
        }
        index::tell(obs, index::Stage::Staged);
        let t = Instant::now();
        let again: Vec<usize> = names.iter().map(|x| x.0).filter(|i| digests.contains_key(i)).collect();
        if !again.is_empty() {
            let name_of: BTreeMap<usize, &str> = names.iter().map(|(i, n)| (*i, n.as_str())).collect();
            let groups = by_pos(&again);
            let want_pos: Vec<usize> = groups.keys().copied().collect();
            let res = decode(&want_pos, &mut |d, img| {
                for &i in groups.get(&d).map(|x| x.as_slice()).unwrap_or(&[]) {
                    let pic = picture(&pl.listed[i], &img)?;
                    let (name, len) = (name_of[&i], sizes[&i].0.unwrap_or(0));
                    held.image(PNG_CHUNK.min(len));
                    let r = write_new(&stage.join(name), |f| png_exact(&pic, f, len, &digests[&i]).map_err(|why| anyhow!("{name}: {why}")));
                    if let Err(e) = r {
                        // Another picture than in pass 1 means another source: say so when it is.
                        pins.check()?;
                        return Err(e.context(format!("frame {d} could not be written as encoded the first time")));
                    }
                    reencoded += 1;
                    written += 1;
                    index::tell(obs, index::Stage::Reencoded);
                }
                Ok(())
            });
            if res.is_err() {
                // A source changed while it was decoded again: say so first.
                pins.check()?;
            }
            let (ds, got) = res?;
            decoded_samples += ds;
            delivered += got;
        }
        t_pass2 = t.elapsed().as_secs_f64();
        // Every accepted image is there, complete.
        if written != names.len() {
            bail!("internal: {written} of the {} images were written", names.len());
        }
        for (i, name) in &names {
            let m = std::fs::symlink_metadata(stage.join(name))?;
            if !m.is_file() || Some(m.len()) != sizes[i].0 {
                bail!("internal: {name} holds {} bytes, not the {:?} encoded", m.len(), sizes[i].0);
            }
        }
        let meta = serde_json::to_vec_pretty(&core_for_file)?;
        meta_bytes.set(meta.len() as u64 + 1);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(stage.join("evidence.json"))?;
        std::io::Write::write_all(&mut f, &meta)?;
        std::io::Write::write_all(&mut f, b"\n")?;
        f.sync_all()?;
        // Last check before the move: the held files are still as read.
        pins.check()?;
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
        "stages_s": {"input_validation": r6(t_resolve), "hashing": r6(t_hash), "index_read": r6(t_read), "decode": r6((t_pass1 - t_encode).max(0.0)), "encode": r6(t_encode),
                     "second_pass": r6(t_pass2), "detector": 0.0, "write": r6((t_write - t_pass2).max(0.0)), "total": r6(t_all.elapsed().as_secs_f64())},
        "detector_s": 0.0,
        "media_bytes_hashed": cur.media.bytes,
        "index_bytes_read": ix_bytes,
        "decoded_samples": decoded_samples,
        "decoded_samples_basis": "the samples the decoder's plan reads for the frames encoded: each from the key picture before it (both passes)",
        "frames_delivered": delivered,
        "images_encoded_again": reencoded,
        "encoded_bytes_kept": held.live_peak,
        "encoded_bytes": {
            "cache_limit": cache_limit, "cache_peak": held.cache_peak, "image_peak": held.image_peak, "live_peak": held.live_peak,
            "basis": "encoded PNG bytes held in memory, over both passes: the cache of finished images (at most cache_limit), the one image being encoded (in pass 2 it goes straight to its file, one chunk at a time), and their largest sum (live_peak, also encoded_bytes_kept); the process's peak resident memory is max_rss_kib",
        },
        "frames_total": n,
        "cpu_s": cpu.map(r6),
        "max_rss_kib": rss,
    });
    Ok((core, 0))
}

fn moment_report(cx: &Ctx, mi: usize, m: &Moment, shown: &BTreeSet<usize>, accepted: &[usize], pl: &Plan) -> Value {
    let ix = cx.ix;
    let sel = cx.sel;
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
    let in_w: Vec<usize> = shown.range(a..b).copied().collect();
    let hit = |x0: usize, x1: usize| shown.range(x0..x1).next().is_some();
    let alerts: Vec<&index::Alert> = ix.alerts.iter().filter(|x| relevant(x, sel) && overlaps((a, b), (x.first, x.end))).collect();
    let alerts_shown = alerts.iter().filter(|x| hit(x.first.max(a), x.end.min(b))).count();
    let trans: Vec<(usize, &index::Transition)> = ix.transitions.iter().enumerate().filter(|(_, t)| overlaps((a, b), (t.first, t.end))).collect();
    let t_hit = |t: &index::Transition| hit(t.first.saturating_sub(1).max(a), t.end.min(b));
    let quiet_t: Vec<&(usize, &index::Transition)> = trans.iter().filter(|(ti, _)| !cx.alerted[*ti]).collect();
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
    let ids = accepted.iter().filter(|&&i| pl.listed[i].moments.contains(&mi)).count();
    j["coverage"] = json!({
        "frames": b - a,
        "frames_shown": in_w.len(),
        "shown": in_w.iter().take(LISTED).collect::<Vec<_>>(),
        "images": ids,
        "quiet_frames": quiet_frames,
        "transitions": {"total": trans.len(), "shown": trans.iter().filter(|(_, t)| t_hit(t)).count(), "without_alerts": quiet_t.len(),
                        "without_alerts_shown": quiet_t.iter().filter(|(_, t)| t_hit(t)).count()},
        "alerts": {"total": alerts.len(), "shown": alerts_shown, "by_class": by_class},
        "timing_gaps": gaps,
        "holds": holds,
        "alert_lists": {"track": list_coverage(&ix.coverage.track, "motion track", a, b), "cadence": list_coverage(&ix.coverage.cadence, "motion cadence", a, b)},
        "region": region_cov,
        "denominators": "frames: frames on screen in the window; shown: of them, frames with an image; transitions and alerts: those overlapping the window, shown when an image lies inside them (and inside the window)",
    });
    j
}

/// Whether a stage's lists are complete over frames [a, b): `complete`; `not_analysed` (the stage
/// did not run, or the window lies wholly past the frames it analysed); `partial`, with every
/// reason that applies: frames past its analysed range, and a list it cut.
fn list_coverage(c: &index::Analysed, what: &str, a: usize, b: usize) -> Value {
    if c.status == "not_run" {
        return json!({"status": "not_analysed", "why": c.why});
    }
    if a >= c.frames[1] {
        return json!({"status": "not_analysed", "why": format!("{what} analysed frames {}..{} only: this window lies wholly past them", c.frames[0], c.frames[1])});
    }
    let mut why = vec![];
    if b > c.frames[1] {
        why.push(format!("{what} analysed frames {}..{} only: frames from {} on were not analysed", c.frames[0], c.frames[1], c.frames[1]));
    }
    if b > c.complete_until && c.complete_until < c.frames[1] {
        why.push(format!("{what} listed {} of {} entries: frames from {} on may hold unlisted entries", c.listed, c.total, c.complete_until));
    }
    if why.is_empty() {
        json!({"status": "complete"})
    } else {
        json!({"status": "partial", "why": why.join("; ")})
    }
}

/// The window to inspect next: the highest-ranked candidate left out, widened only by the other
/// leading omissions within 8 frames of it, so that it stays one contiguous stretch.
fn next_window(ix: &Index, pl: &Plan, first_omitted: &[usize], ms: &[Moment]) -> Value {
    if let Some(&top) = first_omitted.first() {
        let (mut a, mut b) = (pl.listed[top].pos, pl.listed[top].pos + 1);
        let mut classes = BTreeSet::from([pl.listed[top].class]);
        for &i in &first_omitted[1..] {
            let p = pl.listed[i].pos;
            if p + 8 >= a && p < b + 8 {
                a = a.min(p);
                b = b.max(p + 1);
                classes.insert(pl.listed[i].class);
            }
        }
        return json!({"frames": [a, b], "pts_s": [r6(ix.pts_s(a)), r6(if b < ix.frames() { ix.pts_s(b) } else { ix.end_s() })],
                      "why": "the highest-ranked evidence the budget left out, with the other leading omissions next to it", "classes": classes});
    }
    let end = ms.iter().filter_map(|m| m.frames.map(|f| f.1)).max();
    if let Some(e) = end {
        let i = ix.transitions.partition_point(|t| t.first < e);
        if let Some(t) = ix.transitions.get(i) {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// An image whose PNG is exactly the limit fits; one byte less stops the encoder with a lower
    /// bound, and never yields a cut-off file (the encoder may report success after its last
    /// write was refused).
    #[test]
    fn a_png_fits_its_exact_size_and_not_one_byte_less() {
        let mut img = Rgb::new(97, 61);
        let mut x: u32 = 12345;
        for b in img.data.iter_mut() {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *b = (x >> 16) as u8;
        }
        let Png::Fits(full) = png_capped(&img, u64::MAX).unwrap() else { panic!("no cap") };
        let n = full.len() as u64;
        match png_capped(&img, n).unwrap() {
            Png::Fits(b) => assert_eq!(b, full),
            Png::Over(..) => panic!("the exact size must fit"),
        }
        for cap in [n - 1, n - 4, n - 12, n / 2, 67, 1, 0] {
            match png_capped(&img, cap).unwrap() {
                Png::Over(at_least, kept) => assert!(at_least == cap + 1 && kept <= cap),
                Png::Fits(b) => panic!("cap {cap}: a {}-byte file escaped", b.len()),
            }
        }
        let dec = png::Decoder::new(std::io::Cursor::new(full));
        let mut r = dec.read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size()];
        r.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..img.data.len()], &img.data[..]);
    }

    #[test]
    fn coverage_names_every_reason_that_applies() {
        let c = index::Analysed { status: "partial".into(), frames: [0, 100], complete_until: 60, listed: 1000, total: 1500, why: None };
        assert_eq!(list_coverage(&c, "t", 10, 50)["status"], "complete");
        let cut = list_coverage(&c, "t", 50, 70);
        assert!(cut["why"].as_str().unwrap().contains("listed 1000 of 1500") && !cut["why"].as_str().unwrap().contains("not analysed"));
        let both = list_coverage(&c, "t", 90, 110);
        assert!(both["why"].as_str().unwrap().contains("frames from 100 on were not analysed") && both["why"].as_str().unwrap().contains("listed 1000"));
        assert_eq!(list_coverage(&c, "t", 100, 120)["status"], "not_analysed");
        let mut nr = c.clone();
        nr.status = "not_run".into();
        assert_eq!(list_coverage(&nr, "t", 0, 10)["status"], "not_analysed");
    }

    #[test]
    fn intervals_merge_when_they_touch_or_overlap() {
        assert_eq!(merge_iv(vec![(5, 9), (0, 3), (3, 4), (8, 12), (20, 21)]), vec![(0, 4), (5, 12), (20, 21)]);
        assert_eq!(merge_iv(vec![(0, 10); 16]), vec![(0, 10)]);
    }
}
