//! The session manifest (`session.json`, format `motion/0.1`): what the capture declares about
//! its clock, media, trace, coordinates, regions, telemetry and scope. Every field the manifest
//! leaves out stays unknown; nothing is filled in with zero.

use super::{describe, label_paths, quote, strip_labels, At, Issues, SCHEMA};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

/// Largest manifest read, bytes.
pub const MAX_MANIFEST_BYTES: u64 = 1 << 20;

/// Which question the capture answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Authored motion rendered at a fixed simulation step, offscreen. Says nothing about
    /// interactive performance.
    FixedOffscreen,
    /// Live playback on a device, recorded with a live clock.
    RealtimeDevice,
    /// A recording or export whose timing source is not an engine step (a recorder, an editor).
    Imported,
    /// No manifest: a bare video.
    Bare,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::FixedOffscreen => "fixed_offscreen",
            Mode::RealtimeDevice => "realtime_device",
            Mode::Imported => "imported",
            Mode::Bare => "bare_video",
        }
    }
}

/// What the engine's `t` counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockKind {
    /// A fixed simulation step: `t = f * step_num / step_den`.
    Simulation,
    /// A live monotonic clock (elapsed seconds).
    Monotonic,
    /// A live wall clock (can jump).
    Wall,
    Unknown,
}

impl ClockKind {
    pub fn name(self) -> &'static str {
        match self {
            ClockKind::Simulation => "simulation",
            ClockKind::Monotonic => "monotonic",
            ClockKind::Wall => "wall",
            ClockKind::Unknown => "unknown",
        }
    }
    fn parse(s: &str) -> Option<ClockKind> {
        Some(match s {
            "simulation" => ClockKind::Simulation,
            "monotonic" => ClockKind::Monotonic,
            "wall" => ClockKind::Wall,
            "unknown" => ClockKind::Unknown,
            _ => return None,
        })
    }
}

/// What the absence of an object's sample on a frame means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InactivePolicy {
    /// Inactive objects are left out: silence means inactive, when the trace is complete.
    Omitted,
    /// Every object is sampled every frame, inactive ones with `vis: false`: silence is a
    /// missing sample.
    Sampled,
    Unknown,
}

impl InactivePolicy {
    pub fn name(self) -> &'static str {
        match self {
            InactivePolicy::Omitted => "omitted",
            InactivePolicy::Sampled => "sampled",
            InactivePolicy::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Anchor {
    pub engine_s: f64,
    pub engine_f: Option<u64>,
    pub media_pts_s: f64,
    pub uncertainty_s: f64,
    pub reference: String,
}

/// The manifest as read: typed fields for the checks, and `echo` (the declared facts, normalised)
/// for the report.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub mode: Mode,
    pub clock: ClockKind,
    /// manifest (an explicit kind), mode (implied by `fixed_offscreen`), absent.
    pub clock_source: &'static str,
    pub clock_description: Option<String>,
    pub step: Option<(u64, u64)>,
    pub media: Option<String>,
    pub events: Option<String>,
    pub viewport: Option<(u64, u64)>,
    pub frames: Option<u64>,
    /// The animation catalog; `None` when the manifest has none (coverage unknown).
    pub animations: Option<Vec<String>>,
    pub inactive_policy: InactivePolicy,
    pub anchors: Vec<Anchor>,
    pub region_ids: Vec<String>,
    /// Telemetry channels declared.
    pub channels: Vec<String>,
    /// Each channel's role (RM-02: `render_frame`, `capture_frame`, `intent_motion`), source
    /// and unit, in the order of `channels`.
    pub roles: Vec<Option<&'static str>>,
    pub sources: Vec<&'static str>,
    pub units: Vec<String>,
    pub capture_permission: Option<String>,
    /// The frame rate the application aimed at, `num/den` frames per second (RM-02).
    pub target_rate: Option<(u64, u64)>,
    pub echo: Map<String, Value>,
}

impl Manifest {
    /// The manifest of a bare video: everything unknown.
    pub fn bare() -> Manifest {
        Manifest {
            mode: Mode::Bare,
            clock: ClockKind::Unknown,
            clock_source: "absent",
            clock_description: None,
            step: None,
            media: None,
            events: None,
            viewport: None,
            frames: None,
            animations: None,
            inactive_policy: InactivePolicy::Unknown,
            anchors: vec![],
            region_ids: vec![],
            channels: vec![],
            roles: vec![],
            sources: vec![],
            units: vec![],
            capture_permission: None,
            target_rate: None,
            echo: Map::new(),
        }
    }

