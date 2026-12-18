//! The event trace (`events.jsonl`): one JSON object per line, in the order the engine wrote
//! them. A frame may have several rows; rows of one frame keep their file order (the trace's
//! `seq`, its line number). Engine frame ids (`f`) and engine times (`t`) are the engine's own:
//! they are never treated as video positions here.
//!
//! The reader keeps what later stages need (input gestures, animation runs, object tracks,
//! marked and unmarked gaps, telemetry counts) and reports what it cannot establish as unknown.
//!
//! Memory and time stay linear in the trace: names are interned under a byte budget, open runs
//! are indexed by (animation, run) and by animation, every membership test is a hash lookup, and
//! each run keeps an exact overlap count with a bounded sample of the runs it overlapped.

use super::session::{ClockKind, InactivePolicy, Manifest, Mode};
use super::{label_paths, quote, At, Issues};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::BufRead;
use std::rc::Rc;

/// Largest trace read, bytes.
pub const MAX_TRACE_BYTES: u64 = 512 << 20;
/// Longest line, bytes.
pub const MAX_LINE_BYTES: usize = 1 << 20;
/// Most rows read.
pub const MAX_ROWS: u64 = 20_000_000;
/// Largest engine frame id.
pub const MAX_FRAME: u64 = 1 << 40;
/// Most distinct objects, animation runs, inputs, markers and gaps kept (each).
pub const MAX_ENTITIES: usize = 100_000;
/// Longest name kept (an animation id, a run or pointer id, an object, a target, an easing, a
/// gap reason, a marker name), bytes. A row with a longer one is rejected.
pub const MAX_NAME_BYTES: usize = 256;
/// Most bytes of distinct names kept in all.
pub const MAX_NAMES_BYTES: usize = 16 << 20;
/// Runs each run lists among the ones it overlapped (the earliest started); the count is exact.
pub const OVERLAP_SAMPLE: usize = 4;
/// Most runs, inputs and object tracks listed in a report (each); the counts cover them all.
pub const MAX_LISTED: usize = 10_000;
/// Most distinct unknown `ev` names counted by name; the others are counted together.
pub const MAX_EV_NAMES: usize = 64;

/// An interned name.
pub type Sym = u32;

/// Distinct names of the trace, each stored once, under [`MAX_NAMES_BYTES`].
#[derive(Debug, Default)]
pub struct Names {
    list: Vec<Rc<str>>,
    index: HashMap<Rc<str>, Sym>,
    bytes: usize,
}

impl Names {
    pub fn get(&self, s: Sym) -> &str {
        &self.list[s as usize]
    }

    /// The name's symbol; an issue code when it is too long or the budget is spent.
    fn intern(&mut self, s: &str) -> Result<Sym, &'static str> {
        if s.len() > MAX_NAME_BYTES {
            return Err("name_too_long");
        }
        if let Some(&k) = self.index.get(s) {
            return Ok(k);
        }
        if self.bytes + s.len() > MAX_NAMES_BYTES {
            return Err("trace_too_large");
        }
        let r: Rc<str> = Rc::from(s);
        let k = self.list.len() as Sym;
        self.list.push(r.clone());
        self.index.insert(r, k);
        self.bytes += s.len();
        Ok(k)
    }
}

/// A run or pointer identifier as written: an integer or a string. Typed: `1` and `"1"` differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ident {
    Int(i128),
    Str(Sym),
}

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
    pub id: Sym,
    /// The run identifier as written; `None` when the rows had none.
    pub run: Option<Ident>,
    pub start: Option<Stamp>,
    pub end: Option<Stamp>,
    /// `interrupted` of the end row; `None` when the end row did not say.
    pub interrupted: Option<bool>,
    pub target: Option<Sym>,
    pub dur_s: Option<f64>,
    pub ease: Option<Sym>,
    /// How many other runs of the same animation were open when this one started (exact).
    pub overlap_count: u64,
    /// The earliest started of them, at most [`OVERLAP_SAMPLE`].
    pub overlap_sample: Vec<Option<Ident>>,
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

/// Where an input happened: in the manifest's coordinates, or a box in media pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Position {
    Xy(f64, f64),
    BboxPx([f64; 4]),
}

/// A press and its release on one pointer; consumption is separate.
#[derive(Debug, Clone)]
pub struct Gesture {
    pub pointer: Ident,
    pub press: Option<Stamp>,
    /// up, tap or cancel.
    pub release_kind: Option<&'static str>,
    pub release: Option<Stamp>,
    pub consumed: Option<Stamp>,
    pub consumer: Option<Sym>,
    pub target: Option<Sym>,
    pub position: Option<Position>,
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

/// Most telemetry values kept when they are asked for (see [`read_with`]); later ones are counted.
pub const MAX_SAMPLES: usize = 4_000_000;

/// One telemetry row, kept for `motion cadence`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    /// Index of the channel in the manifest's `channels`.
    pub channel: u32,
    pub f: Option<u64>,
    pub t: Option<f64>,
    pub value: Option<f64>,
}

/// One object sample's declared box, kept for `motion track`'s position checks when asked
/// ([`read_full`]). Fields the row left out or set to null stay `None`, never zero.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxSample {
    pub obj: Sym,
    pub stamp: Stamp,
    /// `bbox_px`: x, y, width, height in media pixels.
    pub bbox: Option<[f64; 4]>,
    pub vis: Option<bool>,
}

/// Object samples kept at most ([`read_full`]); later ones are counted.
pub const MAX_BOX_SAMPLES: usize = 200_000;

