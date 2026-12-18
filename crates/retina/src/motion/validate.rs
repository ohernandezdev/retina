//! `retina motion validate`: read a session (or a bare video) and report what it establishes.
//!
//! The report keeps three things apart: what the media's timestamps say ([`super::timing`]),
//! what the capture declared ([`super::session`]) and what the trace recorded
//! ([`super::trace`]). It aligns nothing and detects nothing.

use super::paths::{self, Pattern};
use super::session::{self, ClockKind, Manifest, Mode};
use super::{timing, trace, At, Issues, SCHEMA};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// A command line mistake (exit status 2), as opposed to a session that fails validation (3) or
/// a run that could not happen (1).
#[derive(Debug)]
pub struct UsageError(pub String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

pub struct Opts {
    /// A session.json, a directory holding one, or a video on its own.
    pub input: PathBuf,
    /// A video to pair with a manifest that names no media (the originals stay untouched).
    pub media: Option<PathBuf>,
    /// List every frame's timestamps.
    pub timeline: bool,
    /// Read the manifest, the media and the trace from these instead (RM-05: the files a run
    /// holds open, see `motion::pin`). Paths are still resolved, checked and reported from the
    /// session as written; only the bytes come from here.
    pub pinned: Option<Pinned>,
}

/// Where to read a session's files from, when not from their paths: the manifest and the trace
/// as held files, each read from its start by positional reads (never through a shared offset),
/// the media through a path to the held file (its readers use positional reads only).
#[derive(Clone, Debug, Default)]
pub struct Pinned {
    pub manifest: Option<std::sync::Arc<std::fs::File>>,
    pub media: Option<PathBuf>,
    pub trace: Option<std::sync::Arc<std::fs::File>>,
}

/// The name of the manifest in a session directory.
pub const MANIFEST: &str = "session.json";

/// What a session holds once read: the validation report and the parsed pieces (for RM-02).
pub struct Loaded {
    pub report: Value,
    pub valid: bool,
    pub manifest: Manifest,
    /// The video's timestamps, and where the video is.
    pub video: Option<timing::VideoTiming>,
    pub media_path: Option<PathBuf>,
    pub sequence: Option<timing::Sequence>,
    pub trace: Option<trace::Trace>,
    pub bare: bool,
    /// Every file the session reads: the manifest, the trace and the video; an image sequence's
    /// files are its directory and pattern.
    pub manifest_path: Option<PathBuf>,
    pub trace_path: Option<PathBuf>,
    pub sequence_files: Option<(PathBuf, Pattern)>,
}

/// Keeps `v` in `slot` (a path the session reads) and passes `r` on.
fn noted<T, R>(slot: &mut Option<T>, v: T, r: R) -> R {
    *slot = Some(v);
    r
}

/// Validates and returns (report, valid). Fails only when the input cannot be read at all.
pub fn validate(o: &Opts) -> Result<(Value, bool)> {
    let l = load(o, false)?;
    Ok((l.report, l.valid))
}

/// Reads and validates a session; `keep_telemetry` keeps every telemetry row's value.
pub fn load(o: &Opts, keep_telemetry: bool) -> Result<Loaded> {
    load_full(o, keep_telemetry, false)
}

/// [`load`], also keeping the trace's object samples' declared boxes when `keep_boxes` is set
/// (`motion track`); every check, issue and report field is the same.
pub fn load_full(o: &Opts, keep_telemetry: bool, keep_boxes: bool) -> Result<Loaded> {
    let meta = std::fs::metadata(&o.input).with_context(|| format!("cannot read {}", o.input.display()))?;
    let (session_path, bare) = if meta.is_dir() {
        let p = o.input.join(MANIFEST);
        if !p.is_file() {
            return Err(anyhow!("{} has no {MANIFEST}; give the manifest, its directory or a video", o.input.display()));
        }
        (Some(p), false)
    } else if o.input.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
        // Never open a FIFO or a device: reading one could block forever.
        if !meta.is_file() {
            return Err(anyhow!("{} is not a regular file", o.input.display()));
        }
        (Some(o.input.clone()), false)
    } else if meta.is_file() {
        (None, true)
    } else {
        return Err(anyhow!("{} is not a regular file or a directory", o.input.display()));
    };
    if bare && o.media.is_some() {
        return Err(UsageError("--media pairs a video with a session manifest; the input is already a video".into()).into());
    }
    let mut issues = Issues::default();
    let manifest_file = MANIFEST.to_string();
    let (m, base) = match &session_path {
        None => (Manifest::bare(), None),
        Some(p) => {
            let base = p.parent().filter(|b| !b.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or(MANIFEST).to_string();
            let at = At::file(&name);
            let held = o.pinned.as_ref().and_then(|x| x.manifest.clone());
            let len = match &held {
                Some(f) => f.metadata(),
                None => std::fs::metadata(p),
            }
            .with_context(|| format!("cannot read {}", p.display()))?
            .len();
            let read = match held {
                Some(f) => crate::media::read_limited_from(crate::media::ReadAt::new(f), session::MAX_MANIFEST_BYTES),
                None => crate::media::read_limited(p, session::MAX_MANIFEST_BYTES),
            };
            let m = match read {
                _ if len > session::MAX_MANIFEST_BYTES => {
                    issues.error("manifest_too_large", format!("the manifest is larger than {} KiB", session::MAX_MANIFEST_BYTES >> 10), &at);
                    Manifest::bare()
                }
                Err(e) => return Err(anyhow!("cannot read {}: {e}", p.display())),
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(v) => session::parse(&v, &name, &mut issues),
                    Err(e) => {
                        issues.error("manifest_malformed", format!("the manifest is not valid JSON: {e}"), &at.clone().line(e.line() as u64));
                        Manifest::bare()
                    }
                },
            };
            (m, Some(base))
        }
    };
    if o.media.is_some() && m.media.is_some() {
        return Err(UsageError(format!(
            "the manifest already names its media (`{}`); --media only pairs a video with a manifest that names none",
            m.media.as_deref().unwrap_or("")
        ))
        .into());
    }

    // Media timing.
    let mut media_frames: Option<usize> = None;
    let mut media_size: Option<(u32, u32)> = None;
    let mut media_range: Option<(f64, f64)> = None;
    let mut media = Value::Null;
    let at_media = At::file(&manifest_file).field("media");
    let read_video = |path: &Path, issues: &mut Issues, at: &At| -> Option<timing::VideoTiming> {
        match timing::video(path) {
            Ok(v) => Some(v),
            Err(e) => {
                issues.error("media_unreadable", format!("the media cannot be read as a video: {e:#}"), at);
                None
            }
        }
    };
    let (origin, reference): (&str, Option<String>) = if bare {
        ("input", Some(o.input.display().to_string()))
    } else if let Some(p) = &o.media {
        ("cli", Some(p.display().to_string()))
    } else {
        ("manifest", m.media.clone())
    };
    let mut video: Option<timing::VideoTiming> = None;
    let mut media_path: Option<PathBuf> = None;
    let mut sequence: Option<timing::Sequence> = None;
    let mut sequence_files: Option<(PathBuf, Pattern)> = None;
    let mut trace_path: Option<PathBuf> = None;
    let pinned_media = |p: &Path| o.pinned.as_ref().and_then(|x| x.media.clone()).unwrap_or_else(|| p.to_path_buf());
    if bare {
        let p = pinned_media(&o.input);
        video = read_video(&p, &mut issues, &At::default());
        media_path = Some(p);
    } else if let Some(p) = &o.media {
        let md = std::fs::metadata(p).with_context(|| format!("--media {}", p.display()))?;
        if !md.is_file() {
            return Err(UsageError(format!("--media {} is not a regular file", p.display())).into());
        }
        let p = pinned_media(p);
        video = read_video(&p, &mut issues, &At::default().field("--media"));
        media_path = Some(p);
    } else if let (Some(raw), Some(base)) = (&m.media, &base) {
        match Pattern::parse(raw) {
            Err(e) => issues.error(e.code, e.message, &at_media),
            Ok(Some(p)) => match paths::resolve_dir(base, &p.dir) {
                Err(e) => issues.error(e.code, e.message, &at_media),
                Ok(dir) => match noted(&mut sequence_files, (dir.clone(), p.clone()), timing::sequence(&dir, &p)) {
                    Err(e) => issues.error("media_unreadable", format!("the image sequence cannot be listed: {e:#}"), &at_media),
                    Ok(s) => {
                        if s.numbers.is_empty() {
                            issues.error("media_empty", format!("no file matches `{raw}`"), &at_media);
                        }
                        if s.numbers.windows(2).any(|w| w[1] > w[0] + 1) {
                            issues.warn("sequence_numbers_missing", "the image sequence skips frame numbers (dropped outputs are kept as gaps)", &at_media);
                        }
                        if m.step.is_none() {
                            issues.warn(
                                "sequence_without_time_base",
                                "an image sequence has no timestamps of its own and the manifest gives no fixed step",
                                &at_media,
                            );
                        }
                        media_frames = Some(s.numbers.len());
                        media = s.report(m.step, o.timeline);
                        sequence = Some(s);
                    }
                },
            },
            Ok(None) => match paths::resolve_file(base, raw) {
                Err(e) => issues.error(e.code, e.message, &at_media),
                Ok(p) => {
                    let p = pinned_media(&p);
                    video = read_video(&p, &mut issues, &at_media);
                    media_path = Some(p);
                }
            },
        }
    }
    if let Some(v) = &video {
        media_frames = Some(v.frames.len());
        media_size = Some((v.width, v.height));
        media_range = v.frames.first().zip(v.frames.last()).map(|(a, b)| (a.pts_s, b.pts_s + v.secs(b.dur)));
        media = v.report(o.timeline);
    }
    if let Value::Object(mm) = &mut media {
        mm.insert("origin".into(), json!(origin));
        mm.insert("reference".into(), json!(reference));
    }
    let has_media = !media.is_null() || m.media.is_some() || o.media.is_some() || bare;
    if !bare && m.media.is_none() && o.media.is_none() {
        issues.warn(
            "media_absent",
            "the session names no media: pair a video with --media, or add a relative `media` path",
            &At::file(&manifest_file).field("media"),
        );
    }
    if m.capture_permission.as_deref() == Some("denied") && has_media {
        issues.error(
            "capture_permission_denied",
            "capture.permission is denied but the session has media: a denied capture must not be used",
            &At::file(&manifest_file).field("capture.permission"),
        );
    }

    // Trace.
    let mut tr: Option<trace::Trace> = None;
    if let (Some(raw), Some(base)) = (&m.events, &base) {
        let at = At::file(&manifest_file).field("events");
        match paths::resolve_file(base, raw) {
            Err(e) => issues.error(e.code, e.message, &at),
            Ok(p) => {
                let opened: std::io::Result<Box<dyn std::io::Read>> = match o.pinned.as_ref().and_then(|x| x.trace.clone()) {
                    Some(f) => Ok(Box::new(crate::media::ReadAt::new(f))),
                    None => std::fs::File::open(&p).map(|f| Box::new(f) as Box<dyn std::io::Read>),
                };
                match noted(&mut trace_path, p.clone(), opened) {
                    Err(e) => issues.error("path_unreadable", format!("`{raw}` cannot be opened: {e}"), &at),
                    Ok(f) => tr = Some(trace::read_full(std::io::BufReader::new(f), &m, raw, &mut issues, keep_telemetry, keep_boxes)),
                }
            }
        }
    }
    let trace_report = tr.as_ref().map(|t| trace::report(t, &m));
    let complete = trace_report.as_ref().is_some_and(|r| r["complete"] == json!(true));

    // Checks that set the facts side by side without aligning them.
    let mut checks = Map::new();
    if let (Some(n), Some(k)) = (m.frames, media_frames) {
        if n != k as u64 {
            issues.warn(
                "frame_count_differs",
                format!("the manifest declares {n} engine frames and the media has {k}: frames are not mapped one to one"),
                &At::file(&manifest_file).field("frames"),
            );
        }
        checks.insert(
            "engine_frames_vs_media_frames".into(),
            json!({"declared_engine_frames": n, "media_frames": k, "equal": n == k as u64,
                   "note": "a count comparison only: engine frame ids are not mapped to video positions in this version"}),
        );
    }
    if let (Some(vp), Some(sz)) = (m.viewport, media_size) {
        checks.insert("viewport_vs_media_size".into(), json!({"viewport": [vp.0, vp.1], "media": [sz.0, sz.1], "equal": vp == (sz.0 as u64, sz.1 as u64)}));
    }
    if let (Some(sz), Some(Value::Array(regions))) = (media_size, m.echo.get("regions")) {
        for r in regions {
            if r["space"] == "media_px" {
                let b: Vec<f64> = r["box"].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
                if b.len() == 4 && (b[0] < 0.0 || b[1] < 0.0 || b[0] + b[2] > sz.0 as f64 || b[1] + b[3] > sz.1 as f64) {
                    issues.warn(
                        "region_outside_media",
                        format!("region `{}` reaches outside the {}x{} media", super::quote(r["id"].as_str().unwrap_or("")), sz.0, sz.1),
                        &At::file(&manifest_file).field("regions"),
                    );
                }
            }
        }
    }
    let anchors = m.anchors.len();
    if let Some((a, b)) = media_range {
        for (i, an) in m.anchors.iter().enumerate() {
            if an.media_pts_s < a - an.uncertainty_s || an.media_pts_s > b + an.uncertainty_s {
                issues.warn(
                    "anchor_outside_media",
                    format!("anchors[{i}] is at {} s, outside the media's {:.6}..{:.6} s", an.media_pts_s, a, b),
                    &At::file(&manifest_file).field(&format!("anchors[{i}]")),
                );
            }
        }
    }
    if matches!(m.mode, Mode::RealtimeDevice | Mode::Imported) && anchors == 0 && tr.is_some() && has_media {
        issues.warn(
            "anchors_absent",
            "no anchors: engine times cannot be placed on the media timeline (the offset and drift are unknown)",
            &At::file(&manifest_file).field("anchors"),
        );
    }
    let alignment = json!({
        "status": "not_performed",
        "anchors": anchors,
        "anchors_allow": match (m.mode, anchors) {
            (Mode::Bare, _) => "nothing: there is no engine clock",
            (_, 0) if m.clock == ClockKind::Simulation => "nothing measured: a fixed step declares engine time, it does not place it on the media",
            (_, 0) => "nothing: the offset and the drift are unknown",
            (_, 1) => "an offset estimate only (one anchor cannot show drift)",
            _ => "an offset and, with enough spread, a drift estimate (later milestone)",
        },
    });
    let telemetry: Value = match &tr {
        Some(t) => Value::Object(
            m.channels
                .iter()
                .map(|c| {
                    let (vals, nulls) = t.telemetry.get(c).copied().unwrap_or((0, 0));
                    (c.clone(), json!({"values": vals, "missing": nulls, "status": if vals + nulls == 0 { "declared_no_rows" } else { "recorded" }}))
                })
                .collect(),
        ),
        None => json!({}),
    };
    // Coverage, never-triggered animations and inactivity are inferred only from a complete
    // trace of a valid session: an error anywhere (a rejected row, a bad manifest) withholds them.
    let valid = !issues.has_errors();
    let basis: trace::Basis = match (complete, valid) {
        (true, true) => Ok(()),
        (false, _) => Err("the trace is incomplete: an animation may have run, or an object been active, where the trace has no usable rows"),
        (true, false) => Err("the session is invalid: nothing is inferred from a trace that failed validation"),
    };
    let claims = json!({
        "interactive_performance": match m.mode {
            Mode::FixedOffscreen => "not_supported: a fixed-step offscreen capture shows authored motion; it cannot show runtime stalls, frame pacing or device performance",
            Mode::RealtimeDevice => "not_measured: this version reads timing; it does not measure performance",
            _ => "unknown",
        },
        "causality": "not_established: this version reads timing and declarations; it does not attribute visible changes to inputs, the application or the recorder",
        "event_coverage": match (&tr, basis) {
            (None, _) => "unknown: no event trace",
            (Some(_), Ok(())) => "complete trace",
            (Some(_), Err(_)) if !complete => "unknown: the trace is incomplete",
            (Some(_), Err(_)) => "unknown: the session is invalid",
        },
    });

    let mut declared = m.echo.clone();
    declared.remove("clock");
    let report = json!({
        "retina_motion": SCHEMA,
        "preview": "development preview of Retina Motion RM-01; not part of a release",
        "command": "motion validate",
        "valid": valid,
        "input": {
            "kind": if bare { "bare_video" } else { "session" },
            "session": session_path.as_ref().map(|p| p.display().to_string()),
        },
        "mode": m.mode.name(),
        "clock": m.echo.get("clock").cloned().unwrap_or_else(|| json!({"kind": m.clock.name(), "kind_source": m.clock_source})),
        "declared": declared,
        "media": media,
        "trace": trace_report.unwrap_or(Value::Null),
        "animations": trace::animations(tr.as_ref(), &m, basis),
        "inputs": tr.as_ref().map(trace::inputs),
        "inputs_count": tr.as_ref().map(|t| json!({"total": t.gestures.len(), "listed": t.gestures.len().min(trace::MAX_LISTED)})),
        "objects": tr.as_ref().map(|t| trace::objects(t, &m, basis)),
        "telemetry": telemetry,
        "alignment": alignment,
        "checks": checks,
        "claims": claims,
        "errors": issues.errors,
        "warnings": issues.warnings,
        "issue_counts": {"errors": issues.error_count, "warnings": issues.warning_count, "not_listed": issues.dropped.iter().map(|(k, v)| (k.to_string(), json!({"errors": v.0, "warnings": v.1}))).collect::<Map<_, _>>()},
    });
    Ok(Loaded { report, valid, manifest: m, video, media_path, sequence, trace: tr, bare, manifest_path: session_path, trace_path, sequence_files })
}

