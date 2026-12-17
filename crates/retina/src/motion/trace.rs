//! The event trace (`events.jsonl`): one JSON object per line, in the order the engine wrote
//! them. A frame may have several rows; rows of one frame keep their file order (the trace's
//! `seq`, its line number). Engine frame ids (`f`) and engine times (`t`) are the engine's own:
//! they are never treated as video positions here.
//!
//! The reader keeps what later stages need (input gestures, animation runs, object tracks,
//! marked and unmarked gaps, telemetry counts) and reports what it cannot establish as unknown.

use super::session::{ClockKind, InactivePolicy, Manifest, Mode};
use super::{At, Issues, LABEL_KEYS};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::BufRead;

/// Largest trace read, bytes.
pub const MAX_TRACE_BYTES: u64 = 512 << 20;
/// Longest line, bytes.
pub const MAX_LINE_BYTES: usize = 1 << 20;
/// Most rows read.
pub const MAX_ROWS: u64 = 20_000_000;
/// Largest engine frame id.
pub const MAX_FRAME: u64 = 1 << 40;
/// Most distinct objects, animations runs and inputs kept.
pub const MAX_ENTITIES: usize = 100_000;

/// Where something happened on the engine clock: frame id, time, line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stamp {
    pub f: Option<u64>,
    pub t: Option<f64>,
    pub line: u64,
}

impl Stamp {
    fn json(&self) -> Value {
        json!({"f": self.f, "t": self.t, "line": self.line})
    }
}

/// One instance of an animation: `(id, run)`.
#[derive(Debug, Clone)]
pub struct Run {
    pub id: String,
    /// The run identifier as written (number or string); `None` when the rows had none.
    pub run: Option<Value>,
    pub start: Option<Stamp>,
    pub end: Option<Stamp>,
    /// `interrupted` of the end row; `None` when the end row did not say.
    pub interrupted: Option<bool>,
    pub target: Option<String>,
    pub dur_s: Option<f64>,
    pub ease: Option<String>,
    /// Other runs of the same animation that were open when this one started.
    pub overlapped: Vec<Value>,
}

impl Run {
    /// completed, interrupted, ended (the end did not say whether it was interrupted),
    /// incomplete (no end in the trace) or start_unseen (an end without its start).
    pub fn status(&self) -> &'static str {
        match (self.start.is_some(), self.end.is_some(), self.interrupted) {
            (false, _, _) => "start_unseen",
            (true, false, _) => "incomplete",
            (true, true, Some(true)) => "interrupted",
            (true, true, Some(false)) => "completed",
            (true, true, None) => "ended",
        }
    }
}

/// A press and its release on one pointer; consumption is separate.
#[derive(Debug, Clone)]
pub struct Gesture {
    pub pointer: Value,
    pub press: Option<Stamp>,
    /// up, tap or cancel.
    pub release_kind: Option<&'static str>,
    pub release: Option<Stamp>,
    pub consumed: Option<Stamp>,
    pub consumer: Option<String>,
    pub target: Option<String>,
    pub position: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct Track {
    pub samples: u64,
    pub first_f: Option<u64>,
    pub last_f: Option<u64>,
    /// Distinct engine frames with at least one sample.
    pub frames: u64,
    last_counted: Option<u64>,
    /// Field -> samples that left it out or wrote null (unknown, never zero).
    pub missing: BTreeMap<&'static str, u64>,
    pub with_bbox_px: u64,
    pub invisible: u64,
}

/// What the trace holds.
#[derive(Debug, Default)]
pub struct Trace {
    pub rows: u64,
    pub by_ev: BTreeMap<String, u64>,
    pub first_f: Option<u64>,
    pub last_f: Option<u64>,
    pub first_t: Option<f64>,
    pub last_t: Option<f64>,
    pub frames_with_rows: u64,
    pub max_rows_per_frame: u64,
    pub rows_without_f: u64,
    /// [first, end) engine frames the trace marked as not recorded.
    pub marked_gaps: Vec<(u64, u64, Option<String>)>,
    /// [first, end) engine frames between the first and the last that have no row and no mark.
    pub unmarked_gaps: Vec<(u64, u64)>,
    pub runs: Vec<Run>,
    pub gestures: Vec<Gesture>,
    pub tracks: BTreeMap<String, Track>,
    /// Channel -> (values, nulls).
    pub telemetry: BTreeMap<String, (u64, u64)>,
    pub markers: Vec<(String, Stamp)>,
    /// Unmarked gaps past [`MAX_ENTITIES`], not kept.
    pub gaps_not_kept: u64,
    /// Rows the trace could not use (bad JSON or an invalid row).
    pub bad_rows: u64,
    /// Bytes read stopped at a limit.
    pub truncated: bool,
}

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

/// A run identifier: an integer or a non-empty string.
fn run_id(v: &Value) -> Option<Value> {
    match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => Some(v.clone()),
        Value::String(s) if !s.is_empty() => Some(v.clone()),
        _ => None,
    }
}

struct Reader<'a> {
    m: &'a Manifest,
    file: String,
    tr: Trace,
    open_runs: Vec<usize>,
    open_press: BTreeMap<String, usize>,
    /// The last gesture per pointer (to attach a consumption).
    last_gesture: BTreeMap<String, usize>,
    cur_f: Option<u64>,
    cur_rows: u64,
    prev_t: Option<f64>,
    /// The first marked gap that may still hold a later frame.
    mark_i: usize,
}

