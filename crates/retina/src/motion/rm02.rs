//! Synthetic labelled controls for RM-02 (`retina gen --scenario motion-rm02 --seed 1`): small
//! videos, manifests and traces generated from code, one per timing cause and evidence case.
//! Nothing is recorded. The expected answers go to `labels/labels.json`, which no session
//! references and no command reads; tests and the evaluation compare against it.
//!
//! Live sessions run an engine clock that starts at 100 s; the media starts at 0. Unless a case
//! says otherwise, two anchors (first and last frame, ±2 ms) align them, the application renders
//! one frame per 1/30 s (render_frame rows) and the recorder captures each (capture_frame rows).

use crate::gen::repeats as vp9;
use crate::media::encode::{EncodeOpts, H264Writer};
use crate::media::mux;
use crate::util::{Pcg64, Rgb};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::path::Path;

pub const SCENARIO: &str = "motion-rm02";
const W: usize = 64;
const H: usize = 48;
const FPS: f64 = 30.0;
const E0: f64 = 100.0;

fn fill(img: &mut Rgb, x0: i64, y0: i64, w: i64, h: i64, c: [u8; 3]) {
    for y in y0.max(0)..(y0 + h).min(img.h as i64) {
        for x in x0.max(0)..(x0 + w).min(img.w as i64) {
            let i = (y as usize * img.w + x as usize) * 3;
            img.data[i..i + 3].copy_from_slice(&c);
        }
    }
}

/// Picture `k`: a bar that moves 2 pixels per picture, with a second bar for variety.
fn draw(k: u32, img: &mut Rgb) {
    fill(img, 0, 0, W as i64, H as i64, [50, 56, 64]);
    fill(img, (k as i64 * 2) % 56, 0, 8, H as i64, [235, 235, 235]);
    fill(img, 0, (k as i64) % 40, W as i64, 4, [200, 90, 60]);
}