/// What the trace holds.
#[derive(Debug, Default)]
pub struct Trace {
    /// Object samples (declared boxes), in trace order, when kept ([`read_full`]).
    pub boxes: Vec<BoxSample>,
    /// Object samples past [`MAX_BOX_SAMPLES`], not kept.
    pub boxes_dropped: u64,
    /// Telemetry rows, in trace order, when kept ([`read_with`]).
    pub samples: Vec<Sample>,
    /// Telemetry rows past [`MAX_SAMPLES`], not kept.
    pub samples_dropped: u64,
    pub names: Names,
    pub rows: u64,
    pub by_ev: BTreeMap<String, u64>,
    pub first_f: Option<u64>,
    pub last_f: Option<u64>,
    pub first_t: Option<f64>,
    pub last_t: Option<f64>,
    pub frames_with_rows: u64,
    pub max_rows_per_frame: u64,
    pub rows_without_f: u64,
    /// [first, end) engine frames the trace marked as not recorded, in order, not overlapping.
    pub marked_gaps: Vec<(u64, u64, Option<Sym>)>,
    /// [first, end) engine frames between the first and the last that have no row and no mark.
    pub unmarked_gaps: Vec<(u64, u64)>,
    /// Runs in the order their first row appears.
    pub runs: Vec<Run>,
    pub gestures: Vec<Gesture>,
    /// Object tracks in the order the objects first appear.
    pub tracks: Vec<(Sym, Track)>,
    /// Channel -> (values, nulls), for the manifest's channels.
    pub telemetry: BTreeMap<String, (u64, u64)>,
    pub markers: Vec<(Sym, Stamp)>,
    /// Animation ids with a start or an end row, in order of first appearance.
    pub observed: Vec<Sym>,
    /// Unmarked gaps past [`MAX_ENTITIES`], not kept.
    pub gaps_not_kept: u64,
    /// Rows the trace could not use (bad JSON or an invalid row), each counted once.
    pub bad_rows: u64,
    /// Errors raised while reading the trace.
    pub errors: u64,
    /// Bytes read stopped at a limit.
    pub truncated: bool,
}

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

type RunKey = (Sym, Option<Ident>);

struct Reader<'a> {
    m: &'a Manifest,
    file: String,
    tr: Trace,
    /// Open runs by (animation, run).
    open: HashMap<RunKey, usize>,
    /// Open runs by animation, in start order (run indices increase with the start row).
    open_by_id: HashMap<Sym, BTreeSet<usize>>,
    /// Every (animation, run) that has started.
    started: HashSet<RunKey>,
    observed: HashSet<Sym>,
    tracks: HashMap<Sym, usize>,
    channels: HashMap<&'a str, usize>,
    channel_counts: Vec<(u64, u64)>,
    open_press: HashMap<Ident, usize>,
    /// The last gesture per pointer (to attach a consumption).
    last_gesture: HashMap<Ident, usize>,
    cur_f: Option<u64>,
    cur_rows: u64,
    prev_t: Option<f64>,
    /// The first marked gap that may still hold a later frame.
    mark_i: usize,
    /// The current row was rejected (counted once in `bad_rows`).
    bad: bool,
    /// Keep telemetry values.
    keep: bool,
    /// Keep object samples' declared boxes.
    keep_boxes: bool,
}

/// Reads the trace from `src`. Issues go to `issues`.
pub fn read(src: impl BufRead, m: &Manifest, file: &str, issues: &mut Issues) -> Trace {
    read_with(src, m, file, issues, false)
}

/// [`read`], also keeping every telemetry row's stamp and value when `keep` is set.
pub fn read_with(src: impl BufRead, m: &Manifest, file: &str, issues: &mut Issues, keep: bool) -> Trace {
    read_full(src, m, file, issues, keep, false)
}