/// Reads the trace from `src`. Issues go to `issues`.
pub fn read(src: impl BufRead, m: &Manifest, file: &str, issues: &mut Issues) -> Trace {
    let mut r = Reader {
        m,
        file: file.to_string(),
        tr: Trace::default(),
        open_runs: vec![],
        open_press: BTreeMap::new(),
        last_gesture: BTreeMap::new(),
        cur_f: None,
        cur_rows: 0,
        prev_t: None,
        mark_i: 0,
    };
    let mut src = src;
    let mut buf = Vec::new();
    let mut line = 0u64;
    let mut bytes = 0u64;
    loop {
        buf.clear();
        // Read one line, at most MAX_LINE_BYTES + 1 of it.
        let n = match std::io::Read::take(&mut src, MAX_LINE_BYTES as u64 + 1).read_until(b'\n', &mut buf) {
            Ok(n) => n,
            Err(e) => {
                issues.error("trace_unreadable", format!("the trace cannot be read after line {line}: {e}"), &At::file(file));
                r.tr.truncated = true;
                break;
            }
        };
        if n == 0 {
            break;
        }
        line += 1;
        bytes += n as u64;
        let at = At::file(file).line(line);
        if bytes > MAX_TRACE_BYTES {
            issues.error("trace_too_large", format!("the trace is larger than {} MiB; reading stopped", MAX_TRACE_BYTES >> 20), &at);
            r.tr.truncated = true;
            break;
        }
        if buf.len() > MAX_LINE_BYTES && !buf.ends_with(b"\n") {
            issues.error("line_too_long", format!("line {line} is longer than {} KiB; reading stopped", MAX_LINE_BYTES >> 10), &at);
            r.tr.truncated = true;
            break;
        }
        let text = match std::str::from_utf8(&buf) {
            Ok(t) => t.trim(),
            Err(_) => {
                issues.error("line_not_utf8", format!("line {line} is not UTF-8"), &at);
                r.tr.bad_rows += 1;
                continue;
            }
        };
        if text.is_empty() {
            continue;
        }
        if r.tr.rows >= MAX_ROWS {
            issues.error("trace_too_large", format!("the trace has more than {MAX_ROWS} rows; reading stopped"), &at);
            r.tr.truncated = true;
            break;
        }
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(o)) => r.row(&o, line, issues),
            Ok(v) => {
                issues.error("row_not_object", format!("line {line} is a JSON {}, not an object", if v.is_array() { "array" } else { "value" }), &at);
                r.tr.bad_rows += 1;
            }
            Err(e) => {
                issues.error("row_malformed", format!("line {line} is not valid JSON ({e})"), &at);
                r.tr.bad_rows += 1;
            }
        }
    }
    r.finish(issues)
}