    /// Seconds per engine step.
    pub fn step_s(&self) -> Option<f64> {
        self.step.map(|(n, d)| n as f64 / d as f64)
    }
}

const KNOWN: [&str; 25] = [
    "schema",
    "mode",
    "media",
    "events",
    "clock",
    "step_num",
    "step_den",
    "viewport",
    "logical_viewport",
    "coordinates",
    "sample_phase",
    "sample",
    "animations",
    "frames",
    "mapping",
    "seed",
    "build",
    "inactive_policy",
    "anchors",
    "regions",
    "telemetry",
    "capture",
    "description",
    "notes",
    "target_rate",
];

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// A positive integer that fits the given bound.
fn pos_int(v: &Value, max: u64) -> Option<u64> {
    v.as_u64().filter(|&n| n > 0 && n <= max)
}

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

/// Reads the manifest from parsed JSON. Errors and warnings go to `issues`; the result is
/// always returned so that the report can show what was understood.
pub fn parse(v: &Value, file: &str, issues: &mut Issues) -> Manifest {
    let mut m = Manifest::bare();
    let at = |f: &str| At::file(file).field(f);
    // Evaluation labels, at any depth (inside build, notes, regions, unknown fields...): refused,
    // and removed before anything is read, so that no label value can reach the report.
    let (paths, n) = label_paths(v, 20);
    for p in &paths {
        issues.error(
            "label_in_runtime_input",
            format!("`{p}` looks like an evaluation label: keep labels in a separate file that the session does not reference"),
            &at(p),
        );
    }
    if n > paths.len() as u64 {
        issues.error("label_in_runtime_input", format!("{} more evaluation label keys in the manifest", n - paths.len() as u64), &At::file(file));
    }
    let stripped = strip_labels(v);
    let v = &stripped;
    let Some(o) = v.as_object() else {
        issues.error("manifest_not_object", format!("the manifest is {}, not a JSON object", type_name(v)), &At::file(file));
        return m;
    };
    for k in o.keys() {
        if !KNOWN.contains(&k.as_str()) {
            issues.warn("unknown_field", format!("`{}` is not a motion/0.1 field; it is ignored", quote(k)), &at(k));
        }
    }
    match o.get("schema") {
        Some(Value::String(s)) if s == SCHEMA => {}
        Some(Value::String(s)) => {
            issues.error("schema_unsupported", format!("schema `{}` is not supported; this build reads `{SCHEMA}`", quote(s)), &at("schema"))
        }
        Some(x) => issues.error("schema_unsupported", format!("schema is {}, not the string `{SCHEMA}`", type_name(x)), &at("schema")),
        None => issues.error("schema_missing", format!("the manifest has no `schema` (write \"schema\": \"{SCHEMA}\")"), &at("schema")),
    }
    m.mode = match o.get("mode") {
        Some(Value::String(s)) if s == "fixed_offscreen" => Mode::FixedOffscreen,
        Some(Value::String(s)) if s == "realtime_device" => Mode::RealtimeDevice,
        Some(Value::String(s)) if s == "imported" => Mode::Imported,
        Some(x) => {
            issues.error("mode_invalid", format!("mode {} is not fixed_offscreen, realtime_device or imported", describe(x)), &at("mode"));
            Mode::Imported
        }
        None => {
            issues.error("mode_missing", "the manifest has no `mode` (fixed_offscreen, realtime_device or imported)", &at("mode"));
            Mode::Imported
        }
    };
    let mut echo = Map::new();
    echo.insert("mode".into(), json!(m.mode.name()));

    // Clock: an explicit kind, or a description whose kind the mode may imply.
    let (mut kind, mut source, mut desc) = (None, "absent", None);
    match o.get("clock") {
        Some(Value::String(s)) => match ClockKind::parse(s) {
            Some(k) => {
                kind = Some(k);
                source = "manifest";
            }
            None => desc = Some(s.clone()),
        },
        Some(Value::Object(c)) => {
            for k in c.keys() {
                if !["kind", "description", "reference"].contains(&k.as_str()) {
                    issues.warn("unknown_field", format!("clock.{} is not a motion/0.1 field; it is ignored", quote(k)), &at(&format!("clock.{k}")));
                }
            }
            match c.get("kind") {
                Some(Value::String(s)) => match ClockKind::parse(s) {
                    Some(k) => {
                        kind = Some(k);
                        source = "manifest";
                    }
                    None => {
                        issues.error("clock_invalid", format!("clock.kind `{}` is not simulation, monotonic, wall or unknown", quote(s)), &at("clock.kind"))
                    }
                },
                Some(x) => issues.error("clock_invalid", format!("clock.kind is {}, not a string", type_name(x)), &at("clock.kind")),
                None => {}
            }
            match c.get("description") {
                Some(Value::String(s)) => desc = Some(s.clone()),
                Some(x) => issues.error("clock_invalid", format!("clock.description is {}, not a string", type_name(x)), &at("clock.description")),
                None => {}
            }
        }
        Some(x) => issues.error("clock_invalid", format!("clock is {}, not a kind, a description or an object", type_name(x)), &at("clock")),
        None => {}
    }
    m.clock = match (kind, m.mode) {
        (Some(k), _) => k,
        (None, Mode::FixedOffscreen) => {
            source = "mode";
            issues.warn(
                "clock_kind_implied",
                "the clock kind is not named; fixed_offscreen implies the simulation clock (write \"clock\": \"simulation\" or {\"kind\": \"simulation\", \"description\": ...})",
                &at("clock"),
            );
            ClockKind::Simulation
        }
        (None, _) => {
            issues.warn("clock_kind_unknown", "the clock kind is not named (simulation, monotonic or wall): engine times cannot be interpreted", &at("clock"));
            ClockKind::Unknown
        }
    };
    m.clock_source = source;
    m.clock_description = desc;
    match (m.mode, m.clock) {
        (Mode::FixedOffscreen, ClockKind::Monotonic | ClockKind::Wall) => {
            issues.error("clock_mode_conflict", format!("fixed_offscreen runs on a simulation clock, not a {} clock", m.clock.name()), &at("clock"))
        }
        (Mode::RealtimeDevice | Mode::Imported, ClockKind::Simulation) => {
            issues.error("clock_mode_conflict", format!("{} records a live clock; a simulation clock belongs to fixed_offscreen", m.mode.name()), &at("clock"))
        }
        _ => {}
    }

    // Fixed step.
    let num = o.get("step_num");
    let den = o.get("step_den");
    match (num, den) {
        (None, None) => {
            if m.mode == Mode::FixedOffscreen {
                issues.error("step_missing", "fixed_offscreen needs step_num and step_den (seconds per frame = step_num / step_den)", &at("step_num"));
            }
        }
        (Some(n), Some(d)) => match (pos_int(n, u32::MAX as u64), pos_int(d, u32::MAX as u64)) {
            (Some(n), Some(d)) => {
                if m.mode == Mode::FixedOffscreen {
                    m.step = Some((n, d));
                } else {
                    issues.error(
                        "step_with_live_clock",
                        format!("{} has no fixed step: record elapsed `t` per frame instead of step_num/step_den", m.mode.name()),
                        &at("step_num"),
                    );
                }
            }
            _ => issues.error("step_invalid", "step_num and step_den must be positive integers", &at("step_num")),
        },
        _ => issues.error("step_invalid", "step_num and step_den go together", &at(if num.is_none() { "step_num" } else { "step_den" })),
    }
    let mut clock = Map::new();
    clock.insert("kind".into(), json!(m.clock.name()));
    clock.insert("kind_source".into(), json!(m.clock_source));
    if let Some(d) = &m.clock_description {
        clock.insert("description".into(), json!(d));
    }
    if let Some((n, d)) = m.step {
        clock.insert("step_num".into(), json!(n));
        clock.insert("step_den".into(), json!(d));
        clock.insert("step_s".into(), json!(super::r9(n as f64 / d as f64)));
    }
    echo.insert("clock".into(), Value::Object(clock));

    // File references (resolved later, against the session directory).
    for key in ["media", "events"] {
        match o.get(key) {
            Some(Value::String(s)) => {
                if key == "media" {
                    m.media = Some(s.clone())
                } else {
                    m.events = Some(s.clone())
                }
            }
            Some(x) => issues.error("path_invalid", format!("{key} is {}, not a relative path", type_name(x)), &at(key)),
            None => {}
        }
    }

    // Sizes.
    if let Some(v) = o.get("viewport") {
        match (v.get("width").and_then(|w| pos_int(w, 65535)), v.get("height").and_then(|h| pos_int(h, 65535))) {
            (Some(w), Some(h)) => {
                m.viewport = Some((w, h));
                echo.insert("viewport".into(), json!({"width": w, "height": h}));
            }
            _ => issues.error("viewport_invalid", "viewport needs integer width and height from 1 to 65535", &at("viewport")),
        }
    }
    if let Some(v) = o.get("logical_viewport") {
        match (v.get("width").and_then(finite), v.get("height").and_then(finite)) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => {
                echo.insert("logical_viewport".into(), json!({"width": w, "height": h}));
            }
            _ => issues.error("viewport_invalid", "logical_viewport needs positive width and height", &at("logical_viewport")),
        }
    }
    if let Some(v) = o.get("frames") {
        match pos_int(v, 1 << 40) {
            Some(n) => {
                m.frames = Some(n);
                echo.insert("frames".into(), json!(n));
            }
            None => issues.error("frames_invalid", "frames (the number of engine frames rendered) must be a positive integer", &at("frames")),
        }
    }