/// An H.264 MP4: picture `content[i]` for frame `i`; `durs` (ticks of `timescale`) sets the
/// spacing (default: 1/30 s at 90 kHz).
fn mp4(path: &Path, content: &[u32], durs: Option<(&[u32], u32)>) -> Result<()> {
    let mut enc = H264Writer::new(W, H, FPS, &EncodeOpts { qp: 18, keyint: 600, screen: false, bt709: false })?;
    let mut img = Rgb::new(W, H);
    for &k in content {
        draw(k, &mut img);
        enc.push_rgb(&img)?;
    }
    let mut t = enc.into_track()?;
    match durs {
        Some((d, ts)) => {
            t.timescale = ts;
            for (s, &x) in t.samples.iter_mut().zip(d) {
                s.duration = x;
            }
        }
        None => {
            t.timescale = 90_000;
            for s in t.samples.iter_mut() {
                s.duration = 3000;
            }
        }
    }
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    mux::write(path, &[t], &[]).with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

/// Lossless VP9 in WebM (1 ms ticks): picture `content[i]` at frame `i`, block times `ms`
/// (default: 1/30 s apart). Decoded samples equal the drawn ones, so copies are exact.
fn webm(path: &Path, content: &[u32], ms: Option<&[i64]>) -> Result<()> {
    webm_dd(path, content, ms, None)
}

/// `webm` with a Matroska DefaultDuration (nanoseconds) in the track header.
fn webm_dd(path: &Path, content: &[u32], ms: Option<&[i64]>, default_ns: Option<u64>) -> Result<()> {
    let mut img = Rgb::new(W, H);
    let pics: Vec<_> = content
        .iter()
        .map(|&k| {
            draw(k, &mut img);
            crate::media::frame::from_rgb(&img)
        })
        .collect();
    let def: Vec<i64> = (0..content.len()).map(|i| (i as f64 * 1000.0 / FPS).round() as i64).collect();
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    vp9::write_webm_at(path, &pics, ms.unwrap_or(&def), FPS as u32, None, default_ns)
}

fn ts(x: f64) -> String {
    let s = format!("{x:.9}");
    let s = s.trim_end_matches('0');
    s.strip_suffix('.').map(|p| format!("{p}.0")).unwrap_or_else(|| s.to_string())
}

#[derive(Default)]
struct Rows(Vec<(f64, u64, String)>);

impl Rows {
    /// A row at engine time `t` (live) or frame `f` (fixed); rows are sorted by time when written.
    fn at(&mut self, t: f64, rest: String) {
        let n = self.0.len() as u64;
        self.0.push((t, n, rest));
    }
    fn render(&mut self, t: f64) {
        self.at(t, "\"ev\":\"telemetry\",\"channel\":\"render\",\"value\":null".into());
    }
    fn capture(&mut self, t: f64) {
        self.at(t, "\"ev\":\"telemetry\",\"channel\":\"capture\",\"value\":null".into());
    }
    fn intent(&mut self, t: f64, motion: bool) {
        self.at(t, format!("\"ev\":\"telemetry\",\"channel\":\"intent\",\"value\":{}", motion as u8));
    }
    fn text(mut self, fixed_step: Option<f64>) -> String {
        self.0.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let mut s = String::new();
        for (t, _, rest) in self.0 {
            match fixed_step {
                Some(st) => {
                    let _ = writeln!(s, "{{\"f\":{},{rest}}}", (t / st).round() as u64);
                }
                None => {
                    let _ = writeln!(s, "{{\"t\":{},{rest}}}", ts(t));
                }
            }
        }
        s
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

fn channels(roles: bool) -> Value {
    let role = |r: &str| if roles { json!(r) } else { Value::Null };
    let mut v = json!([
        {"channel": "render", "unit": "frame", "source": "engine", "role": role("render_frame")},
        {"channel": "capture", "unit": "frame", "source": "recorder", "role": role("capture_frame")},
        {"channel": "intent", "unit": "flag", "source": "engine", "role": role("intent_motion")},
    ]);
    if !roles {
        for c in v.as_array_mut().unwrap() {
            c.as_object_mut().unwrap().remove("role");
        }
    }
    v
}

fn live(dir: &Path, anchors: Value, roles: bool, rows: Rows, extra: Value) -> Result<()> {
    let mut m = json!({
        "schema": "motion/0.1",
        "mode": "realtime_device",
        "clock": {"kind": "monotonic", "description": "synthetic engine seconds"},
        "media": "clip.webm",
        "events": "events.jsonl",
        "viewport": {"width": W, "height": H},
        "anchors": anchors,
        "telemetry": channels(roles),
        "capture": {"source": "device_recorder", "scope": "target_only", "permission": "granted", "instrumentation": "development_build"},
        "build": "rm02-synthetic",
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        m[k] = v.clone();
    }
    write(&dir.join("session.json"), (serde_json::to_string_pretty(&m)? + "\n").as_bytes())?;
    write(&dir.join("events.jsonl"), rows.text(None).as_bytes())
}

/// Anchors at the media times given, engine = E0 + media, ±2 ms.
fn anchors_at(media: &[f64]) -> Value {
    Value::Array(media.iter().map(|&m| json!({"engine_s": E0 + m, "media_pts_s": m, "uncertainty_s": 0.002, "reference": "frame flash"})).collect())
}

/// The usual telemetry for frames `0..n` at 1/30 s: render rows unless `no_render(k)`, capture
/// rows unless `no_capture(k)`, intent motion from the start.
fn usual(n: u32, no_render: impl Fn(u32) -> bool, no_capture: impl Fn(u32) -> bool) -> Rows {
    let mut r = Rows::default();
    r.intent(E0 - 0.5, true);
    for k in 0..n {
        let t = E0 + k as f64 / FPS;
        if !no_render(k) {
            r.render(t);
        }
        if !no_capture(k) {
            r.capture(t + 0.004);
        }
    }
    r
}

fn held(lo: u32, hi: u32) -> impl Fn(u32) -> u32 {
    move |k| if (lo..hi).contains(&k) { lo - 1 } else { k }
}

/// A render-timing session for the overhead comparison: `n` frames at 60 Hz, frame work `work`
/// ms plus deterministic jitter; `recorded` adds media and capture rows.
fn overhead_session(dir: &Path, n: u32, work: f64, seed: u64, recorded: bool, build: &str, target: Option<u32>) -> Result<()> {
    let hz = target.unwrap_or(60) as f64;
    let mut rng = Pcg64::new(seed, 7);
    let mut r = Rows::default();
    let mut t = E0;
    for k in 0..n {
        let w = work + (rng.f64() - 0.5) * 0.8;
        // A frame that overruns 16.7 ms waits for the next vsync.
        let iv = if w > 1000.0 / hz { 2.0 / hz } else { 1.0 / hz };
        r.at(t, format!("\"ev\":\"telemetry\",\"channel\":\"render\",\"value\":{}", ts(w)));
        if recorded {
            r.capture(t + 0.004);
        }
        t += iv;
        let _ = k;
    }
    let mut m = json!({
        "schema": "motion/0.1",
        "mode": "realtime_device",
        "clock": "monotonic",
        "events": "events.jsonl",
        "viewport": {"width": W, "height": H},
        "telemetry": [
            {"channel": "render", "unit": "ms", "source": "engine", "role": "render_frame", "description": "frame work"},
            {"channel": "capture", "unit": "frame", "source": "recorder", "role": "capture_frame"},
        ],
        "capture": {"source": if recorded { "device_recorder" } else { "unknown" }, "scope": "target_only", "permission": "not_required", "instrumentation": "development_build"},
        "build": build,
    });
    if let Some(t) = target {
        m["target_rate"] = json!({"num": t, "den": 1});
    }
    if recorded {
        m["media"] = json!("clip.mp4");
        let content: Vec<u32> = (0..n.min(60)).collect();
        mp4(&dir.join("clip.mp4"), &content, None)?;
    }
    write(&dir.join("session.json"), (serde_json::to_string_pretty(&m)? + "\n").as_bytes())?;
    write(&dir.join("events.jsonl"), r.text(None).as_bytes())
}

/// Writes every case under `root` and the labels to `root/labels/labels.json`.
pub fn write_set(root: &Path) -> Result<Value> {
    std::fs::create_dir_all(root.join("labels"))?;
    let n = 90u32;
    let last = (n - 1) as f64 / FPS;
    let ends = anchors_at(&[0.0, last]);
    let mut cases: Vec<Value> = vec![];
    let hold = |s: u32, e: u32, cause: &str| json!({"observation": "hold", "frames": [s, e], "cause": cause});

    // An intended hold: intent says hold over frames 29..60.
    let d = root.join("hold-intended");
    webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
    let mut r = usual(n, |_| false, |_| false);
    r.intent(E0 + 29.0 / FPS - 0.05, false);
    r.intent(E0 + 60.0 / FPS + 0.05, true);
    live(&d, ends.clone(), true, r, json!({}))?;
    cases.push(json!({"case": "hold-intended", "input": "hold-intended", "attribution": [hold(30, 60, "intentional_hold")], "alignment": "aligned"}));

    // An application stall: motion intended, no render rows while the picture holds.
    let d = root.join("app-stall");
    webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
    live(&d, ends.clone(), true, usual(n, |k| (30..60).contains(&k), |_| false), json!({}))?;
    cases.push(json!({"case": "app-stall", "input": "app-stall", "attribution": [hold(30, 60, "app_stall")], "alignment": "aligned"}));

    // A recorder that repeated its last frame: render continues, capture rows stop.
    let d = root.join("recorder-dup");
    webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
    live(&d, ends.clone(), true, usual(n, |_| false, |k| (30..60).contains(&k)), json!({}))?;
    cases.push(json!({"case": "recorder-dup", "input": "recorder-dup", "attribution": [hold(30, 60, "recorder_gap")], "alignment": "aligned"}));

    // A recorder gap: the media has no frames for engine frames 40..50.
    let d = root.join("recorder-gap");
    let content: Vec<u32> = (0..n).filter(|k| !(40..50).contains(k)).collect();
    let ms: Vec<i64> = content.iter().map(|&k| (k as f64 * 1000.0 / FPS).round() as i64).collect();
    webm(&d.join("clip.webm"), &content, Some(&ms))?;
    live(&d, ends.clone(), true, usual(n, |_| false, |k| (40..50).contains(&k)), json!({}))?;
    cases.push(json!({"case": "recorder-gap", "input": "recorder-gap", "gaps_total": 1, "missing_frames": [10, 10],
        "attribution": [{"observation": "timing_gap", "frames": [39, 40], "cause": "recorder_gap"}], "alignment": "aligned"}));

    // The same pictures alone: a video says nothing about cause.
    let d = root.join("pixels-only");
    webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
    cases.push(json!({"case": "pixels-only", "input": "pixels-only/clip.webm", "attribution": [hold(30, 60, "unknown")], "alignment": "unknown"}));

    // Underspecified: telemetry without roles, an incomplete trace without runs.
    let d = root.join("underspecified");
    webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
    live(&d, ends.clone(), false, usual(n, |k| (30..60).contains(&k), |_| false), json!({}))?;
    cases.push(json!({"case": "underspecified", "input": "underspecified", "attribution": [hold(30, 60, "unknown")], "alignment": "aligned"}));

    // Ambiguous telemetry: render and capture both continue while the picture repeats.
    let d = root.join("ambiguous-telemetry");
    webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
    live(&d, ends.clone(), true, usual(n, |_| false, |_| false), json!({}))?;
    cases.push(json!({"case": "ambiguous-telemetry", "input": "ambiguous-telemetry", "attribution": [hold(30, 60, "unknown")], "alignment": "aligned"}));

    // The stall on a fixed simulation step: never a realtime stall.
    let d = root.join("fixed-stall");
    webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
    {
        let step = 1.0 / FPS;
        let mut r = Rows::default();
        r.intent(0.0, true);
        for k in 0..n {
            if !(30..60).contains(&k) {
                r.render(k as f64 * step);
            }
            r.capture(k as f64 * step);
        }
        let m = json!({
            "schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": 30, "frames": n,
            "media": "clip.webm", "events": "events.jsonl", "telemetry": channels(true),
            "anchors": [{"engine_s": 0.0, "media_pts_s": 0.0, "uncertainty_s": 0.002, "reference": "frame 0"},
                        {"engine_s": last, "media_pts_s": last, "uncertainty_s": 0.002, "reference": "last frame"}],
            "capture": {"source": "offscreen_render", "scope": "target_only", "permission": "not_required"},
        });
        write(&d.join("session.json"), (serde_json::to_string_pretty(&m)? + "\n").as_bytes())?;
        write(&d.join("events.jsonl"), r.text(Some(step)).as_bytes())?;
    }
    cases.push(json!({"case": "fixed-stall", "input": "fixed-stall", "attribution": [hold(30, 60, "unknown")], "alignment": "aligned",
        "interactive_performance": "not_supported"}));

    // The real-time stall again with one anchor: an offset, never a drift; nothing attributed.
    let d = root.join("one-anchor");
    webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
    live(&d, anchors_at(&[0.0]), true, usual(n, |k| (30..60).contains(&k), |_| false), json!({}))?;
    cases.push(json!({"case": "one-anchor", "input": "one-anchor", "attribution": [hold(30, 60, "unknown")], "alignment": "offset_only", "offset_s": -100.0}));

    // Drift: 10 s, media runs 0.5 % fast, five anchors ±1 ms.
    let d = root.join("drift");
    let n10 = 300u32;
    webm(&d.join("clip.webm"), &(0..n10).collect::<Vec<_>>(), None)?;
    let rate = 1.005;
    let an: Vec<Value> = (0..5)
        .map(|i| {
            let e = 2.0 * i as f64;
            json!({"engine_s": E0 + e, "media_pts_s": 0.25 + e * rate, "uncertainty_s": 0.001, "reference": "marker"})
        })
        .collect();
    live(&d, Value::Array(an), true, usual(n10, |_| false, |_| false), json!({}))?;
    cases.push(json!({"case": "drift", "input": "drift", "alignment": "aligned", "drift_status": "detected", "drift_ppm": 5000.0, "loss_of_sync": "detected"}));

    // Offset without drift: two anchors 2.9 s apart, media 0.25 s ahead.
    let d = root.join("offset");
    webm(&d.join("clip.webm"), &(0..n).collect::<Vec<_>>(), None)?;
    let an = json!([{"engine_s": E0, "media_pts_s": 0.25, "uncertainty_s": 0.002, "reference": "flash"},
                    {"engine_s": E0 + 2.7, "media_pts_s": 2.95, "uncertainty_s": 0.002, "reference": "flash"}]);
    live(&d, an, true, usual(n, |_| false, |_| false), json!({}))?;
    cases.push(json!({"case": "offset", "input": "offset", "alignment": "aligned", "drift_status": "not_detected", "offset_s": -99.75, "loss_of_sync": "none_detected"}));

    // Contradictory anchors: one of four is 0.2 s off; then a reset; then duplicates that disagree.
    for (name, an, status) in [
        ("anchors-outlier", json!([[0.0, 0.0], [1.0, 1.0], [2.0, 2.2], [2.9, 2.9]]), "aligned"),
        ("anchors-reset", json!([[0.0, 2.0], [2.0, 0.5]]), "contradictory"),
        ("anchors-duplicate", json!([[1.0, 1.0], [1.0, 1.3], [2.5, 2.5]]), "contradictory"),
    ] {
        let d = root.join(name);
        webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
        let an: Vec<Value> = an
            .as_array()
            .unwrap()
            .iter()
            .map(|p| json!({"engine_s": E0 + p[0].as_f64().unwrap(), "media_pts_s": p[1], "uncertainty_s": 0.002, "reference": "marker"}))
            .collect();
        live(&d, Value::Array(an), true, usual(n, |k| (30..60).contains(&k), |_| false), json!({}))?;
        let mut c = json!({"case": name, "input": name, "alignment": status, "loss_of_sync": "detected"});
        if name == "anchors-outlier" {
            c["anchors_rejected"] = json!([2]);
            c["attribution"] = json!([hold(30, 60, "app_stall")]);
        } else {
            c["attribution"] = json!([hold(30, 60, "unknown")]);
        }
        cases.push(c);
    }

    // Two anchors 10 ms apart with ±5 ms: the drift is poorly constrained, the event has no core.
    let d = root.join("anchors-close");
    webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
    let an = json!([{"engine_s": E0, "media_pts_s": 0.0, "uncertainty_s": 0.005, "reference": "a"}, {"engine_s": E0 + 0.01, "media_pts_s": 0.01, "uncertainty_s": 0.005, "reference": "b"}]);
    live(&d, an, true, usual(n, |k| (30..60).contains(&k), |_| false), json!({}))?;
    cases.push(json!({"case": "anchors-close", "input": "anchors-close", "alignment": "aligned", "drift_status": "poorly_constrained", "attribution": [hold(30, 60, "unknown")]}));

    // Anchors only before a recorder gap; a stall after it: the alignment is not extrapolated
    // across the gap, so the stall is not attributed.
    let d = root.join("anchors-before-gap");
    let ks: Vec<u32> = (0..n).filter(|k| !(40..50).contains(k)).collect();
    let content: Vec<u32> = ks.iter().map(|&k| if (61..75).contains(&k) { 60 } else { k }).collect();
    let ms: Vec<i64> = ks.iter().map(|&k| (k as f64 * 1000.0 / FPS).round() as i64).collect();
    webm(&d.join("clip.webm"), &content, Some(&ms))?;
    live(&d, anchors_at(&[0.0, 30.0 / FPS]), true, usual(n, |k| (61..75).contains(&k), |k| (40..50).contains(&k)), json!({}))?;
    let p61 = ks.iter().position(|&k| k == 61).unwrap();
    cases.push(json!({"case": "anchors-before-gap", "input": "anchors-before-gap", "alignment": "aligned",
        "attribution": [{"observation": "hold", "frames": [p61, p61 + 14], "cause": "unknown"}, {"observation": "timing_gap", "frames": [39, 40], "cause": "unknown"}]}));

    // Coarse ticks, 30 per second. One interval of 2 ticks among 1-tick ones: a constant rate
    // just below 30 fps also explains it, so no frame is counted missing from the timestamps.
    let d = root.join("coarse-ticks-drop");
    let content: Vec<u32> = (0..60).collect();
    let durs: Vec<u32> = (0..60).map(|k| if k == 29 { 2 } else { 1 }).collect();
    mp4(&d.join("clip.mp4"), &content, Some((&durs, 30)))?;
    cases.push(json!({"case": "coarse-ticks-drop", "input": "coarse-ticks-drop/clip.mp4", "gaps_total": 0, "possible_total": 0, "ambiguous_total": 1,
        "constant_rate": "consistent", "within_one_tick": true}));
    // The same media with render rows at 30 Hz and a missing capture: then it is a recorder gap.
    let d2 = root.join("coarse-ticks-drop-telemetry");
    std::fs::create_dir_all(&d2)?;
    std::fs::copy(d.join("clip.mp4"), d2.join("clip.mp4"))?;
    live(&d2, anchors_at(&[0.0, 60.0 / FPS]), true, usual(61, |_| false, |k| k == 30), json!({"media": "clip.mp4"}))?;
    cases.push(json!({"case": "coarse-ticks-drop-telemetry", "input": "coarse-ticks-drop-telemetry", "gaps_total": 1, "missing_frames": [1, 1],
        "attribution": [{"observation": "timing_gap", "frames": [29, 30], "cause": "recorder_gap"}], "alignment": "aligned"}));
    // 24 fps written at 30 ticks per second: 1, 1, 2, 1 ... ordinary quantized constant rate.
    let d = root.join("coarse-ticks-24");
    let pts: Vec<u32> = (0..73).map(|k| (k as f64 * 1.25).round() as u32).collect();
    let durs: Vec<u32> = pts.windows(2).map(|w| w[1] - w[0]).collect();
    mp4(&d.join("clip.mp4"), &(0..72).collect::<Vec<_>>(), Some((&durs, 30)))?;
    cases.push(json!({"case": "coarse-ticks-24", "input": "coarse-ticks-24/clip.mp4", "gaps_total": 0, "possible_total": 0, "constant_rate": "consistent", "admits_fps": 24.0}));

    // True variable spacing in WebM (1 ms ticks): no constant rate, no expected period.
    let d = root.join("true-vfr");
    std::fs::create_dir_all(&d)?;
    let ms: Vec<i64> = vec![0, 17, 33, 67, 100, 117, 217, 233, 250, 283, 383, 400];
    let pics: Vec<_> = (0..ms.len()).map(|i| vp9::bar(i, 64, 48)).collect();
    vp9::write_webm_at(&d.join("clip.webm"), &pics, &ms, 30, None, None)?;
    cases.push(json!({"case": "true-vfr", "input": "true-vfr/clip.webm", "constant_rate": "inconsistent", "expected": null, "gaps_total": 0}));
    // 30 fps WebM with DefaultDuration, exact and rounded to the millisecond tick.
    for (name, dd) in [("mkv-default-duration", 33_333_333u64), ("mkv-default-duration-rounded", 33_000_000)] {
        let d = root.join(name);
        std::fs::create_dir_all(&d)?;
        let pics: Vec<_> = (0..60).map(|i| vp9::bar(i, 64, 48)).collect();
        vp9::write_webm(&d.join("clip.webm"), &pics, 30, None, Some(dd))?;
        cases.push(json!({"case": name, "input": format!("{name}/clip.webm"), "expected": "matroska_default_duration", "gaps_total": 0, "possible_total": 0}));
    }

    // A long hold (5 s, intended) and a long gap (3 s, recorder).
    let d = root.join("long-hold");
    let nl = 240u32;
    webm(&d.join("clip.webm"), &(0..nl).map(held(40, 190)).collect::<Vec<_>>(), None)?;
    let mut r = usual(nl, |_| false, |_| false);
    r.intent(E0 + 39.0 / FPS - 0.05, false);
    r.intent(E0 + 190.0 / FPS + 0.05, true);
    live(&d, anchors_at(&[0.0, (nl - 1) as f64 / FPS]), true, r, json!({}))?;
    cases.push(json!({"case": "long-hold", "input": "long-hold", "attribution": [hold(40, 190, "intentional_hold")], "pauses_total": 1}));
    let d = root.join("long-gap");
    let content: Vec<u32> = (0..nl).filter(|k| !(60..150).contains(k)).collect();
    let ms: Vec<i64> = content.iter().map(|&k| (k as f64 * 1000.0 / FPS).round() as i64).collect();
    webm(&d.join("clip.webm"), &content, Some(&ms))?;
    live(&d, anchors_at(&[0.0, (nl - 1) as f64 / FPS]), true, usual(nl, |_| false, |k| (60..150).contains(&k)), json!({}))?;
    cases.push(json!({"case": "long-gap", "input": "long-gap", "gaps_total": 1, "missing_frames": [90, 90],
        "attribution": [{"observation": "timing_gap", "frames": [59, 60], "cause": "recorder_gap"}]}));

    // ---- controls added after the review of 1dfc6a7 ----

    // B3: a recorder gap during an intended hold is still a recorder gap (an intended hold
    // explains repeated pictures, not missing timestamps); and its twin without capture rows.
    for (name, capture_rows) in [("gap-during-hold", true), ("gap-during-hold-no-capture", false)] {
        let d = root.join(name);
        let content: Vec<u32> = (0..n).filter(|k| !(40..50).contains(k)).collect();
        let ms: Vec<i64> = content.iter().map(|&k| (k as f64 * 1000.0 / FPS).round() as i64).collect();
        webm(&d.join("clip.webm"), &content, Some(&ms))?;
        let mut r = usual(n, |_| false, |k| !capture_rows || (40..50).contains(&k));
        r.intent(E0 + 35.0 / FPS, false);
        r.intent(E0 + 55.0 / FPS, true);
        live(&d, ends.clone(), true, r, json!({}))?;
        cases.push(json!({"case": name, "input": name, "gaps_total": 1, "missing_frames": [10, 10],
            "attribution": [{"observation": "timing_gap", "frames": [39, 40], "cause": "recorder_gap"}]}));
    }

    // B4: an application rendering faster than the recording (a recorder that keeps one frame in
    // k). Clean media has no gap; a real dropped media frame is exactly one gap of one frame.
    let rated = |name: &str, render_hz: f64, media_fps: f64, frames: u32, capture_rows: bool, drop: Option<u32>| -> Result<()> {
        let d = root.join(name);
        let ks: Vec<u32> = (0..frames).filter(|k| Some(*k) != drop).collect();
        let ms: Vec<i64> = ks.iter().map(|&k| (k as f64 * 1000.0 / media_fps).round() as i64).collect();
        webm(&d.join("clip.webm"), &ks, Some(&ms))?;
        let last = (frames - 1) as f64 / media_fps;
        let mut r = Rows::default();
        r.intent(E0, true);
        let renders = (last * render_hz).round() as u32 + 1;
        for j in 0..renders {
            r.render(E0 + j as f64 / render_hz);
        }
        if capture_rows {
            for k in 0..frames {
                if Some(k) != drop {
                    r.capture(E0 + k as f64 / media_fps + 0.002);
                }
            }
        }
        live(&d, anchors_at(&[0.0, last]), true, r, json!({}))
    };
    for (name, rh, mf, cap) in [
        ("render60-media30", 60.0, 30.0, true),
        ("render60-media30-no-capture", 60.0, 30.0, false),
        ("render120-media30-no-capture", 120.0, 30.0, false),
        ("render144-media48-no-capture", 144.0, 48.0, false),
        ("render60-media24-no-capture", 60.0, 24.0, false),
    ] {
        rated(name, rh, mf, 90, cap, None)?;
        cases.push(json!({"case": name, "input": name, "gaps_total": 0, "possible_total": 0, "no_events": true, "covered_min": 0.99,
            "render_media_multiple": if (mf * (rh / mf).round() - rh).abs() < 1e-9 { json!((rh / mf).round() as u64) } else { Value::Null }}));
    }
    for (name, cap) in [("render60-media30-drop", true), ("render60-media30-drop-no-capture", false)] {
        rated(name, 60.0, 30.0, 90, cap, Some(45))?;
        cases.push(json!({"case": name, "input": name, "gaps_total": 1, "missing_frames": [1, 1],
            "attribution": [{"observation": "timing_gap", "frames": [44, 45], "cause": "recorder_gap"}]}));
    }

    // R2: variable spacing with anchors and no expected period: the missing time and the
    // covered fraction are unknown, not zero.
    let d = root.join("vfr-anchored");
    let ms: Vec<i64> = vec![0, 17, 33, 67, 100, 117, 217, 233, 250, 283, 383, 400];
    let pics: Vec<_> = (0..ms.len()).map(|i| vp9::bar(i, 64, 48)).collect();
    std::fs::create_dir_all(&d)?;
    vp9::write_webm_at(&d.join("clip.webm"), &pics, &ms, 30, None, None)?;
    let mut r = Rows::default();
    for t in [0.0, 0.2, 0.4] {
        r.intent(E0 + t, true);
    }
    let an = json!([{"engine_s": E0, "media_pts_s": 0.0, "uncertainty_s": 0.002, "reference": "a"}, {"engine_s": E0 + 0.4, "media_pts_s": 0.4, "uncertainty_s": 0.002, "reference": "b"}]);
    let m = json!({
        "schema": "motion/0.1", "mode": "realtime_device", "clock": "monotonic", "media": "clip.webm", "events": "events.jsonl",
        "anchors": an, "telemetry": [{"channel": "intent", "unit": "flag", "source": "engine", "role": "intent_motion"}],
    });
    write(&d.join("session.json"), (serde_json::to_string_pretty(&m)? + "\n").as_bytes())?;
    write(&d.join("events.jsonl"), r.text(None).as_bytes())?;
    cases.push(json!({"case": "vfr-anchored", "input": "vfr-anchored", "alignment": "aligned", "expected": null, "missing_unknown": true}));

    // R4: render rows missing for only half of a hold: not a stall of the whole hold.
    for (name, lo, hi) in [("stall-first-half", 30u32, 45u32), ("stall-second-half", 45, 60)] {
        let d = root.join(name);
        webm(&d.join("clip.webm"), &(0..n).map(held(30, 60)).collect::<Vec<_>>(), None)?;
        live(&d, ends.clone(), true, usual(n, |k| (lo..hi).contains(&k), |_| false), json!({}))?;
        cases.push(json!({"case": name, "input": name, "attribution": [hold(30, 60, "unknown")]}));
    }

    // B2: three anchors at one engine time; the precise one decides the offset.
    let d = root.join("anchors-same-moment");
    webm(&d.join("clip.webm"), &(0..n).collect::<Vec<_>>(), None)?;
    let an = json!([
        {"engine_s": 101.0, "media_pts_s": 1.0, "uncertainty_s": 0.001, "reference": "a"},
        {"engine_s": 101.0, "media_pts_s": 1.04, "uncertainty_s": 0.05, "reference": "b"},
        {"engine_s": 101.0, "media_pts_s": 1.04, "uncertainty_s": 0.05, "reference": "c"},
    ]);
    live(&d, an, true, usual(n, |_| false, |_| false), json!({}))?;
    cases.push(json!({"case": "anchors-same-moment", "input": "anchors-same-moment", "alignment": "offset_only", "offset_s": -100.0,
        "offset_within": [-100.0015, -99.9985], "anchors_used": [0, 1, 2]}));

    // ---- controls added after the review of 8e6dfe6 ----

    // F4: variable spacing in a WebM whose DefaultDuration says 60 fps. The muxer's nominal rate
    // is not evidence of missing frames: the intervals of 2 and 6 nominal periods (33, 34, 100,
    // 33, 100 ms) are listed as ambiguous only; nothing is missing, uncovered or blamed.
    let d = root.join("vfr-default-duration");
    let ms: Vec<i64> = vec![0, 17, 33, 67, 100, 117, 217, 233, 250, 283, 383, 400];
    webm_dd(&d.join("clip.webm"), &(0..ms.len() as u32).collect::<Vec<_>>(), Some(&ms), Some(16_666_667))?;
    let mut r = Rows::default();
    for t in [0.0, 0.2, 0.4] {
        r.intent(E0 + t, true);
    }
    let an = json!([{"engine_s": E0, "media_pts_s": 0.0, "uncertainty_s": 0.002, "reference": "a"}, {"engine_s": E0 + 0.4, "media_pts_s": 0.4, "uncertainty_s": 0.002, "reference": "b"}]);
    let m = json!({
        "schema": "motion/0.1", "mode": "realtime_device", "clock": "monotonic", "media": "clip.webm", "events": "events.jsonl",
        "anchors": an, "telemetry": [{"channel": "intent", "unit": "flag", "source": "engine", "role": "intent_motion"}],
    });
    write(&d.join("session.json"), (serde_json::to_string_pretty(&m)? + "\n").as_bytes())?;
    write(&d.join("events.jsonl"), r.text(None).as_bytes())?;
    cases.push(json!({"case": "vfr-default-duration", "input": "vfr-default-duration", "alignment": "aligned", "constant_rate": "inconsistent",
        "expected": null, "gaps_total": 0, "possible_total": 0, "ambiguous_total": 5, "missing_unknown": true, "no_events": true}));
    // A 30 fps WebM with DefaultDuration and one dropped frame (45): the container alone gives a
    // conditional count; capture rows that stop at the drop make it one missing frame.
    let d = root.join("drop-default-duration");
    let ks: Vec<u32> = (0..90).filter(|&k| k != 45).collect();
    let ms: Vec<i64> = ks.iter().map(|&k| (k as f64 * 1000.0 / FPS).round() as i64).collect();
    webm_dd(&d.join("clip.webm"), &ks, Some(&ms), Some(33_333_333))?;
    cases.push(json!({"case": "drop-default-duration", "input": "drop-default-duration/clip.webm", "constant_rate": "inconsistent",
        "expected": null, "gaps_total": 0, "possible_total": 0, "ambiguous_total": 1, "no_events": true}));
    let d2 = root.join("drop-default-duration-capture");
    std::fs::create_dir_all(&d2)?;
    std::fs::copy(d.join("clip.webm"), d2.join("clip.webm"))?;
    live(&d2, anchors_at(&[0.0, 89.0 / FPS]), true, usual(90, |_| false, |k| k == 45), json!({}))?;
    cases.push(json!({"case": "drop-default-duration-capture", "input": "drop-default-duration-capture", "alignment": "aligned",
        "expected": "capture_telemetry", "gaps_total": 1, "missing_frames": [1, 1],
        "attribution": [{"observation": "timing_gap", "frames": [44, 45], "cause": "recorder_gap"}]}));

    // Matched runs without and with recording (frame work 4 ms, and 6 ms while recording), a
    // mismatched build, and too few rows.
    // Every run declares its target frame rate (60 fps), except one; one aims at 30 fps.
    for (name, work, seed, rec, build, rows, target) in [
        ("overhead-without", 4.0, 1, false, "rm02-synthetic", 240u32, Some(60)),
        ("overhead-with", 6.0, 2, true, "rm02-synthetic", 240, Some(60)),
        ("overhead-other-build", 6.0, 3, true, "another-build", 240, Some(60)),
        ("overhead-few", 6.0, 4, true, "rm02-synthetic", 5, Some(60)),
        ("overhead-target-30", 6.0, 5, true, "rm02-synthetic", 120, Some(30)),
        ("overhead-no-target", 6.0, 6, true, "rm02-synthetic", 240, None),
    ] {
        overhead_session(&root.join(name), rows, work, seed, rec, build, target)?;
    }
    let overhead = json!([
        {"without": ["overhead-without"], "with": ["overhead-with"], "status": "measured", "frame_work_ms": [1.6, 2.4]},
        {"without": ["overhead-without"], "with": ["overhead-other-build"], "status": "mismatch"},
        {"without": ["overhead-without"], "with": ["overhead-few"], "status": "insufficient_evidence"},
        {"without": ["overhead-without"], "with": ["overhead-target-30"], "status": "mismatch"},
        {"without": ["overhead-without"], "with": ["overhead-no-target"], "status": "insufficient_evidence"},
    ]);
    let labels = json!({
        "set": SCENARIO,
        "note": "expected answers for `retina motion cadence` (cases) and `retina motion overhead` (overhead); no session references this file",
        "cases": cases,
        "overhead": overhead,
    });
    write(&root.join("labels/labels.json"), (serde_json::to_string_pretty(&labels)? + "\n").as_bytes())?;
    Ok(labels)
}