impl Reader<'_> {
    fn at(&self, line: u64) -> At {
        At::file(&self.file).line(line)
    }

    fn row(&mut self, o: &Map<String, Value>, line: u64, issues: &mut Issues) {
        let at = self.at(line);
        for k in o.keys() {
            if LABEL_KEYS.contains(&k.as_str()) {
                issues.error(
                    "label_in_runtime_input",
                    format!("line {line} carries `{k}`, which looks like an evaluation label: keep labels out of the runtime trace"),
                    &at.clone().field(k),
                );
            }
        }
        // Engine frame id and time.
        let f = match o.get("f") {
            None | Some(Value::Null) => None,
            Some(v) => match v.as_u64().filter(|&f| f <= MAX_FRAME) {
                Some(f) => Some(f),
                None => {
                    issues.error(
                        "frame_invalid",
                        format!("line {line}: f must be a non-negative integer engine frame id (at most 2^40)"),
                        &at.clone().field("f"),
                    );
                    self.tr.bad_rows += 1;
                    return;
                }
            },
        };
        let t = match o.get("t") {
            None | Some(Value::Null) => None,
            Some(v) => match finite(v) {
                Some(t) => Some(t),
                None => {
                    issues.error("time_invalid", format!("line {line}: t must be a finite number of engine seconds"), &at.clone().field("t"));
                    self.tr.bad_rows += 1;
                    return;
                }
            },
        };
        let ev: Option<String> = match o.get("ev") {
            None => None,
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(_) => {
                issues.error("event_invalid", format!("line {line}: ev must be a non-empty string"), &at.clone().field("ev"));
                self.tr.bad_rows += 1;
                return;
            }
        };
        // A row without `ev` is an object sample when it names an object.
        let kind = match ev.as_deref() {
            Some("obj" | "sample") => "obj",
            None if o.contains_key("obj") => "obj",
            None => {
                issues.error(
                    "event_invalid",
                    format!("line {line} has no ev and no obj: it is neither an event nor an object sample"),
                    &at.clone().field("ev"),
                );
                self.tr.bad_rows += 1;
                return;
            }
            Some(s) => match s {
                "down" | "up" | "tap" | "cancel" | "consume" | "anim_start" | "anim_end" | "gap" | "telemetry" | "marker" => s,
                _ => "other",
            },
        };
        let need_f = self.m.mode == Mode::FixedOffscreen;
        if f.is_none() && (need_f || t.is_none()) && kind != "gap" {
            let what = if need_f { "an engine frame id f (fixed_offscreen counts frames)" } else { "an engine frame id f or a time t" };
            issues.error("stamp_missing", format!("line {line} has no {what}"), &at);
            self.tr.bad_rows += 1;
            return;
        }
        // Order: frames never go back; times never go back.
        if let (Some(f), Some(cur)) = (f, self.cur_f) {
            if f < cur {
                issues.error("order_invalid", format!("line {line}: frame {f} comes after frame {cur}; rows must be in engine order"), &at.clone().field("f"));
                self.tr.bad_rows += 1;
                return;
            }
        }
        if let (Some(t), Some(p)) = (t, self.prev_t) {
            if t < p - 1e-9 {
                issues.error("order_invalid", format!("line {line}: t {t} comes after t {p}; rows must be in engine order"), &at.clone().field("t"));
                self.tr.bad_rows += 1;
                return;
            }
        }
        // Fixed step: t is derived from f.
        if let (Some(f), Some(t), Some(step), ClockKind::Simulation) = (f, t, self.m.step_s(), self.m.clock) {
            let want = f as f64 * step;
            if (t - want).abs() > step / 100.0 + 1e-9 {
                issues.warn(
                    "time_off_step",
                    format!("line {line}: t {t} is not f x step ({want:.9} s); the frame id is used, the time is kept as written"),
                    &at.clone().field("t"),
                );
            }
        }
        self.tr.rows += 1;
        *self.tr.by_ev.entry(if kind == "other" { ev.clone().unwrap_or_default() } else { kind.to_string() }).or_default() += 1;
        if let Some(tv) = t {
            self.tr.first_t.get_or_insert(tv);
            self.tr.last_t = t;
            self.prev_t = t;
        }
        match f {
            Some(f) if kind != "gap" => {
                if self.cur_f != Some(f) {
                    if let Some(cur) = self.cur_f {
                        if f > cur + 1 {
                            if self.tr.unmarked_gaps.len() < MAX_ENTITIES {
                                self.tr.unmarked_gaps.push((cur + 1, f));
                            } else {
                                self.tr.gaps_not_kept += 1;
                            }
                        }
                    }
                    self.tr.frames_with_rows += 1;
                    // Marks are in order: skip those that end before this frame.
                    while self.mark_i < self.tr.marked_gaps.len() && self.tr.marked_gaps[self.mark_i].1 <= f {
                        self.mark_i += 1;
                    }
                    if self.tr.marked_gaps.get(self.mark_i).is_some_and(|g| g.0 <= f) {
                        issues.warn("rows_inside_gap", format!("line {line}: frame {f} has rows but is marked as not recorded"), &at.clone().field("f"));
                    }
                    self.cur_f = Some(f);
                    self.cur_rows = 0;
                }
                self.cur_rows += 1;
                self.tr.max_rows_per_frame = self.tr.max_rows_per_frame.max(self.cur_rows);
                self.tr.first_f.get_or_insert(f);
                self.tr.last_f = Some(f);
            }
            None => self.tr.rows_without_f += 1,
            _ => {}
        }
        let st = Stamp { f, t, line };
        match kind {
            "obj" => self.sample(o, f, line, issues),
            "down" | "up" | "tap" | "cancel" | "consume" => self.input(kind, o, st, issues),
            "anim_start" | "anim_end" => self.anim(kind, o, st, issues),
            "gap" => self.gap(o, f, line, issues),
            "telemetry" => {
                let ch = o.get("channel").and_then(Value::as_str).unwrap_or("");
                if !self.m.channels.iter().any(|c| c == ch) {
                    issues.error(
                        "telemetry_undeclared",
                        format!("line {line}: channel `{ch}` is not declared in the manifest's telemetry"),
                        &at.field("channel"),
                    );
                    return;
                }
                let e = self.tr.telemetry.entry(ch.to_string()).or_default();
                match o.get("value") {
                    Some(v) if finite(v).is_some() => e.0 += 1,
                    None | Some(Value::Null) => e.1 += 1,
                    Some(_) => issues.error(
                        "telemetry_invalid",
                        format!("line {line}: value must be a finite number, or null when the measurement is missing"),
                        &at.field("value"),
                    ),
                }
            }
            "marker" => match o.get("name").and_then(Value::as_str) {
                Some(n) if self.tr.markers.len() < MAX_ENTITIES => self.tr.markers.push((n.to_string(), st)),
                Some(_) => {}
                None => issues.error("event_invalid", format!("line {line}: a marker needs a name"), &at.field("name")),
            },
            _ => issues.warn(
                "event_unknown",
                format!("line {line}: ev `{}` is not a motion/0.1 event; the row is counted and ignored", ev.unwrap_or_default()),
                &at,
            ),
        }
    }

    fn sample(&mut self, o: &Map<String, Value>, f: Option<u64>, line: u64, issues: &mut Issues) {
        let at = self.at(line);
        let Some(obj) = o.get("obj").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            issues.error("sample_invalid", format!("line {line}: an object sample needs a non-empty obj (its stable id)"), &at.field("obj"));
            return;
        };
        if !self.tr.tracks.contains_key(obj) && self.tr.tracks.len() >= MAX_ENTITIES {
            issues.error("trace_too_large", format!("more than {MAX_ENTITIES} objects"), &at);
            return;
        }
        let mut bad = false;
        for k in ["x", "y", "sx", "sy", "rot"] {
            if let Some(v) = o.get(k) {
                if !v.is_null() && finite(v).is_none() {
                    issues.error("sample_invalid", format!("line {line}: {k} must be a finite number (or null when unknown)"), &at.clone().field(k));
                    bad = true;
                }
            }
        }
        if let Some(v) = o.get("a") {
            if !v.is_null() && !finite(v).is_some_and(|a| (0.0..=1.0).contains(&a)) {
                issues.error("sample_invalid", format!("line {line}: alpha a must be in [0, 1] (or null when unknown)"), &at.clone().field("a"));
                bad = true;
            }
        }
        if let Some(v) = o.get("vis") {
            if !v.is_null() && !v.is_boolean() {
                issues.error("sample_invalid", format!("line {line}: vis must be true or false (or null when unknown)"), &at.clone().field("vis"));
                bad = true;
            }
        }
        if let Some(v) = o.get("bbox_px") {
            let ok = v
                .as_array()
                .is_some_and(|a| a.len() == 4 && a.iter().all(|x| finite(x).is_some()) && finite(&a[2]).unwrap() >= 0.0 && finite(&a[3]).unwrap() >= 0.0);
            if !ok && !v.is_null() {
                issues.error("sample_invalid", format!("line {line}: bbox_px is [x, y, width, height] in media pixels"), &at.clone().field("bbox_px"));
                bad = true;
            }
        }
        if bad {
            self.tr.bad_rows += 1;
            return;
        }
        let tr = self.tr.tracks.entry(obj.to_string()).or_default();
        tr.samples += 1;
        if let Some(f) = f {
            tr.first_f.get_or_insert(f);
            tr.last_f = Some(f);
            if tr.last_counted != Some(f) {
                tr.frames += 1;
                tr.last_counted = Some(f);
            }
        }
        for k in ["x", "y", "sx", "sy", "rot", "a", "vis"] {
            if o.get(k).is_none_or(Value::is_null) {
                *tr.missing.entry(k).or_default() += 1;
            }
        }
        if o.get("bbox_px").is_some_and(|v| !v.is_null()) {
            tr.with_bbox_px += 1;
        }
        if o.get("vis") == Some(&Value::Bool(false)) {
            tr.invisible += 1;
        }
    }

    fn input(&mut self, kind: &str, o: &Map<String, Value>, st: Stamp, issues: &mut Issues) {
        let at = self.at(st.line);
        let pointer = match o.get("pointer") {
            None | Some(Value::Null) => json!(0),
            Some(v) => match run_id(v) {
                Some(p) => p,
                None => {
                    issues.error("input_invalid", format!("line {}: pointer must be an integer or a string", st.line), &at.field("pointer"));
                    return;
                }
            },
        };
        let key = pointer.to_string();
        let target = o.get("target").and_then(Value::as_str).map(str::to_string);
        let position = position(o, st.line, &at, issues);
        if kind == "consume" {
            match self.last_gesture.get(&key) {
                Some(&g) if self.tr.gestures[g].consumed.is_none() => {
                    let g = &mut self.tr.gestures[g];
                    g.consumed = Some(st);
                    g.consumer = target.or_else(|| o.get("consumer").and_then(Value::as_str).map(str::to_string));
                }
                _ => issues.warn("consume_without_input", format!("line {}: a consumption with no unconsumed input on pointer {key}", st.line), &at),
            }
            return;
        }
        if self.tr.gestures.len() >= MAX_ENTITIES {
            issues.error("trace_too_large", format!("more than {MAX_ENTITIES} inputs"), &at);
            return;
        }
        if kind == "down" {
            if let Some(&g) = self.open_press.get(&key) {
                issues.warn(
                    "press_unreleased",
                    format!("line {}: pointer {key} is pressed again before its release (line {})", st.line, self.tr.gestures[g].press.unwrap().line),
                    &at,
                );
            }
            self.tr.gestures.push(Gesture { pointer, press: Some(st), release_kind: None, release: None, consumed: None, consumer: None, target, position });
            let g = self.tr.gestures.len() - 1;
            self.open_press.insert(key.clone(), g);
            self.last_gesture.insert(key, g);
            return;
        }
        let rk: &'static str = match kind {
            "up" => "up",
            "tap" => "tap",
            _ => "cancel",
        };
        match self.open_press.remove(&key) {
            Some(g) => {
                let gs = &mut self.tr.gestures[g];
                gs.release = Some(st);
                gs.release_kind = Some(rk);
                if gs.target.is_none() {
                    gs.target = target;
                }
                if gs.position.is_none() {
                    gs.position = position;
                }
            }
            None => {
                // A tap may be written alone (its press time unknown); an up or cancel without a
                // press means the trace missed it.
                if rk != "tap" {
                    issues.warn("release_without_press", format!("line {}: {rk} on pointer {key} without a press", st.line), &at);
                }
                self.tr.gestures.push(Gesture {
                    pointer,
                    press: None,
                    release_kind: Some(rk),
                    release: Some(st),
                    consumed: None,
                    consumer: None,
                    target,
                    position,
                });
                self.last_gesture.insert(key, self.tr.gestures.len() - 1);
            }
        }
    }

    fn anim(&mut self, kind: &str, o: &Map<String, Value>, st: Stamp, issues: &mut Issues) {
        let at = self.at(st.line);
        let Some(id) = o.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            issues.error("anim_invalid", format!("line {}: {kind} needs a non-empty id (the animation's name)", st.line), &at.field("id"));
            return;
        };
        let run = match o.get("run") {
            None | Some(Value::Null) => {
                issues.warn(
                    "run_missing",
                    format!("line {}: {kind} of `{id}` has no run id; repeated or overlapping instances cannot be told apart", st.line),
                    &at.clone().field("run"),
                );
                None
            }
            Some(v) => match run_id(v) {
                Some(r) => Some(r),
                None => {
                    issues.error("anim_invalid", format!("line {}: run must be an integer or a non-empty string", st.line), &at.field("run"));
                    return;
                }
            },
        };
        let target = o.get("target").or_else(|| o.get("obj")).and_then(Value::as_str).map(str::to_string);
        let dur = match o.get("dur") {
            None | Some(Value::Null) => None,
            Some(v) => match finite(v).filter(|d| *d >= 0.0) {
                Some(d) => Some(d),
                None => {
                    issues.error(
                        "anim_invalid",
                        format!("line {}: dur is the declared duration in seconds (a non-negative number)", st.line),
                        &at.field("dur"),
                    );
                    return;
                }
            },
        };
        let ease = o.get("ease").and_then(Value::as_str).map(str::to_string);
        let interrupted = match o.get("interrupted") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => {
                issues.error("anim_invalid", format!("line {}: interrupted must be true or false", st.line), &at.field("interrupted"));
                return;
            }
        };
        let same = |r: &Run| r.id == id && r.run == run;
        if kind == "anim_start" {
            if interrupted.is_some() {
                issues.warn(
                    "interrupted_on_start_ignored",
                    format!("line {}: `interrupted` on anim_start is ignored; an anim_end says whether a run was interrupted", st.line),
                    &at.clone().field("interrupted"),
                );
            }
            if let Some(&open) = self.open_runs.iter().find(|&&i| same(&self.tr.runs[i])) {
                let what = if run.is_some() { "with the same run id" } else { "without run ids" };
                issues.error(
                    "run_duplicate_start",
                    format!(
                        "line {}: `{id}` starts again {what} while the run started on line {} is open",
                        st.line,
                        self.tr.runs[open].start.map_or(0, |s| s.line)
                    ),
                    &at.field("run"),
                );
                return;
            }
            if run.is_some() && self.tr.runs.iter().any(|r| same(r) && r.start.is_some()) {
                issues.warn(
                    "run_id_reused",
                    format!("line {}: run {} of `{id}` was used before; give each instance its own run id", st.line, run.clone().unwrap()),
                    &at.clone().field("run"),
                );
            }
            if self.tr.runs.len() >= MAX_ENTITIES {
                issues.error("trace_too_large", format!("more than {MAX_ENTITIES} animation runs"), &at);
                return;
            }
            let overlapped: Vec<Value> =
                self.open_runs.iter().map(|&i| &self.tr.runs[i]).filter(|r| r.id == id).map(|r| r.run.clone().unwrap_or(Value::Null)).collect();
            self.tr.runs.push(Run { id: id.to_string(), run, start: Some(st), end: None, interrupted: None, target, dur_s: dur, ease, overlapped });
            self.open_runs.push(self.tr.runs.len() - 1);
        } else {
            match self.open_runs.iter().position(|&i| same(&self.tr.runs[i])) {
                Some(k) => {
                    let i = self.open_runs.remove(k);
                    let r = &mut self.tr.runs[i];
                    r.end = Some(st);
                    r.interrupted = interrupted;
                    if r.target.is_none() {
                        r.target = target;
                    }
                }
                None => {
                    issues.warn("end_without_start", format!("line {}: `{id}` ends without a start in the trace", st.line), &at);
                    if self.tr.runs.len() < MAX_ENTITIES {
                        self.tr.runs.push(Run {
                            id: id.to_string(),
                            run,
                            start: None,
                            end: Some(st),
                            interrupted,
                            target,
                            dur_s: dur,
                            ease,
                            overlapped: vec![],
                        });
                    }
                }
            }
            if interrupted.is_none() {
                issues.warn(
                    "interrupted_unknown",
                    format!("line {}: anim_end of `{id}` does not say whether it was interrupted", st.line),
                    &at.field("interrupted"),
                );
            }
        }
    }

    fn gap(&mut self, o: &Map<String, Value>, f: Option<u64>, line: u64, issues: &mut Issues) {
        let at = self.at(line);
        let n = o.get("frames").and_then(Value::as_u64).filter(|&n| n > 0 && n <= MAX_FRAME);
        let (Some(f), Some(n)) = (f, n) else {
            issues.error("gap_invalid", format!("line {line}: a gap needs f (its first missing engine frame) and frames (how many, at least 1)"), &at);
            return;
        };
        let reason = o.get("reason").and_then(Value::as_str).map(str::to_string);
        if self.cur_f.is_some_and(|c| f <= c) {
            issues.error("order_invalid", format!("line {line}: a gap from frame {f} is marked after rows of frame {}", self.cur_f.unwrap()), &at);
            return;
        }
        if let Some(last) = self.tr.marked_gaps.last() {
            if f < last.1 {
                issues.error(
                    "gap_invalid",
                    format!("line {line}: gaps are marked in order and do not overlap (the previous one ends at frame {})", last.1),
                    &at,
                );
                return;
            }
        }
        if self.tr.marked_gaps.len() >= MAX_ENTITIES {
            issues.error("trace_too_large", format!("more than {MAX_ENTITIES} marked gaps"), &at);
            return;
        }
        self.tr.marked_gaps.push((f, f + n, reason));
    }

    fn finish(mut self, issues: &mut Issues) -> Trace {
        let tr = &mut self.tr;
        // Rows inside marked gaps, and unmarked gaps minus marked ones.
        let marks: Vec<(u64, u64)> = tr.marked_gaps.iter().map(|g| (g.0, g.1)).collect();
        // Both lists are in frame order and the marks do not overlap: one sweep.
        let mut unmarked = vec![];
        let mut j = 0;
        for &(a, b) in &tr.unmarked_gaps {
            while j < marks.len() && marks[j].1 <= a {
                j += 1;
            }
            let (mut x, mut k) = (a, j);
            while x < b {
                match marks.get(k) {
                    Some(&(ma, mb)) if ma < b => {
                        if ma > x {
                            unmarked.push((x, ma));
                        }
                        x = x.max(mb);
                        k += 1;
                    }
                    _ => {
                        unmarked.push((x, b));
                        break;
                    }
                }
            }
        }
        tr.unmarked_gaps = unmarked;
        if let Some(open) = self.open_press.values().next() {
            issues.warn(
                "press_unreleased",
                format!("the trace ends with {} press(es) not released (first on line {})", self.open_press.len(), tr.gestures[*open].press.unwrap().line),
                &At::file(&self.file),
            );
        }
        for &i in &self.open_runs {
            let r = &tr.runs[i];
            issues.warn(
                "run_incomplete",
                format!("`{}` run {} has no end in the trace: its outcome is unknown", r.id, r.run.clone().unwrap_or(Value::Null)),
                &At::file(&self.file).line(r.start.unwrap().line),
            );
        }
        self.tr
    }
}