    // Descriptions kept as they are.
    for key in ["sample_phase", "sample", "mapping", "description"] {
        match o.get(key) {
            Some(Value::String(s)) => {
                echo.insert(key.into(), json!(s));
            }
            Some(x) => issues.error("field_invalid", format!("{key} is {}, not a string", type_name(x)), &at(key)),
            None => {}
        }
    }
    if o.contains_key("mapping") {
        issues.warn(
            "mapping_not_applied",
            "`mapping` is kept as a description: this version does not map engine frames to video positions (alignment is a later milestone)",
            &at("mapping"),
        );
    }
    if let Some(v) = o.get("seed") {
        if v.as_i64().is_some() || v.as_u64().is_some() || v.is_string() {
            echo.insert("seed".into(), v.clone());
        } else {
            issues.error("field_invalid", "seed must be an integer or a string", &at("seed"));
        }
    }
    if let Some(v) = o.get("target_rate") {
        match (v.get("num").and_then(|n| pos_int(n, u32::MAX as u64)), v.get("den").and_then(|d| pos_int(d, u32::MAX as u64))) {
            (Some(n), Some(d)) if v.as_object().is_some_and(|x| x.len() == 2) => {
                m.target_rate = Some((n, d));
                echo.insert("target_rate".into(), json!({"num": n, "den": d, "fps": super::r9(n as f64 / d as f64)}));
            }
            _ => issues.error("field_invalid", "target_rate is {\"num\": frames, \"den\": seconds}, positive integers", &at("target_rate")),
        }
    }
    // Free-form metadata, echoed without its labels (removed above).
    if let Some(v) = o.get("build") {
        if v.is_string() || v.is_object() {
            echo.insert("build".into(), v.clone());
        } else {
            issues.error("field_invalid", "build must be a string or an object", &at("build"));
        }
    }
    if let Some(v) = o.get("notes") {
        if v.is_string() || v.is_object() || v.is_array() {
            echo.insert("notes".into(), v.clone());
        } else {
            issues.error("field_invalid", "notes must be a string, an array or an object", &at("notes"));
        }
    }
    coordinates(o.get("coordinates"), &mut echo, issues, file);