/// [`read_with`], also keeping object samples' declared boxes (at most [`MAX_BOX_SAMPLES`]) when
/// `keep_boxes` is set. The rows read, the checks and the issues are the same.
pub fn read_full(src: impl BufRead, m: &Manifest, file: &str, issues: &mut Issues, keep: bool, keep_boxes: bool) -> Trace {
    let errors_before = issues.error_count;
    let mut r = Reader {
        m,
        file: file.to_string(),
        tr: Trace::default(),
        open: HashMap::new(),
        open_by_id: HashMap::new(),
        started: HashSet::new(),
        observed: HashSet::new(),
        tracks: HashMap::new(),
        channels: m.channels.iter().enumerate().map(|(i, c)| (c.as_str(), i)).collect(),
        channel_counts: vec![(0, 0); m.channels.len()],
        open_press: HashMap::new(),
        last_gesture: HashMap::new(),
        cur_f: None,
        cur_rows: 0,
        prev_t: None,
        mark_i: 0,
        bad: false,
        keep,
        keep_boxes,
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
        if r.tr.rows + r.tr.bad_rows >= MAX_ROWS {
            issues.error("trace_too_large", format!("the trace has more than {MAX_ROWS} rows; reading stopped"), &at);
            r.tr.truncated = true;
            break;
        }
        match serde_json::from_str::<Value>(text) {
            Ok(v) if v.is_object() => {
                r.bad = false;
                r.row(&v, line, issues);
                if r.bad {
                    r.tr.bad_rows += 1;
                }
            }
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
    let mut tr = r.finish(issues);
    tr.errors = issues.error_count - errors_before;
    tr
}

impl Reader<'_> {
    fn at(&self, line: u64) -> At {
        At::file(&self.file).line(line)
    }

    /// An error that rejects the current row.
    fn reject(&mut self, issues: &mut Issues, code: &'static str, message: String, at: &At) {
        self.bad = true;
        issues.error(code, message, at);
    }

    /// A name from the row, interned; `None` (and the row rejected) when it cannot be kept.
    fn name(&mut self, s: &str, field: &str, line: u64, issues: &mut Issues) -> Option<Sym> {
        match self.tr.names.intern(s) {
            Ok(k) => Some(k),
            Err("name_too_long") => {
                let at = self.at(line).field(field);
                self.reject(issues, "name_too_long", format!("line {line}: {field} is longer than {MAX_NAME_BYTES} bytes"), &at);
                None
            }
            Err(code) => {
                let at = self.at(line).field(field);
                self.reject(issues, code, format!("line {line}: the trace's names exceed {} MiB", MAX_NAMES_BYTES >> 20), &at);
                None
            }
        }
    }

    /// An optional string field, interned.
    fn opt_name(&mut self, v: Option<&Value>, field: &str, line: u64, issues: &mut Issues) -> Result<Option<Sym>, ()> {
        match v {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => self.name(s, field, line, issues).map(Some).ok_or(()),
            Some(_) => {
                let at = self.at(line).field(field);
                self.reject(issues, "field_invalid", format!("line {line}: {field} must be a string"), &at);
                Err(())
            }
        }
    }

    /// A run or pointer id: an integer or a non-empty string.
    fn ident(&mut self, v: &Value, field: &str, line: u64, issues: &mut Issues) -> Option<Ident> {
        match v {
            Value::Number(n) if n.is_i64() => Some(Ident::Int(n.as_i64().unwrap() as i128)),
            Value::Number(n) if n.is_u64() => Some(Ident::Int(n.as_u64().unwrap() as i128)),
            Value::String(s) if !s.is_empty() => self.name(s, field, line, issues).map(Ident::Str),
            _ => None,
        }
    }

    fn ident_json(&self, i: Option<Ident>) -> Value {
        ident_json(&self.tr.names, i)
    }

    fn row(&mut self, v: &Value, line: u64, issues: &mut Issues) {
        let o = v.as_object().expect("an object row");
        let at = self.at(line);
        // Evaluation labels at any depth: the row is refused before anything in it is read.
        let (paths, n) = label_paths(v, 1);
        if n > 0 {
            let more = if n > 1 { format!(" (and {} more)", n - 1) } else { String::new() };
            self.reject(
                issues,
                "label_in_runtime_input",
                format!("line {line} carries `{}`{more}, which looks like an evaluation label: keep labels out of the runtime trace", paths[0]),
                &at.clone().field(&paths[0]),
            );
            return;
        }
        // Engine frame id and time.
        let f = match o.get("f") {
            None | Some(Value::Null) => None,
            Some(v) => match v.as_u64().filter(|&f| f <= MAX_FRAME) {
                Some(f) => Some(f),
                None => {
                    self.reject(
                        issues,
                        "frame_invalid",
                        format!("line {line}: f must be a non-negative integer engine frame id (at most 2^40)"),
                        &at.clone().field("f"),
                    );
                    return;
                }
            },
        };
        let t = match o.get("t") {
            None | Some(Value::Null) => None,
            Some(v) => match finite(v) {
                Some(t) => Some(t),
                None => {
                    self.reject(issues, "time_invalid", format!("line {line}: t must be a finite number of engine seconds"), &at.clone().field("t"));
                    return;
                }
            },
        };
        let ev: Option<&str> = match o.get("ev") {
            None => None,
            Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
            Some(_) => {
                self.reject(issues, "event_invalid", format!("line {line}: ev must be a non-empty string"), &at.clone().field("ev"));
                return;
            }
        };
        // A row without `ev` is an object sample when it names an object.
        let kind = match ev {
            Some("obj" | "sample") => "obj",
            None if o.contains_key("obj") => "obj",
            None => {
                self.reject(
                    issues,
                    "event_invalid",
                    format!("line {line} has no ev and no obj: it is neither an event nor an object sample"),
                    &at.clone().field("ev"),
                );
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
            self.reject(issues, "stamp_missing", format!("line {line} has no {what}"), &at);
            return;
        }
        // Order: frames never go back; times never go back.
        if let (Some(f), Some(cur)) = (f, self.cur_f) {
            if f < cur {
                self.reject(
                    issues,
                    "order_invalid",
                    format!("line {line}: frame {f} comes after frame {cur}; rows must be in engine order"),
                    &at.clone().field("f"),
                );
                return;
            }
        }
        if let (Some(t), Some(p)) = (t, self.prev_t) {
            if t < p - 1e-9 {
                self.reject(issues, "order_invalid", format!("line {line}: t {t} comes after t {p}; rows must be in engine order"), &at.clone().field("t"));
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
        let ev_key = match kind {
            "other" => {
                let name = quote(ev.unwrap_or_default());
                if self.tr.by_ev.contains_key(&name) || self.tr.by_ev.len() < MAX_EV_NAMES {
                    name
                } else {
                    "(other unknown events)".to_string()
                }
            }
            k => k.to_string(),
        };
        *self.tr.by_ev.entry(ev_key).or_default() += 1;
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
            "obj" => self.sample(o, st, line, issues),
            "down" | "up" | "tap" | "cancel" | "consume" => self.input(kind, o, st, issues),
            "anim_start" | "anim_end" => self.anim(kind, o, st, issues),
            "gap" => self.gap(o, f, line, issues),
            "telemetry" => self.telemetry(o, st, issues),
            "marker" => match o.get("name") {
                Some(Value::String(n)) => {
                    if let Some(k) = self.name(n, "name", line, issues) {
                        if self.tr.markers.len() < MAX_ENTITIES {
                            self.tr.markers.push((k, st));
                        }
                    }
                }
                _ => self.reject(issues, "event_invalid", format!("line {line}: a marker needs a name"), &at.field("name")),
            },
            _ => issues.warn(
                "event_unknown",
                format!("line {line}: ev `{}` is not a motion/0.1 event; the row is counted and ignored", quote(ev.unwrap_or_default())),
                &at,
            ),
        }
    }

    fn telemetry(&mut self, o: &serde_json::Map<String, Value>, st: Stamp, issues: &mut Issues) {
        let line = st.line;
        let at = self.at(line);
        let ch = o.get("channel").and_then(Value::as_str).unwrap_or("");
        let Some(&i) = self.channels.get(ch) else {
            self.reject(
                issues,
                "telemetry_undeclared",
                format!("line {line}: channel `{}` is not declared in the manifest's telemetry", quote(ch)),
                &at.field("channel"),
            );
            return;
        };
        let keep = |value: Option<f64>, tr: &mut Trace| {
            if tr.samples.len() < MAX_SAMPLES {
                tr.samples.push(Sample { channel: i as u32, f: st.f, t: st.t, value });
            } else {
                tr.samples_dropped += 1;
            }
        };
        match o.get("value") {
            Some(v) if finite(v).is_some() => {
                self.channel_counts[i].0 += 1;
                if self.keep {
                    keep(finite(v), &mut self.tr);
                }
            }
            None | Some(Value::Null) => {
                self.channel_counts[i].1 += 1;
                if self.keep {
                    keep(None, &mut self.tr);
                }
            }
            Some(_) => self.reject(
                issues,
                "telemetry_invalid",
                format!("line {line}: value must be a finite number, or null when the measurement is missing"),
                &at.field("value"),
            ),
        }
    }

    fn sample(&mut self, o: &serde_json::Map<String, Value>, st: Stamp, line: u64, issues: &mut Issues) {
        let f = st.f;
        let at = self.at(line);
        let Some(obj) = o.get("obj").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            self.reject(issues, "sample_invalid", format!("line {line}: an object sample needs a non-empty obj (its stable id)"), &at.field("obj"));
            return;
        };
        for k in ["x", "y", "sx", "sy", "rot"] {
            if let Some(v) = o.get(k) {
                if !v.is_null() && finite(v).is_none() {
                    self.reject(issues, "sample_invalid", format!("line {line}: {k} must be a finite number (or null when unknown)"), &at.clone().field(k));
                }
            }
        }
        if let Some(v) = o.get("a") {
            if !v.is_null() && !finite(v).is_some_and(|a| (0.0..=1.0).contains(&a)) {
                self.reject(issues, "sample_invalid", format!("line {line}: alpha a must be in [0, 1] (or null when unknown)"), &at.clone().field("a"));
            }
        }
        if let Some(v) = o.get("vis") {
            if !v.is_null() && !v.is_boolean() {
                self.reject(issues, "sample_invalid", format!("line {line}: vis must be true or false (or null when unknown)"), &at.clone().field("vis"));
            }
        }
        if let Some(v) = o.get("bbox_px") {
            let ok = v
                .as_array()
                .is_some_and(|a| a.len() == 4 && a.iter().all(|x| finite(x).is_some()) && finite(&a[2]).unwrap() >= 0.0 && finite(&a[3]).unwrap() >= 0.0);
            if !ok && !v.is_null() {
                self.reject(issues, "sample_invalid", format!("line {line}: bbox_px is [x, y, width, height] in media pixels"), &at.clone().field("bbox_px"));
            }
        }
        if self.bad {
            return;
        }
        let Some(k) = self.name(obj, "obj", line, issues) else { return };
        let ti = match self.tracks.get(&k) {
            Some(&i) => i,
            None => {
                if self.tr.tracks.len() >= MAX_ENTITIES {
                    self.reject(issues, "trace_too_large", format!("line {line}: more than {MAX_ENTITIES} objects"), &at);
                    return;
                }
                self.tr.tracks.push((k, Track::default()));
                self.tracks.insert(k, self.tr.tracks.len() - 1);
                self.tr.tracks.len() - 1
            }
        };
        let tr = &mut self.tr.tracks[ti].1;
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
        if self.keep_boxes {
            if self.tr.boxes.len() < MAX_BOX_SAMPLES {
                let bbox = o.get("bbox_px").and_then(Value::as_array).and_then(|a| {
                    let v: Vec<f64> = a.iter().filter_map(finite).collect();
                    (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
                });
                self.tr.boxes.push(BoxSample { obj: k, stamp: st, bbox, vis: o.get("vis").and_then(Value::as_bool) });
            } else {
                self.tr.boxes_dropped += 1;
            }
        }
    }

    fn position(&mut self, o: &serde_json::Map<String, Value>, line: u64, issues: &mut Issues) -> Result<Option<Position>, ()> {
        let at = self.at(line);
        let x = o.get("x").and_then(finite);
        let y = o.get("y").and_then(finite);
        if o.contains_key("x") != x.is_some() || o.contains_key("y") != y.is_some() || x.is_some() != y.is_some() {
            self.reject(issues, "input_invalid", format!("line {line}: x and y go together and must be finite numbers"), &at.field("x"));
            return Err(());
        }
        let bbox = match o.get("bbox_px") {
            None | Some(Value::Null) => None,
            Some(v) => match v.as_array().filter(|a| a.len() == 4).and_then(|a| Some([finite(&a[0])?, finite(&a[1])?, finite(&a[2])?, finite(&a[3])?])) {
                Some(b) => Some(b),
                None => {
                    self.reject(issues, "input_invalid", format!("line {line}: bbox_px is [x, y, width, height] in media pixels"), &at.field("bbox_px"));
                    return Err(());
                }
            },
        };
        Ok(match (x, y, bbox) {
            (Some(x), Some(y), _) => Some(Position::Xy(x, y)),
            (_, _, Some(b)) => Some(Position::BboxPx(b)),
            _ => None,
        })
    }

    fn input(&mut self, kind: &str, o: &serde_json::Map<String, Value>, st: Stamp, issues: &mut Issues) {
        let at = self.at(st.line);
        let line = st.line;
        let pointer = match o.get("pointer") {
            None | Some(Value::Null) => Ident::Int(0),
            Some(v) => match self.ident(v, "pointer", line, issues) {
                Some(p) => p,
                None => {
                    if !self.bad {
                        self.reject(issues, "input_invalid", format!("line {line}: pointer must be an integer or a non-empty string"), &at.field("pointer"));
                    }
                    return;
                }
            },
        };
        let Ok(target) = self.opt_name(o.get("target"), "target", line, issues) else { return };
        let Ok(consumer) = self.opt_name(o.get("consumer"), "consumer", line, issues) else { return };
        let Ok(position) = self.position(o, line, issues) else { return };
        if kind == "consume" {
            match self.last_gesture.get(&pointer) {
                Some(&g) if self.tr.gestures[g].consumed.is_none() => {
                    let g = &mut self.tr.gestures[g];
                    g.consumed = Some(st);
                    g.consumer = target.or(consumer);
                }
                _ => {
                    let p = self.ident_json(Some(pointer));
                    issues.warn("consume_without_input", format!("line {line}: a consumption with no unconsumed input on pointer {p}"), &at)
                }
            }
            return;
        }
        if self.tr.gestures.len() >= MAX_ENTITIES {
            self.reject(issues, "trace_too_large", format!("line {line}: more than {MAX_ENTITIES} inputs"), &at);
            return;
        }
        if kind == "down" {
            if let Some(&g) = self.open_press.get(&pointer) {
                let p = self.ident_json(Some(pointer));
                issues.warn(
                    "press_unreleased",
                    format!("line {line}: pointer {p} is pressed again before its release (line {})", self.tr.gestures[g].press.unwrap().line),
                    &at,
                );
            }
            self.tr.gestures.push(Gesture { pointer, press: Some(st), release_kind: None, release: None, consumed: None, consumer: None, target, position });
            let g = self.tr.gestures.len() - 1;
            self.open_press.insert(pointer, g);
            self.last_gesture.insert(pointer, g);
            return;
        }
        let rk: &'static str = match kind {
            "up" => "up",
            "tap" => "tap",
            _ => "cancel",
        };
        match self.open_press.remove(&pointer) {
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
                    let p = self.ident_json(Some(pointer));
                    issues.warn("release_without_press", format!("line {line}: {rk} on pointer {p} without a press"), &at);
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
                self.last_gesture.insert(pointer, self.tr.gestures.len() - 1);
            }
        }
    }

    fn anim(&mut self, kind: &str, o: &serde_json::Map<String, Value>, st: Stamp, issues: &mut Issues) {
        let at = self.at(st.line);
        let line = st.line;
        let Some(id_str) = o.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            self.reject(issues, "anim_invalid", format!("line {line}: {kind} needs a non-empty id (the animation's name)"), &at.field("id"));
            return;
        };
        let run = match o.get("run") {
            None | Some(Value::Null) => None,
            Some(v) => match self.ident(v, "run", line, issues) {
                Some(r) => Some(r),
                None => {
                    if !self.bad {
                        self.reject(issues, "anim_invalid", format!("line {line}: run must be an integer or a non-empty string"), &at.field("run"));
                    }
                    return;
                }
            },
        };
        let dur = match o.get("dur") {
            None | Some(Value::Null) => None,
            Some(v) => match finite(v).filter(|d| *d >= 0.0) {
                Some(d) => Some(d),
                None => {
                    self.reject(
                        issues,
                        "anim_invalid",
                        format!("line {line}: dur is the declared duration in seconds (a non-negative number)"),
                        &at.field("dur"),
                    );
                    return;
                }
            },
        };
        let interrupted = match o.get("interrupted") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => {
                self.reject(issues, "anim_invalid", format!("line {line}: interrupted must be true or false"), &at.field("interrupted"));
                return;
            }
        };
        let Some(id) = self.name(id_str, "id", line, issues) else { return };
        let Ok(target) = self.opt_name(o.get("target").or_else(|| o.get("obj")), "target", line, issues) else { return };
        let Ok(ease) = self.opt_name(o.get("ease"), "ease", line, issues) else { return };
        let key: RunKey = (id, run);
        let id_q = quote(id_str);
        if kind == "anim_start" {
            if let Some(&open) = self.open.get(&key) {
                let what = if run.is_some() { "with the same run id" } else { "without run ids" };
                let prev = self.tr.runs[open].start.map_or(0, |s| s.line);
                self.reject(
                    issues,
                    "run_duplicate_start",
                    format!("line {line}: `{id_q}` starts again {what} while the run started on line {prev} is open"),
                    &at.field("run"),
                );
                return;
            }
            if self.tr.runs.len() >= MAX_ENTITIES {
                self.reject(issues, "trace_too_large", format!("line {line}: more than {MAX_ENTITIES} animation runs"), &at);
                return;
            }
            if run.is_none() {
                issues.warn(
                    "run_missing",
                    format!("line {line}: {kind} of `{id_q}` has no run id; repeated or overlapping instances cannot be told apart"),
                    &at.clone().field("run"),
                );
            }
            if interrupted.is_some() {
                issues.warn(
                    "interrupted_on_start_ignored",
                    format!("line {line}: `interrupted` on anim_start is ignored; an anim_end says whether a run was interrupted"),
                    &at.clone().field("interrupted"),
                );
            }
            if run.is_some() && !self.started.insert(key) {
                let r = self.ident_json(run);
                issues.warn(
                    "run_id_reused",
                    format!("line {line}: run {r} of `{id_q}` was used before; give each instance its own run id"),
                    &at.clone().field("run"),
                );
            }
            let open_same = self.open_by_id.entry(id).or_default();
            let overlap_count = open_same.len() as u64;
            let overlap_sample: Vec<Option<Ident>> = open_same.iter().take(OVERLAP_SAMPLE).map(|&i| self.tr.runs[i].run).collect();
            self.tr.runs.push(Run { id, run, start: Some(st), end: None, interrupted: None, target, dur_s: dur, ease, overlap_count, overlap_sample });
            let i = self.tr.runs.len() - 1;
            self.open.insert(key, i);
            self.open_by_id.get_mut(&id).unwrap().insert(i);
        } else {
            match self.open.remove(&key) {
                Some(i) => {
                    if let Some(set) = self.open_by_id.get_mut(&id) {
                        set.remove(&i);
                    }
                    let r = &mut self.tr.runs[i];
                    r.end = Some(st);
                    r.interrupted = interrupted;
                    if r.target.is_none() {
                        r.target = target;
                    }
                }
                None => {
                    if self.tr.runs.len() >= MAX_ENTITIES {
                        self.reject(issues, "trace_too_large", format!("line {line}: more than {MAX_ENTITIES} animation runs"), &at);
                        return;
                    }
                    issues.warn("end_without_start", format!("line {line}: `{id_q}` ends without a start in the trace"), &at);
                    self.tr.runs.push(Run {
                        id,
                        run,
                        start: None,
                        end: Some(st),
                        interrupted,
                        target,
                        dur_s: dur,
                        ease,
                        overlap_count: 0,
                        overlap_sample: vec![],
                    });
                }
            }
            if run.is_none() {
                issues.warn(
                    "run_missing",
                    format!("line {line}: {kind} of `{id_q}` has no run id; repeated or overlapping instances cannot be told apart"),
                    &at.clone().field("run"),
                );
            }
            if interrupted.is_none() {
                issues.warn(
                    "interrupted_unknown",
                    format!("line {line}: anim_end of `{id_q}` does not say whether it was interrupted"),
                    &at.field("interrupted"),
                );
            }
        }
        if self.observed.insert(id) {
            self.tr.observed.push(id);
        }
    }

    fn gap(&mut self, o: &serde_json::Map<String, Value>, f: Option<u64>, line: u64, issues: &mut Issues) {
        let at = self.at(line);
        let n = o.get("frames").and_then(Value::as_u64).filter(|&n| n > 0 && n <= MAX_FRAME);
        let (Some(f), Some(n)) = (f, n) else {
            self.reject(issues, "gap_invalid", format!("line {line}: a gap needs f (its first missing engine frame) and frames (how many, at least 1)"), &at);
            return;
        };
        if let Some(c) = self.cur_f.filter(|&c| f <= c) {
            self.reject(issues, "order_invalid", format!("line {line}: a gap from frame {f} is marked after rows of frame {c}"), &at);
            return;
        }
        if let Some(last) = self.tr.marked_gaps.last().map(|g| g.1).filter(|&e| f < e) {
            self.reject(
                issues,
                "gap_invalid",
                format!("line {line}: gaps are marked in order and do not overlap (the previous one ends at frame {last})"),
                &at,
            );
            return;
        }
        if self.tr.marked_gaps.len() >= MAX_ENTITIES {
            self.reject(issues, "trace_too_large", format!("line {line}: more than {MAX_ENTITIES} marked gaps"), &at);
            return;
        }
        let Ok(reason) = self.opt_name(o.get("reason"), "reason", line, issues) else { return };
        self.tr.marked_gaps.push((f, f.saturating_add(n), reason));
    }

    fn finish(mut self, issues: &mut Issues) -> Trace {
        let tr = &mut self.tr;
        // Unmarked gaps minus marked ones. Both lists are in frame order and the marks do not
        // overlap: one sweep.
        let marks: Vec<(u64, u64)> = tr.marked_gaps.iter().map(|g| (g.0, g.1)).collect();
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
        for (c, &n) in self.m.channels.iter().zip(&self.channel_counts) {
            tr.telemetry.insert(c.clone(), n);
        }
        // The first unreleased press and the open runs, in trace order.
        if let Some(&g) = self.open_press.values().min() {
            issues.warn(
                "press_unreleased",
                format!("the trace ends with {} press(es) not released (first on line {})", self.open_press.len(), tr.gestures[g].press.unwrap().line),
                &At::file(&self.file),
            );
        }
        let mut open: Vec<usize> = self.open.values().copied().collect();
        open.sort_unstable();
        for i in open {
            let r = &tr.runs[i];
            issues.warn(
                "run_incomplete",
                format!("`{}` run {} has no end in the trace: its outcome is unknown", quote(tr.names.get(r.id)), ident_json(&tr.names, r.run)),
                &At::file(&self.file).line(r.start.unwrap().line),
            );
        }
        self.tr
    }
}