fn position(o: &Map<String, Value>, line: u64, at: &At, issues: &mut Issues) -> Option<Value> {
    let x = o.get("x").and_then(finite);
    let y = o.get("y").and_then(finite);
    if o.contains_key("x") != x.is_some() || o.contains_key("y") != y.is_some() {
        issues.error("input_invalid", format!("line {line}: x and y must be finite numbers"), &at.clone().field("x"));
    }
    let bbox = o.get("bbox_px").filter(|v| v.as_array().is_some_and(|a| a.len() == 4 && a.iter().all(|x| finite(x).is_some())));
    match (x, y, bbox) {
        (Some(x), Some(y), _) => Some(json!({"x": x, "y": y, "space": "coordinates"})),
        (_, _, Some(b)) => Some(json!({"bbox_px": b, "space": "media_px"})),
        _ => None,
    }
}

/// The trace's coverage facts for the report.
pub fn report(tr: &Trace, m: &Manifest) -> Value {
    let declared = m.frames;
    // Complete: every engine frame of the run has rows (or the run is fully described), no gaps,
    // nothing unreadable, and the end is known.
    let mut why: Vec<&str> = vec![];
    if tr.truncated {
        why.push("the trace was not read to its end");
    }
    if tr.bad_rows > 0 {
        why.push("some rows could not be used");
    }
    if !tr.marked_gaps.is_empty() {
        why.push("frames are marked as not recorded");
    }
    if !tr.unmarked_gaps.is_empty() || tr.gaps_not_kept > 0 {
        why.push("frames between the first and the last have no rows");
    }
    match declared {
        None => why.push("the manifest does not declare how many frames were rendered (frames)"),
        Some(n) => {
            if tr.first_f != Some(0) || tr.last_f.is_none_or(|l| l + 1 < n) {
                why.push("the trace does not cover every declared frame");
            }
            if tr.last_f.is_some_and(|l| l + 1 > n) {
                why.push("the trace has frames past the declared count");
            }
        }
    }
    if tr.rows_without_f > 0 {
        why.push("some rows have no engine frame id");
    }
    let complete = why.is_empty();
    json!({
        "rows": tr.rows,
        "by_ev": tr.by_ev,
        "bad_rows": tr.bad_rows,
        "engine_frames": {
            "first": tr.first_f, "last": tr.last_f, "with_rows": tr.frames_with_rows,
            "max_rows_per_frame": tr.max_rows_per_frame, "declared": declared,
        },
        "engine_time_s": {"first": tr.first_t, "last": tr.last_t},
        "rows_without_f": tr.rows_without_f,
        "marked_gaps": tr.marked_gaps.iter().take(1000).map(|g| json!({"frames": [g.0, g.1], "reason": g.2})).collect::<Vec<_>>(),
        "unmarked_gaps": tr.unmarked_gaps.iter().take(1000).map(|g| json!([g.0, g.1])).collect::<Vec<_>>(),
        "unmarked_gap_count": if tr.gaps_not_kept > 0 { Value::Null } else { json!(tr.unmarked_gaps.len()) },
        "unmarked_gaps_listed": tr.unmarked_gaps.len().min(1000),
        "complete": complete,
        "incomplete_because": why,
    })
}