    // Animation catalog.
    match o.get("animations") {
        Some(Value::Array(a)) => {
            let mut names: Vec<String> = vec![];
            let mut seen: HashSet<&str> = HashSet::new();
            for (i, x) in a.iter().enumerate() {
                match x.as_str() {
                    Some(s) if !s.is_empty() => {
                        if !seen.insert(s) {
                            issues.error("catalog_duplicate", format!("animation `{}` is listed twice", quote(s)), &at(&format!("animations[{i}]")));
                        } else {
                            names.push(s.to_string());
                        }
                    }
                    _ => issues.error("catalog_invalid", "animation names are non-empty strings", &at(&format!("animations[{i}]"))),
                }
            }
            m.animations = Some(names);
        }
        Some(x) => issues.error("catalog_invalid", format!("animations is {}, not an array of names", type_name(x)), &at("animations")),
        None => {}
    }

    m.inactive_policy = match o.get("inactive_policy") {
        Some(Value::String(s)) if s == "omitted" => InactivePolicy::Omitted,
        Some(Value::String(s)) if s == "sampled" => InactivePolicy::Sampled,
        Some(Value::String(s)) if s == "unknown" => InactivePolicy::Unknown,
        Some(x) => {
            issues.error("inactive_policy_invalid", format!("inactive_policy {} is not omitted, sampled or unknown", describe(x)), &at("inactive_policy"));
            InactivePolicy::Unknown
        }
        None => InactivePolicy::Unknown,
    };
    echo.insert(
        "inactive_policy".into(),
        json!({"policy": m.inactive_policy.name(), "source": if o.contains_key("inactive_policy") { "manifest" } else { "absent" }}),
    );