/// An identifier as written: an integer, a string, or null.
pub fn ident_json(names: &Names, i: Option<Ident>) -> Value {
    match i {
        None => Value::Null,
        Some(Ident::Int(n)) => i64::try_from(n).map(Value::from).unwrap_or_else(|_| Value::from(n as u64)),
        Some(Ident::Str(s)) => Value::from(names.get(s)),
    }
}

/// The trace's coverage facts for the report.
pub fn report(tr: &Trace, m: &Manifest) -> Value {
    let declared = m.frames;
    // Complete: every engine frame of the run has rows, no gap (marked or not), no error and
    // nothing unread, and the end is known.
    let mut why: Vec<&str> = vec![];
    if tr.truncated {
        why.push("the trace was not read to its end");
    }
    if tr.bad_rows > 0 {
        why.push("some rows could not be used");
    }
    if tr.errors > 0 && tr.bad_rows == 0 && !tr.truncated {
        why.push("the trace has errors");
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
        "errors": tr.errors,
        "engine_frames": {
            "first": tr.first_f, "last": tr.last_f, "with_rows": tr.frames_with_rows,
            "max_rows_per_frame": tr.max_rows_per_frame, "declared": declared,
        },
        "engine_time_s": {"first": tr.first_t, "last": tr.last_t},
        "rows_without_f": tr.rows_without_f,
        "marked_gaps": tr.marked_gaps.iter().take(1000).map(|g| json!({"frames": [g.0, g.1], "reason": g.2.map(|r| tr.names.get(r))})).collect::<Vec<_>>(),
        "marked_gap_count": tr.marked_gaps.len(),
        "unmarked_gaps": tr.unmarked_gaps.iter().take(1000).map(|g| json!([g.0, g.1])).collect::<Vec<_>>(),
        "unmarked_gap_count": if tr.gaps_not_kept > 0 { Value::Null } else { json!(tr.unmarked_gaps.len()) },
        "unmarked_gaps_listed": tr.unmarked_gaps.len().min(1000),
        "complete": complete,
        "incomplete_because": why,
    })
}