/// Animation coverage: declared, observed, never triggered (when that can be known).
pub fn animations(tr: Option<&Trace>, m: &Manifest, trace_complete: bool) -> Value {
    let runs: Vec<Value> = tr
        .map(|t| {
            t.runs
                .iter()
                .map(|r| {
                    json!({
                        "id": r.id, "run": r.run, "status": r.status(),
                        "start": r.start.map(|s| s.json()), "end": r.end.map(|s| s.json()),
                        "interrupted": r.interrupted, "target": r.target,
                        "declared_dur_s": r.dur_s, "ease": r.ease,
                        "engine_frames": match (r.start.and_then(|s| s.f), r.end.and_then(|s| s.f)) { (Some(a), Some(b)) => Some(b.saturating_sub(a)), _ => None },
                        "engine_s": match (r.start.and_then(|s| s.t), r.end.and_then(|s| s.t)) { (Some(a), Some(b)) => Some(super::r9(b - a)), _ => None },
                        "overlapped": r.overlapped,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let mut observed: Vec<String> = vec![];
    for r in tr.map(|t| t.runs.as_slice()).unwrap_or(&[]) {
        if !observed.contains(&r.id) {
            observed.push(r.id.clone());
        }
    }
    let mut status: BTreeMap<&str, u64> = BTreeMap::new();
    for r in tr.map(|t| t.runs.as_slice()).unwrap_or(&[]) {
        *status.entry(r.status()).or_default() += 1;
    }
    let (coverage, never, reason): (&str, Option<Vec<String>>, Option<&str>) = match (&m.animations, tr) {
        (None, _) => ("unknown", None, Some("the manifest has no animation catalog: animations that never ran cannot be listed")),
        (Some(_), None) => ("unknown", None, Some("there is no event trace")),
        (Some(_), Some(_)) if !trace_complete => ("unknown", None, Some("the trace is incomplete: an animation may have run where it has no rows")),
        (Some(cat), Some(_)) => ("complete", Some(cat.iter().filter(|c| !observed.contains(c)).cloned().collect()), None),
    };
    let not_observed: Option<Vec<String>> = m.animations.as_ref().map(|cat| cat.iter().filter(|c| !observed.contains(c)).cloned().collect());
    let undeclared: Option<Vec<String>> = m.animations.as_ref().map(|cat| observed.iter().filter(|o| !cat.contains(o)).cloned().collect());
    json!({
        "catalog": m.animations.as_ref().map(|_| "declared").unwrap_or("absent"),
        "declared": m.animations,
        "observed": if tr.is_some() { Some(&observed) } else { None },
        "not_observed": not_observed,
        "never_triggered": never,
        "undeclared": undeclared,
        "coverage": coverage,
        "coverage_unknown_because": reason,
        "status_counts": status,
        "runs": runs,
    })
}

/// Input gestures for the report.
pub fn inputs(tr: &Trace) -> Value {
    Value::Array(
        tr.gestures
            .iter()
            .map(|g| {
                json!({
                    "pointer": g.pointer,
                    "press": g.press.map(|s| s.json()),
                    "release": g.release.map(|s| s.json()),
                    "release_kind": g.release_kind,
                    "consumed": g.consumed.map(|s| s.json()),
                    "consumer": g.consumer,
                    "target": g.target,
                    "position": g.position,
                    "status": match (g.press.is_some(), g.release_kind) {
                        (true, None) => "unreleased",
                        (_, Some("cancel")) => "cancelled",
                        (false, Some(_)) => "press_unseen",
                        _ => "released",
                    },
                })
            })
            .collect(),
    )
}

/// Object tracks: what silence on a frame means for each object.
pub fn objects(tr: &Trace, m: &Manifest, trace_complete: bool) -> Value {
    let frames = m.frames;
    let silence = match m.inactive_policy {
        InactivePolicy::Omitted if trace_complete => "inactive",
        InactivePolicy::Sampled if trace_complete => "missing_sample",
        _ => "unknown",
    };
    let why = match (m.inactive_policy, trace_complete) {
        (InactivePolicy::Omitted, true) => None,
        (InactivePolicy::Omitted, false) => Some("inactive objects are omitted, but the trace is incomplete"),
        (InactivePolicy::Sampled, true) => None,
        (InactivePolicy::Sampled, false) => Some("objects are sampled every frame, but the trace is incomplete"),
        (InactivePolicy::Unknown, _) => Some("the manifest does not declare inactive_policy"),
    };
    let tracks: Vec<Value> = tr
        .tracks
        .iter()
        .map(|(name, t)| {
            let silent = frames.map(|n| n.saturating_sub(t.frames));
            json!({
                "obj": name, "samples": t.samples, "frames_with_samples": t.frames,
                "first_f": t.first_f, "last_f": t.last_f,
                "silent_frames": silent,
                "silent_frames_mean": silence,
                "samples_with_bbox_px": t.with_bbox_px,
                "samples_vis_false": t.invisible,
                "missing_fields": t.missing,
            })
        })
        .collect();
    json!({"inactive_policy": m.inactive_policy.name(), "silence_means": silence, "silence_unknown_because": why, "tracks": tracks})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::session;

    fn manifest(v: Value) -> Manifest {
        let mut i = Issues::default();
        let m = session::parse(&v, "session.json", &mut i);
        assert!(!i.has_errors(), "{:?}", i.errors);
        m
    }

    fn fixed() -> Manifest {
        manifest(
            json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": 30, "frames": 6, "animations": ["a", "b"], "inactive_policy": "omitted"}),
        )
    }

    fn rd(text: &str, m: &Manifest) -> (Trace, Issues) {
        let mut i = Issues::default();
        let t = read(text.as_bytes(), m, "events.jsonl", &mut i);
        (t, i)
    }

    #[test]
    fn interruption_end_before_start_in_one_frame() {
        let m = fixed();
        let text = r#"{"f":0,"t":0,"ev":"anim_start","id":"a","run":1,"dur":0.1}
{"f":1,"t":0.0333333,"obj":"p","x":1,"y":2}
{"f":2,"t":0.0666667,"ev":"anim_end","id":"a","run":1,"interrupted":true}
{"f":2,"t":0.0666667,"ev":"anim_start","id":"b","run":"2","interrupted":true}
{"f":3,"t":0.1,"ev":"obj","obj":"p"}
{"f":4,"t":0.1333333,"ev":"obj","obj":"p"}
{"f":5,"t":0.1666667,"ev":"anim_end","id":"b","run":"2","interrupted":false}
"#;
        let (t, i) = rd(text, &m);
        assert!(!i.has_errors(), "{:?}", i.errors);
        assert_eq!(i.warnings.iter().map(|w| w.code).collect::<Vec<_>>(), ["interrupted_on_start_ignored"]);
        assert_eq!(t.runs.iter().map(|r| r.status()).collect::<Vec<_>>(), ["interrupted", "completed"]);
        assert_eq!(t.max_rows_per_frame, 2);
        let rep = report(&t, &m);
        assert_eq!(rep["complete"], json!(true), "{rep}");
        let a = animations(Some(&t), &m, true);
        assert_eq!(a["never_triggered"], json!([]));
        // Frame 0 has no sample of p: inactive (declared omitted, complete trace).
        let o = objects(&t, &m, true);
        assert_eq!(o["tracks"][0]["silent_frames"], json!(3));
        assert_eq!(o["silence_means"], json!("inactive"));
        // Missing fields are unknown, not zero.
        assert_eq!(o["tracks"][0]["missing_fields"]["a"], json!(3));
    }

    #[test]
    fn overlapping_repeated_incomplete_and_orphan_runs() {
        let m = manifest(json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": 30}));
        let text = r#"{"f":0,"ev":"anim_end","id":"a","run":9,"interrupted":false}
{"f":1,"ev":"anim_start","id":"a","run":"x"}
{"f":2,"ev":"anim_start","id":"a","run":"y"}
{"f":3,"ev":"anim_end","id":"a","run":"x","interrupted":false}
{"f":4,"ev":"anim_end","id":"a","run":"y"}
{"f":5,"ev":"anim_start","id":"a","run":3}
"#;
        let (t, i) = rd(text, &m);
        assert!(!i.has_errors(), "{:?}", i.errors);
        assert_eq!(t.runs.iter().map(|r| r.status()).collect::<Vec<_>>(), ["start_unseen", "completed", "ended", "incomplete"]);
        assert_eq!(t.runs[2].overlapped, [json!("x")]);
        let a = animations(Some(&t), &m, false);
        assert_eq!(a["coverage"], json!("unknown"));
        assert_eq!(a["never_triggered"], Value::Null);
    }

    #[test]
    fn duplicate_start_order_and_damage_are_errors() {
        let m = fixed();
        let text = "{\"f\":0,\"ev\":\"anim_start\",\"id\":\"a\",\"run\":1}\n{\"f\":1,\"ev\":\"anim_start\",\"id\":\"a\",\"run\":1}\n{\"f\":0,\"obj\":\"p\"}\n{\"f\":2,\"obj\":\n[1]\n{\"f\":3,\"obj\":\"p\",\"a\":1.5}\n{\"f\":3,\"obj\":\"p\",\"expected\":\"jump\"}\n{\"t\":1,\"obj\":\"p\"}\n";
        let (_, i) = rd(text, &m);
        let codes: Vec<&str> = i.errors.iter().map(|e| e.code).collect();
        assert_eq!(
            codes,
            ["run_duplicate_start", "order_invalid", "row_malformed", "row_not_object", "sample_invalid", "label_in_runtime_input", "stamp_missing"]
        );
        assert_eq!(i.errors[2].line, Some(4));
    }

    #[test]
    fn gaps_marked_and_unmarked() {
        let m = fixed();
        let text = "{\"f\":0,\"obj\":\"p\"}\n{\"ev\":\"gap\",\"f\":1,\"frames\":2}\n{\"f\":3,\"obj\":\"p\"}\n{\"f\":5,\"obj\":\"p\"}\n";
        let (t, i) = rd(text, &m);
        assert!(!i.has_errors(), "{:?}", i.errors);
        assert_eq!(t.marked_gaps.len(), 1);
        assert_eq!(t.unmarked_gaps, [(4, 5)]);
        let rep = report(&t, &m);
        assert_eq!(rep["complete"], json!(false));
        let o = objects(&t, &m, false);
        assert_eq!(o["silence_means"], json!("unknown"));
    }

    #[test]
    fn many_gaps_are_subtracted_in_one_sweep() {
        let m = fixed();
        // Marks at 2-3 and 10-12; rows at 0, 5, 9, 13, 20.
        let text = "{\"f\":0,\"obj\":\"p\"}\n{\"ev\":\"gap\",\"f\":2,\"frames\":2}\n{\"ev\":\"gap\",\"f\":10,\"frames\":3}\n{\"f\":5,\"obj\":\"p\"}\n{\"f\":9,\"obj\":\"p\"}\n{\"f\":11,\"obj\":\"p\"}\n{\"f\":13,\"obj\":\"p\"}\n{\"f\":20,\"obj\":\"p\"}\n";
        let (t, i) = rd(text, &m);
        assert!(!i.has_errors(), "{:?}", i.errors);
        assert_eq!(i.warnings.iter().map(|w| w.code).collect::<Vec<_>>(), ["rows_inside_gap"]);
        assert_eq!(t.unmarked_gaps, [(1, 2), (4, 5), (6, 9), (14, 20)]);
        // Overlapping or out-of-order marks are refused.
        let (_, i) = rd("{\"ev\":\"gap\",\"f\":4,\"frames\":3}\n{\"ev\":\"gap\",\"f\":5,\"frames\":1}\n", &m);
        assert_eq!(i.errors.iter().map(|e| e.code).collect::<Vec<_>>(), ["gap_invalid"]);
    }

    #[test]
    fn inputs_press_release_and_consumption() {
        let m = fixed();
        let text = r#"{"f":0,"ev":"down","x":1,"y":2,"target":"button"}
{"f":1,"ev":"tap","x":1,"y":2}
{"f":2,"ev":"consume","target":"panel"}
{"f":3,"ev":"tap","x":5,"y":5}
{"f":4,"ev":"down","pointer":"touch-2","bbox_px":[1,2,3,4]}
"#;
        let (t, i) = rd(text, &m);
        assert!(!i.has_errors(), "{:?}", i.errors);
        let v = inputs(&t);
        assert_eq!(v[0]["status"], json!("released"));
        assert_eq!(v[0]["consumed"]["f"], json!(2));
        assert_eq!(v[0]["consumer"], json!("panel"));
        assert_eq!(v[1]["status"], json!("press_unseen"));
        assert_eq!(v[1]["consumed"], Value::Null);
        assert_eq!(v[2]["status"], json!("unreleased"));
        assert_eq!(v[2]["position"]["space"], json!("media_px"));
    }

    #[test]
    fn telemetry_null_is_missing_not_zero() {
        let m = manifest(
            json!({"schema": "motion/0.1", "mode": "realtime_device", "clock": "monotonic", "telemetry": [{"channel": "cpu_ms", "unit": "ms", "source": "engine"}]}),
        );
        let text = "{\"t\":0.5,\"ev\":\"telemetry\",\"channel\":\"cpu_ms\",\"value\":4.2}\n{\"t\":0.6,\"ev\":\"telemetry\",\"channel\":\"cpu_ms\",\"value\":null}\n{\"t\":0.7,\"ev\":\"telemetry\",\"channel\":\"gpu_ms\",\"value\":1}\n";
        let (t, i) = rd(text, &m);
        assert_eq!(t.telemetry["cpu_ms"], (1, 1));
        assert_eq!(i.errors.iter().map(|e| e.code).collect::<Vec<_>>(), ["telemetry_undeclared"]);
    }
}