    anchors(o.get("anchors"), &mut m, &mut echo, issues, file);
    regions(o.get("regions"), &mut m, &mut echo, issues, file);
    telemetry(o.get("telemetry"), &mut m, &mut echo, issues, file);
    capture(o.get("capture"), &mut m, &mut echo, issues, file);
    m.echo = echo;
    m
}

/// Warns about keys of `o` (at `path`) that motion/0.1 does not define.
fn unknown_keys(o: &Map<String, Value>, path: &str, known: &[&str], issues: &mut Issues, file: &str) {
    for k in o.keys() {
        if !known.contains(&k.as_str()) {
            let f = format!("{path}.{}", quote(k));
            issues.warn("unknown_field", format!("{f} is not a motion/0.1 field; it is ignored"), &At::file(file).field(&f));
        }
    }
}

fn coordinates(v: Option<&Value>, echo: &mut Map<String, Value>, issues: &mut Issues, file: &str) {
    let at = |f: &str| At::file(file).field(f);
    match v {
        None => {}
        Some(Value::String(s)) => {
            echo.insert("coordinates".into(), json!({"description": s, "structured": false}));
        }
        Some(Value::Object(c)) => {
            let allowed: [(&str, &[&str]); 4] = [
                ("origin", &["top_left", "bottom_left", "center"]),
                ("units", &["px", "logical_px", "normalized"]),
                ("angle", &["degrees_cw", "degrees_ccw", "radians_cw", "radians_ccw"]),
                ("y", &["down", "up"]),
            ];
            let mut out = Map::new();
            for (k, x) in c {
                let field = format!("coordinates.{}", quote(k));
                match (allowed.iter().find(|a| a.0 == k), x) {
                    (Some((_, values)), Value::String(s)) if values.contains(&s.as_str()) => {
                        out.insert(k.clone(), x.clone());
                    }
                    (Some((_, values)), _) => {
                        issues.error("coordinates_invalid", format!("{field} {} is not one of {}", describe(x), values.join(", ")), &at(&field))
                    }
                    (None, Value::String(_)) if ["pivot", "space", "description"].contains(&k.as_str()) => {
                        out.insert(k.clone(), x.clone());
                    }
                    (None, _) if ["pivot", "space", "description"].contains(&k.as_str()) => {
                        issues.error("coordinates_invalid", format!("{field} is {}, not a string", type_name(x)), &at(&field))
                    }
                    (None, _) => issues.warn("unknown_field", format!("{field} is not a motion/0.1 field; it is ignored"), &at(&field)),
                }
            }
            out.insert("structured".into(), json!(true));
            echo.insert("coordinates".into(), Value::Object(out));
        }
        Some(x) => issues.error("coordinates_invalid", format!("coordinates is {}, not an object or a description", type_name(x)), &at("coordinates")),
    }
}