/// A short plain-text summary of a report.
pub fn text(r: &Value) -> String {
    let mut s = String::new();
    let valid = r["valid"] == json!(true);
    s.push_str(&format!(
        "{} ({}, {} clock{})\n",
        if valid { "session valid" } else { "session INVALID" },
        r["mode"].as_str().unwrap_or("?"),
        r["clock"]["kind"].as_str().unwrap_or("?"),
        r["clock"]["step_s"].as_f64().map(|x| format!(", step {x} s")).unwrap_or_default()
    ));
    let md = &r["media"];
    if md.is_null() {
        s.push_str("  media: none\n");
    } else {
        s.push_str(&format!(
            "  media: {} {} frames, time base {}, first {} s, last {} s{}\n",
            md["kind"].as_str().unwrap_or("?"),
            md["frames"],
            md["time_base"].as_str().unwrap_or("none"),
            md["first_pts_s"],
            md["last_pts_s"],
            match md["intervals"]["constant"].as_bool() {
                Some(true) => ", constant spacing",
                Some(false) => ", variable spacing",
                None => "",
            }
        ));
    }
    let t = &r["trace"];
    if t.is_null() {
        s.push_str("  trace: none (event coverage unknown)\n");
    } else {
        s.push_str(&format!(
            "  trace: {} rows, engine frames {}..{}, {}\n",
            t["rows"],
            t["engine_frames"]["first"],
            t["engine_frames"]["last"],
            if t["complete"] == json!(true) {
                "complete".to_string()
            } else {
                format!(
                    "incomplete: {}",
                    t["incomplete_because"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")).unwrap_or_default()
                )
            }
        ));
    }
    let a = &r["animations"];
    if let Some(runs) = a["runs"].as_array() {
        if !runs.is_empty() {
            const SHOWN: usize = 20;
            s.push_str(&format!("  animation runs: {}\n", a["runs_total"].as_u64().unwrap_or(runs.len() as u64)));
            for x in runs.iter().take(SHOWN) {
                let o = x["overlapped"]["count"].as_u64().unwrap_or(0);
                s.push_str(&format!(
                    "    {} run {}: {}{}\n",
                    x["id"].as_str().unwrap_or("?"),
                    x["run"],
                    x["status"].as_str().unwrap_or("?"),
                    if o > 0 { format!(" (started while {o} other run(s) of it were open)") } else { String::new() }
                ));
            }
            let total = a["runs_total"].as_u64().unwrap_or(runs.len() as u64);
            if total > SHOWN as u64 {
                s.push_str(&format!("    ... {} more (see --json)\n", total - SHOWN as u64));
            }
        }
    }
    s.push_str(&format!(
        "  coverage: {}{}{}\n",
        a["coverage"].as_str().unwrap_or("unknown"),
        match a["never_triggered"].as_array() {
            Some(n) if !n.is_empty() => format!(", never triggered: {}", n.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),
            Some(_) => ", every declared animation was observed".to_string(),
            None => String::new(),
        },
        a["coverage_unknown_because"].as_str().map(|w| format!(" ({w})")).unwrap_or_default()
    ));
    if let Some(why) = r["objects"]["silence_unknown_because"].as_str() {
        s.push_str(&format!("  object silence: unknown ({why})\n"));
    } else if let Some(m) = r["objects"]["silence_means"].as_str() {
        s.push_str(&format!("  object silence: {m}\n"));
    }
    for e in r["errors"].as_array().into_iter().flatten() {
        s.push_str(&format!("  error {}: {}\n", e["code"].as_str().unwrap_or(""), e["message"].as_str().unwrap_or("")));
    }
    for w in r["warnings"].as_array().into_iter().flatten() {
        s.push_str(&format!("  warning {}: {}\n", w["code"].as_str().unwrap_or(""), w["message"].as_str().unwrap_or("")));
    }
    s
}