/// Whether coverage and inactivity may be inferred: `Ok` when the trace is complete and the
/// session valid, otherwise why not.
pub type Basis<'a> = Result<(), &'a str>;

/// Animation coverage: declared, observed, never triggered (when that can be known).
pub fn animations(tr: Option<&Trace>, m: &Manifest, basis: Basis) -> Value {
    let names = tr.map(|t| &t.names);
    let name = |s: Sym| names.map(|n| n.get(s)).unwrap_or("");
    let runs: Vec<Value> = tr
        .map(|t| {
            t.runs
                .iter()
                .take(MAX_LISTED)
                .map(|r| {
                    json!({
                        "id": name(r.id), "run": ident_json(&t.names, r.run), "status": r.status(),
                        "start": r.start.map(|s| s.json()), "end": r.end.map(|s| s.json()),
                        "interrupted": r.interrupted, "target": r.target.map(name),
                        "declared_dur_s": r.dur_s, "ease": r.ease.map(name),
                        "engine_frames": match (r.start.and_then(|s| s.f), r.end.and_then(|s| s.f)) { (Some(a), Some(b)) => Some(b.saturating_sub(a)), _ => None },
                        "engine_s": match (r.start.and_then(|s| s.t), r.end.and_then(|s| s.t)) { (Some(a), Some(b)) => Some(super::r9(b - a)), _ => None },
                        "overlapped": {
                            "count": r.overlap_count,
                            "sample": r.overlap_sample.iter().map(|&i| ident_json(&t.names, i)).collect::<Vec<_>>(),
                            "truncated": r.overlap_count > r.overlap_sample.len() as u64,
                        },
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let observed: Vec<&str> = tr.map(|t| t.observed.iter().map(|&s| t.names.get(s)).collect()).unwrap_or_default();
    let observed_set: HashSet<&str> = observed.iter().copied().collect();
    let mut status: BTreeMap<&str, u64> = BTreeMap::new();
    for r in tr.map(|t| t.runs.as_slice()).unwrap_or(&[]) {
        *status.entry(r.status()).or_default() += 1;
    }
    let (coverage, never, reason): (&str, Option<Vec<&str>>, Option<&str>) = match (&m.animations, tr, basis) {
        (None, _, _) => ("unknown", None, Some("the manifest has no animation catalog: animations that never ran cannot be listed")),
        (Some(_), None, _) => ("unknown", None, Some("there is no event trace")),
        (Some(_), Some(_), Err(why)) => ("unknown", None, Some(why)),
        (Some(cat), Some(_), Ok(())) => ("complete", Some(cat.iter().map(String::as_str).filter(|c| !observed_set.contains(c)).collect()), None),
    };
    let catalog: Option<HashSet<&str>> = m.animations.as_ref().map(|c| c.iter().map(String::as_str).collect());
    let not_observed: Option<Vec<&str>> = m.animations.as_ref().map(|cat| cat.iter().map(String::as_str).filter(|c| !observed_set.contains(c)).collect());
    let undeclared: Option<Vec<&str>> = catalog.as_ref().map(|cat| observed.iter().copied().filter(|o| !cat.contains(o)).collect());
    let total = tr.map_or(0, |t| t.runs.len());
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
        "runs_total": total,
        "runs_listed": runs.len(),
        "runs": runs,
    })
}

/// Input gestures for the report (the first [`MAX_LISTED`]).
pub fn inputs(tr: &Trace) -> Value {
    let name = |s: Sym| tr.names.get(s);
    Value::Array(
        tr.gestures
            .iter()
            .take(MAX_LISTED)
            .map(|g| {
                json!({
                    "pointer": ident_json(&tr.names, Some(g.pointer)),
                    "press": g.press.map(|s| s.json()),
                    "release": g.release.map(|s| s.json()),
                    "release_kind": g.release_kind,
                    "consumed": g.consumed.map(|s| s.json()),
                    "consumer": g.consumer.map(name),
                    "target": g.target.map(name),
                    "position": g.position.map(|p| match p {
                        Position::Xy(x, y) => json!({"x": x, "y": y, "space": "coordinates"}),
                        Position::BboxPx(b) => json!({"bbox_px": b, "space": "media_px"}),
                    }),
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

/// Object tracks: what silence on a frame means for each object (the first [`MAX_LISTED`] by
/// name).
pub fn objects(tr: &Trace, m: &Manifest, basis: Basis) -> Value {
    let frames = m.frames;
    let silence = match (m.inactive_policy, basis) {
        (InactivePolicy::Omitted, Ok(())) => "inactive",
        (InactivePolicy::Sampled, Ok(())) => "missing_sample",
        _ => "unknown",
    };
    let why = match (m.inactive_policy, basis) {
        (InactivePolicy::Unknown, _) => Some("the manifest does not declare inactive_policy"),
        (_, Ok(())) => None,
        (_, Err(why)) => Some(why),
    };
    let mut order: Vec<usize> = (0..tr.tracks.len()).collect();
    order.sort_by(|&a, &b| tr.names.get(tr.tracks[a].0).cmp(tr.names.get(tr.tracks[b].0)));
    let tracks: Vec<Value> = order
        .iter()
        .take(MAX_LISTED)
        .map(|&i| {
            let (name, t) = &tr.tracks[i];
            let silent = frames.map(|n| n.saturating_sub(t.frames));
            json!({
                "obj": tr.names.get(*name), "samples": t.samples, "frames_with_samples": t.frames,
                "first_f": t.first_f, "last_f": t.last_f,
                "silent_frames": silent,
                "silent_frames_mean": silence,
                "samples_with_bbox_px": t.with_bbox_px,
                "samples_vis_false": t.invisible,
                "missing_fields": t.missing,
            })
        })
        .collect();
    json!({
        "inactive_policy": m.inactive_policy.name(), "silence_means": silence, "silence_unknown_because": why,
        "tracks_total": tr.tracks.len(), "tracks_listed": tracks.len(), "tracks": tracks,
    })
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

    fn codes(i: &Issues) -> Vec<&'static str> {
        i.errors.iter().map(|e| e.code).collect()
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
        let a = animations(Some(&t), &m, Ok(()));
        assert_eq!(a["never_triggered"], json!([]));
        assert_eq!(a["runs"][1]["run"], json!("2"));
        // Frame 0 has no sample of p: inactive (declared omitted, complete trace).
        let o = objects(&t, &m, Ok(()));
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
{"f":6,"ev":"anim_start","id":"a","run":"3"}
"#;
        let (t, i) = rd(text, &m);
        assert!(!i.has_errors(), "{:?}", i.errors);
        assert_eq!(t.runs.iter().map(|r| r.status()).collect::<Vec<_>>(), ["start_unseen", "completed", "ended", "incomplete", "incomplete"]);
        let a = animations(Some(&t), &m, Err("the trace is incomplete"));
        assert_eq!(a["runs"][2]["overlapped"], json!({"count": 1, "sample": ["x"], "truncated": false}));
        // Typed ids: 3 and "3" are two runs, the second overlapping the first.
        assert_eq!((a["runs"][3]["run"].clone(), a["runs"][4]["run"].clone()), (json!(3), json!("3")));
        assert_eq!(a["runs"][4]["overlapped"]["sample"], json!([3]));
        assert_eq!(a["coverage"], json!("unknown"));
        assert_eq!(a["never_triggered"], Value::Null);
    }

    #[test]
    fn many_concurrent_runs_keep_an_exact_count_and_a_bounded_sample() {
        let m = manifest(json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": 30}));
        let mut text = String::new();
        for i in 0..3000 {
            text.push_str(&format!("{{\"f\":0,\"ev\":\"anim_start\",\"id\":\"a\",\"run\":{i}}}\n"));
        }
        // End a few in the middle: the sample stays the earliest still open.
        for i in [0, 2] {
            text.push_str(&format!("{{\"f\":1,\"ev\":\"anim_end\",\"id\":\"a\",\"run\":{i},\"interrupted\":false}}\n"));
        }
        text.push_str("{\"f\":1,\"ev\":\"anim_start\",\"id\":\"a\",\"run\":\"late\"}\n");
        let (t, i) = rd(&text, &m);
        assert!(!i.has_errors());
        let last = t.runs.last().unwrap();
        assert_eq!(last.overlap_count, 2998);
        assert_eq!(last.overlap_sample, [Some(Ident::Int(1)), Some(Ident::Int(3)), Some(Ident::Int(4)), Some(Ident::Int(5))]);
        assert_eq!(t.runs[2999].overlap_count, 2999);
        assert!(t.runs.iter().all(|r| r.overlap_sample.len() <= OVERLAP_SAMPLE));
        // The warnings for the open runs come in start order.
        let w: Vec<u64> = i.warnings.iter().filter(|w| w.code == "run_incomplete").map(|w| w.line.unwrap()).collect();
        assert!(w.windows(2).all(|p| p[0] < p[1]));
    }

    #[test]
    fn duplicate_start_order_and_damage_are_errors() {
        let m = fixed();
        let text = "{\"f\":0,\"ev\":\"anim_start\",\"id\":\"a\",\"run\":1}\n{\"f\":1,\"ev\":\"anim_start\",\"id\":\"a\",\"run\":1}\n{\"f\":0,\"obj\":\"p\"}\n{\"f\":2,\"obj\":\n[1]\n{\"f\":3,\"obj\":\"p\",\"a\":1.5}\n{\"f\":3,\"obj\":\"p\",\"meta\":{\"expected\":\"jump\"}}\n{\"t\":1,\"obj\":\"p\"}\n";
        let (t, i) = rd(text, &m);
        assert_eq!(
            codes(&i),
            ["run_duplicate_start", "order_invalid", "row_malformed", "row_not_object", "sample_invalid", "label_in_runtime_input", "stamp_missing"]
        );
        assert_eq!(i.errors[2].line, Some(4));
        assert_eq!(i.errors[5].field.as_deref(), Some("meta.expected"));
        assert_eq!(t.bad_rows, 7);
        assert_eq!(t.errors, 7);
    }

    /// Every kind of rejected row counts once, however many errors it raised, and makes the trace
    /// incomplete.
    #[test]
    fn rejected_rows_count_once_and_make_the_trace_incomplete() {
        let m = fixed();
        let ok = (0..6).map(|f| format!("{{\"f\":{f},\"obj\":\"p\",\"x\":0,\"y\":0}}\n")).collect::<String>();
        let bad = [
            ("{\"f\":1,\"ev\":\"anim_start\",\"id\":\"b\",\"run\":1.5}\n", "anim_invalid"),
            ("{\"f\":1,\"ev\":\"anim_end\",\"id\":\"b\",\"run\":1,\"interrupted\":\"yes\"}\n", "anim_invalid"),
            ("{\"f\":1,\"ev\":\"anim_start\",\"id\":\"b\",\"run\":1,\"dur\":-1}\n", "anim_invalid"),
            ("{\"f\":1,\"ev\":\"anim_start\",\"id\":\"b\",\"run\":1,\"target\":7}\n", "field_invalid"),
            ("{\"f\":1,\"ev\":\"down\",\"pointer\":[1]}\n", "input_invalid"),
            ("{\"f\":1,\"ev\":\"tap\",\"x\":1}\n", "input_invalid"),
            ("{\"f\":1,\"ev\":\"down\",\"bbox_px\":[1,2]}\n", "input_invalid"),
            ("{\"f\":1,\"obj\":\"p\",\"a\":2,\"vis\":3,\"x\":\"no\"}\n", "sample_invalid"),
            ("{\"f\":1,\"ev\":\"gap\"}\n", "gap_invalid"),
            ("{\"f\":1,\"ev\":\"telemetry\",\"channel\":\"none\",\"value\":1}\n", "telemetry_undeclared"),
            ("{\"f\":1,\"ev\":\"marker\"}\n", "event_invalid"),
            ("{\"f\":1,\"ev\":\"anim_start\",\"id\":\"b\",\"run\":1,\"ease\":\"x\",\"notes\":[{\"labels\":1}]}\n", "label_in_runtime_input"),
        ];
        let split = ok.find("{\"f\":1").unwrap();
        for (row, code) in bad {
            // `b` ran in the rejected row only: it must not be reported as never triggered.
            let text = format!("{}{row}{}", &ok[..split], &ok[split..]);
            let (t, i) = rd(&text, &m);
            assert!(codes(&i).contains(&code), "{row}: {:?}", codes(&i));
            assert_eq!(t.bad_rows, 1, "{row}");
            let rep = report(&t, &m);
            assert_eq!(rep["complete"], json!(false), "{row}");
            assert!(rep["incomplete_because"].as_array().unwrap().iter().any(|w| w == "some rows could not be used"));
            let basis: Basis = if rep["complete"] == json!(true) { Ok(()) } else { Err("the trace is incomplete") };
            let a = animations(Some(&t), &m, basis);
            assert_eq!(a["never_triggered"], Value::Null, "{row}");
            assert_eq!(objects(&t, &m, basis)["silence_means"], json!("unknown"));
        }
    }

    #[test]
    fn names_are_bounded() {
        let m = fixed();
        let long = "n".repeat(MAX_NAME_BYTES + 1);
        let (t, i) = rd(&format!("{{\"f\":0,\"obj\":\"{long}\"}}\n{{\"f\":0,\"ev\":\"anim_start\",\"id\":\"a\",\"run\":\"{long}\"}}\n"), &m);
        assert_eq!(codes(&i), ["name_too_long", "name_too_long"]);
        assert_eq!(t.bad_rows, 2);
        assert!(t.runs.is_empty() && t.tracks.is_empty());
        // Unknown event names are counted under at most MAX_EV_NAMES keys.
        let text: String = (0..200).map(|k| format!("{{\"f\":0,\"ev\":\"custom{k}\"}}\n")).collect();
        let (t, _) = rd(&text, &m);
        assert_eq!(t.by_ev.len(), MAX_EV_NAMES + 1);
        assert_eq!(t.by_ev.values().sum::<u64>(), 200);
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
        let o = objects(&t, &m, Err("the trace is incomplete"));
        assert_eq!(o["silence_means"], json!("unknown"));
    }

    #[test]
    fn many_gaps_are_subtracted_in_one_sweep() {
        let m = fixed();
        // Marks at 2-3 and 10-12; rows at 0, 5, 9, 11, 13, 20.
        let text = "{\"f\":0,\"obj\":\"p\"}\n{\"ev\":\"gap\",\"f\":2,\"frames\":2}\n{\"ev\":\"gap\",\"f\":10,\"frames\":3}\n{\"f\":5,\"obj\":\"p\"}\n{\"f\":9,\"obj\":\"p\"}\n{\"f\":11,\"obj\":\"p\"}\n{\"f\":13,\"obj\":\"p\"}\n{\"f\":20,\"obj\":\"p\"}\n";
        let (t, i) = rd(text, &m);
        assert!(!i.has_errors(), "{:?}", i.errors);
        assert_eq!(i.warnings.iter().map(|w| w.code).collect::<Vec<_>>(), ["rows_inside_gap"]);
        assert_eq!(t.unmarked_gaps, [(1, 2), (4, 5), (6, 9), (14, 20)]);
        // Overlapping or out-of-order marks are refused.
        let (t, i) = rd("{\"ev\":\"gap\",\"f\":4,\"frames\":3}\n{\"ev\":\"gap\",\"f\":5,\"frames\":1}\n", &m);
        assert_eq!(codes(&i), ["gap_invalid"]);
        assert_eq!(t.bad_rows, 1);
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
        assert_eq!(v[2]["pointer"], json!("touch-2"));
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
        assert_eq!(codes(&i), ["telemetry_undeclared"]);
        assert_eq!(t.bad_rows, 1);
    }
}