fn anchors(v: Option<&Value>, m: &mut Manifest, echo: &mut Map<String, Value>, issues: &mut Issues, file: &str) {
    let at = |f: &str| At::file(file).field(f);
    let Some(v) = v else { return };
    let Some(a) = v.as_array() else {
        issues.error("anchor_invalid", format!("anchors is {}, not an array", type_name(v)), &at("anchors"));
        return;
    };
    for (i, x) in a.iter().enumerate() {
        let f = format!("anchors[{i}]");
        let Some(o) = x.as_object() else {
            issues.error("anchor_invalid", format!("{f} is not an object"), &at(&f));
            continue;
        };
        unknown_keys(o, &f, &["engine_s", "engine_f", "media_pts_s", "uncertainty_s", "reference", "description"], issues, file);
        let engine_s = o.get("engine_s").and_then(finite);
        let media = o.get("media_pts_s").and_then(finite);
        let unc = o.get("uncertainty_s");
        let reference = o.get("reference").and_then(Value::as_str).filter(|s| !s.is_empty());
        let engine_f = o.get("engine_f").and_then(Value::as_u64);
        if o.contains_key("engine_f") && engine_f.is_none() {
            issues.error("anchor_invalid", format!("{f}.engine_f must be a non-negative integer"), &at(&format!("{f}.engine_f")));
        }
        if engine_s.is_none() || media.is_none() {
            issues.error("anchor_invalid", format!("{f} needs finite engine_s and media_pts_s (seconds)"), &at(&f));
            continue;
        }
        let u = match unc {
            None | Some(Value::Null) => {
                issues.error(
                    "anchor_uncertainty_missing",
                    format!("{f} has no uncertainty_s: an anchor without an error bound cannot be used"),
                    &at(&format!("{f}.uncertainty_s")),
                );
                continue;
            }
            Some(u) => match finite(u).filter(|u| *u >= 0.0) {
                Some(u) => u,
                None => {
                    issues.error("anchor_invalid", format!("{f}.uncertainty_s must be a non-negative number of seconds"), &at(&format!("{f}.uncertainty_s")));
                    continue;
                }
            },
        };
        let Some(r) = reference else {
            issues.error("anchor_invalid", format!("{f} needs a `reference` saying what was matched (a marker, a flash)"), &at(&format!("{f}.reference")));
            continue;
        };
        m.anchors.push(Anchor { engine_s: engine_s.unwrap(), engine_f, media_pts_s: media.unwrap(), uncertainty_s: u, reference: r.to_string() });
    }
    echo.insert(
        "anchors".into(),
        Value::Array(
            m.anchors
                .iter()
                .map(|a| json!({"engine_s": a.engine_s, "engine_f": a.engine_f, "media_pts_s": a.media_pts_s, "uncertainty_s": a.uncertainty_s, "reference": a.reference}))
                .collect(),
        ),
    );
}

fn bbox(v: &Value) -> Option<[f64; 4]> {
    let a = v.as_array()?;
    if a.len() != 4 {
        return None;
    }
    let b = [finite(&a[0])?, finite(&a[1])?, finite(&a[2])?, finite(&a[3])?];
    (b[2] > 0.0 && b[3] > 0.0).then_some(b)
}

fn regions(v: Option<&Value>, m: &mut Manifest, echo: &mut Map<String, Value>, issues: &mut Issues, file: &str) {
    let at = |f: &str| At::file(file).field(f);
    let Some(v) = v else { return };
    let Some(a) = v.as_array() else {
        issues.error("region_invalid", format!("regions is {}, not an array", type_name(v)), &at("regions"));
        return;
    };
    let mut out = vec![];
    let mut ids: HashSet<String> = HashSet::new();
    for (i, x) in a.iter().enumerate() {
        let f = format!("regions[{i}]");
        let Some(o) = x.as_object() else {
            issues.error("region_invalid", format!("{f} is not an object"), &at(&f));
            continue;
        };
        unknown_keys(o, &f, &["id", "bbox_px", "bbox", "target", "description", "frames"], issues, file);
        let Some(id) = o.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            issues.error("region_invalid", format!("{f} needs a non-empty id"), &at(&format!("{f}.id")));
            continue;
        };
        if !ids.insert(id.to_string()) {
            issues.error("region_duplicate", format!("region `{}` is declared twice", quote(id)), &at(&format!("{f}.id")));
            continue;
        }
        let px = o.get("bbox_px");
        let local = o.get("bbox");
        let (space, b) = match (px, local) {
            (Some(p), None) => ("media_px", bbox(p)),
            (None, Some(l)) => ("coordinates", bbox(l)),
            _ => {
                issues.error(
                    "region_invalid",
                    format!("{f} needs exactly one of bbox_px (media pixels) and bbox (the manifest's coordinates) as [x, y, w, h]"),
                    &at(&f),
                );
                continue;
            }
        };
        let Some(b) = b else {
            issues.error("region_invalid", format!("{f}: a box is [x, y, width, height] with positive width and height"), &at(&f));
            continue;
        };
        let mut r = json!({"id": id, "space": space, "box": b});
        for k in ["target", "description"] {
            if let Some(s) = o.get(k).and_then(Value::as_str) {
                r[k] = json!(s);
            }
        }
        if let Some(fr) = o.get("frames") {
            match fr.as_array().filter(|a| a.len() == 2).and_then(|a| Some((a[0].as_u64()?, a[1].as_u64()?))).filter(|(a, b)| a < b) {
                Some((a, b)) => r["frames"] = json!([a, b]),
                None => issues.error("region_invalid", format!("{f}.frames is [first, end) engine frames with first < end"), &at(&format!("{f}.frames"))),
            }
        }
        m.region_ids.push(id.to_string());
        out.push(r);
    }
    echo.insert("regions".into(), Value::Array(out));
}

/// Telemetry roles that `motion cadence` reads (RM-02): one row per frame the application
/// rendered or presented; one row per frame the recorder captured; the intended motion (1) or
/// hold (0) from that row on.
pub const ROLES: [&str; 3] = ["render_frame", "capture_frame", "intent_motion"];

fn telemetry(v: Option<&Value>, m: &mut Manifest, echo: &mut Map<String, Value>, issues: &mut Issues, file: &str) {
    let at = |f: &str| At::file(file).field(f);
    let Some(v) = v else { return };
    let Some(a) = v.as_array() else {
        issues.error("telemetry_invalid", format!("telemetry is {}, not an array of channels", type_name(v)), &at("telemetry"));
        return;
    };
    let mut out = vec![];
    let mut seen: HashSet<String> = HashSet::new();
    for (i, x) in a.iter().enumerate() {
        let f = format!("telemetry[{i}]");
        let Some(o) = x.as_object() else {
            issues.error("telemetry_invalid", format!("{f} is not an object"), &at(&f));
            continue;
        };
        unknown_keys(o, &f, &["channel", "unit", "source", "description", "role"], issues, file);
        let ch = x.get("channel").and_then(Value::as_str).filter(|s| !s.is_empty());
        let unit = x.get("unit").and_then(Value::as_str).filter(|s| !s.is_empty());
        let source = x.get("source").and_then(Value::as_str);
        let (Some(ch), Some(unit)) = (ch, unit) else {
            issues.error("telemetry_invalid", format!("{f} needs a channel name and a unit"), &at(&f));
            continue;
        };
        if !seen.insert(ch.to_string()) {
            issues.error("telemetry_invalid", format!("channel `{}` is declared twice", quote(ch)), &at(&f));
            continue;
        }
        let role = match x.get("role") {
            None | Some(Value::Null) => None,
            Some(Value::String(r)) => match ROLES.iter().find(|k| **k == r.as_str()) {
                Some(k) => Some(*k),
                None => {
                    issues.error("telemetry_invalid", format!("{f}.role `{}` is not {}", quote(r), ROLES.join(", ")), &at(&format!("{f}.role")));
                    continue;
                }
            },
            Some(v) => {
                issues.error("telemetry_invalid", format!("{f}.role is {}, not a string", type_name(v)), &at(&format!("{f}.role")));
                continue;
            }
        };
        let source = match source {
            Some(s @ ("engine" | "os" | "browser" | "recorder" | "device")) => s,
            Some(s) => {
                issues.error(
                    "telemetry_invalid",
                    format!("{f}.source `{}` is not engine, os, browser, recorder or device", quote(s)),
                    &at(&format!("{f}.source")),
                );
                continue;
            }
            None => "unknown",
        };
        m.channels.push(ch.to_string());
        m.roles.push(role);
        m.sources.push(match source {
            "engine" => "engine",
            "os" => "os",
            "browser" => "browser",
            "recorder" => "recorder",
            "device" => "device",
            _ => "unknown",
        });
        m.units.push(unit.to_string());
        let mut c = json!({"channel": ch, "unit": unit, "source": source});
        if let Some(r) = role {
            c["role"] = json!(r);
        }
        out.push(c);
    }
    echo.insert("telemetry".into(), Value::Array(out));
}

fn capture(v: Option<&Value>, m: &mut Manifest, echo: &mut Map<String, Value>, issues: &mut Issues, file: &str) {
    let at = |f: &str| At::file(file).field(f);
    let fields: [(&str, &[&str]); 4] = [
        (
            "source",
            &["offscreen_render", "engine_recorder", "screen_recorder", "window_capture", "browser_recorder", "device_recorder", "editor_export", "unknown"],
        ),
        ("scope", &["target_only", "window", "display", "unknown"]),
        ("permission", &["granted", "not_required", "denied", "unknown"]),
        ("instrumentation", &["development_build", "none", "unknown"]),
    ];
    let mut out = Map::new();
    for (k, _) in fields {
        out.insert(k.into(), json!("unknown"));
    }
    out.insert("declared".into(), json!(v.is_some()));
    match v {
        None => {}
        Some(Value::Object(o)) => {
            for (k, x) in o {
                let f = format!("capture.{}", quote(k));
                match fields.iter().find(|a| a.0 == k) {
                    Some((_, values)) => match x.as_str() {
                        Some(s) if values.contains(&s) => {
                            out.insert(k.clone(), x.clone());
                        }
                        _ => issues.error("capture_invalid", format!("{f} {} is not one of {}", describe(x), values.join(", ")), &at(&f)),
                    },
                    None if ["target", "recorder", "description"].contains(&k.as_str()) => match x.as_str() {
                        Some(_) => {
                            out.insert(k.clone(), x.clone());
                        }
                        None => issues.error("capture_invalid", format!("{f} is {}, not a string", type_name(x)), &at(&f)),
                    },
                    None => issues.warn("unknown_field", format!("{f} is not a motion/0.1 field; it is ignored"), &at(&f)),
                }
            }
            m.capture_permission = out.get("permission").and_then(Value::as_str).map(str::to_string);
        }
        Some(x) => issues.error("capture_invalid", format!("capture is {}, not an object", type_name(x)), &at("capture")),
    }
    echo.insert("capture".into(), Value::Object(out));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(v: Value) -> (Manifest, Vec<&'static str>, Vec<&'static str>) {
        let mut i = Issues::default();
        let m = parse(&v, "session.json", &mut i);
        (m, i.errors.iter().map(|e| e.code).collect(), i.warnings.iter().map(|e| e.code).collect())
    }

    #[test]
    fn fixed_needs_a_step_and_a_simulation_clock() {
        let (m, e, _) = codes(json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": 60}));
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(m.step, Some((1, 60)));
        let (_, e, _) = codes(json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation"}));
        assert_eq!(e, ["step_missing"]);
        let (_, e, _) = codes(json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "monotonic", "step_num": 1, "step_den": 30}));
        assert_eq!(e, ["clock_mode_conflict"]);
        let (_, e, _) = codes(json!({"schema": "motion/0.1", "mode": "realtime_device", "clock": "monotonic", "step_num": 1, "step_den": 30}));
        assert_eq!(e, ["step_with_live_clock"]);
        let (_, e, _) = codes(json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "step_num": 0, "step_den": 30}));
        assert_eq!(e, ["step_invalid"]);
    }

    #[test]
    fn a_described_clock_is_implied_by_the_mode_and_says_so() {
        let (m, e, w) = codes(json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "engine delta time at 60 Hz", "step_num": 1, "step_den": 60}));
        assert!(e.is_empty());
        assert_eq!((m.clock, m.clock_source), (ClockKind::Simulation, "mode"));
        assert!(w.contains(&"clock_kind_implied"));
        let (m, _, w) = codes(json!({"schema": "motion/0.1", "mode": "realtime_device", "clock": "a phone clock"}));
        assert_eq!(m.clock, ClockKind::Unknown);
        assert!(w.contains(&"clock_kind_unknown"));
    }

    #[test]
    fn labels_are_refused_and_unknown_fields_warned() {
        let (_, e, w) = codes(json!({"schema": "motion/0.1", "mode": "imported", "clock": "monotonic", "labels": "x.json", "colour": 1}));
        assert_eq!(e, ["label_in_runtime_input"]);
        assert_eq!(w, ["unknown_field"]);
    }

    #[test]
    fn anchors_need_an_uncertainty() {
        let (m, e, _) = codes(json!({"schema": "motion/0.1", "mode": "realtime_device", "clock": "monotonic",
            "anchors": [{"engine_s": 1.0, "media_pts_s": 0.5, "uncertainty_s": 0.004, "reference": "flash"}, {"engine_s": 2.0, "media_pts_s": 1.5, "reference": "flash"}]}));
        assert_eq!(e, ["anchor_uncertainty_missing"]);
        assert_eq!(m.anchors.len(), 1);
    }

    #[test]
    fn schema_and_shape() {
        assert_eq!(codes(json!([])).1, ["manifest_not_object"]);
        assert_eq!(codes(json!({"schema": "motion/0.2", "mode": "imported", "clock": "wall"})).1, ["schema_unsupported"]);
        assert_eq!(codes(json!({"mode": "imported", "clock": "wall"})).1, ["schema_missing"]);
        let (_, e, _) = codes(
            json!({"schema": "motion/0.1", "mode": "imported", "clock": "wall", "animations": ["a", "a"], "regions": [{"id": "r", "bbox_px": [0, 0, 0, 4]}]}),
        );
        assert_eq!(e, ["catalog_duplicate", "region_invalid"]);
    }
}
