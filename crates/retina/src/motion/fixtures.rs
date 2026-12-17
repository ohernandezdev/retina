//! Synthetic motion/0.1 sessions for tests and the RM-01 baseline: small videos, manifests and
//! traces generated from code, nothing recorded. The same build writes the same bytes every time.
//!
//! The evaluation labels (expected time ranges, statuses, error codes) go to `labels.json` in
//! its own directory, beside the sessions: no session references it, and the validator never
//! reads it.

use crate::media::encode::{EncodeOpts, H264Writer};
use crate::media::mux;
use crate::util::Rgb;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::path::Path;

/// The scenario name of `retina gen`.
pub const SCENARIO: &str = "motion-rm01";
const W: usize = 64;
const H: usize = 48;

fn fill(img: &mut Rgb, x0: i64, y0: i64, w: i64, h: i64, c: [u8; 3]) {
    for y in y0.max(0)..(y0 + h).min(img.h as i64) {
        for x in x0.max(0)..(x0 + w).min(img.w as i64) {
            let i = (y as usize * img.w + x as usize) * 3;
            img.data[i..i + 3].copy_from_slice(&c);
        }
    }
}

/// Encodes `n` pictures. `durations` (90 kHz ticks) makes the spacing variable; `delay_s` starts
/// the presentation later with an empty edit.
fn video(path: &Path, n: u32, fps: u32, durations: Option<&[u32]>, delay_s: f64, mut draw: impl FnMut(u32, &mut Rgb)) -> Result<()> {
    let mut enc = H264Writer::new(W, H, fps as f64, &EncodeOpts { qp: 18, keyint: fps, screen: false, bt709: false })?;
    let mut img = Rgb::new(W, H);
    for f in 0..n {
        draw(f, &mut img);
        enc.push_rgb(&img)?;
    }
    let mut t = enc.into_track()?;
    if let Some(d) = durations {
        t.timescale = 90_000;
        for (s, &d) in t.samples.iter_mut().zip(d) {
            s.duration = d;
        }
    }
    if delay_s > 0.0 {
        let total: u64 = t.samples.iter().map(|s| s.duration as u64).sum();
        t.edits = vec![(mux::ticks(delay_s), -1), (mux::ticks(total as f64 / t.timescale as f64), 0)];
    }
    mux::write(path, &[t], &[]).with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

/// Seconds as written in a trace: 9 decimals, trailing zeros trimmed.
fn ts(x: f64) -> String {
    let s = format!("{x:.9}");
    let s = s.trim_end_matches('0');
    s.strip_suffix('.').map(|p| format!("{p}.0")).unwrap_or_else(|| s.to_string())
}

/// A trace being written: rows in engine order.
#[derive(Default)]
struct Rows(String);

impl Rows {
    fn row(&mut self, f: Option<u64>, t: Option<f64>, rest: &str) {
        let mut parts = vec![];
        if let Some(f) = f {
            parts.push(format!("\"f\":{f}"));
        }
        if let Some(t) = t {
            parts.push(format!("\"t\":{}", ts(t)));
        }
        if !rest.is_empty() {
            parts.push(rest.to_string());
        }
        let _ = writeln!(self.0, "{{{}}}", parts.join(","));
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

fn manifest(dir: &Path, v: &Value) -> Result<()> {
    write(&dir.join("session.json"), (serde_json::to_string_pretty(v)? + "\n").as_bytes())
}

/// The card's top edge (logical units, 32x24 viewport) at frame `f` of the fixed scenes:
/// `opens` and `closes` are (first frame, frames) of each movement.
fn card_y(f: u32, opens: &[(u32, u32)], closes: &[(u32, u32)], cut: Option<(u32, f64)>) -> f64 {
    const DOWN: f64 = 24.0;
    const UP: f64 = 8.0;
    let mut y = DOWN;
    let mut moves: Vec<(u32, u32, f64)> = opens.iter().map(|&(a, n)| (a, n, UP)).chain(closes.iter().map(|&(a, n)| (a, n, DOWN))).collect();
    moves.sort_by_key(|m| m.0);
    for (a, n, to) in moves {
        if f < a {
            break;
        }
        let from = match cut {
            Some((c, at)) if c == a => at,
            _ => y,
        };
        let k = ((f - a) as f64 / n as f64).min(1.0);
        y = from + (to - from) * k;
    }
    y
}

fn draw_card(img: &mut Rgb, y: f64, badge: bool) {
    fill(img, 0, 0, W as i64, H as i64, [40, 44, 52]);
    fill(img, 8, (y * 2.0).round() as i64, 48, 30, [222, 226, 232]);
    if badge {
        fill(img, 50, 4, 8, 8, [230, 90, 60]);
    }
}

/// The clean and interrupted fixed-step scenes share this layout. Returns the trace.
fn fixed_scene(dir: &Path, interrupt: bool) -> Result<String> {
    let n = 30u32;
    let step = 1.0 / 30.0;
    let (opens, closes, cut) = if interrupt {
        // Open for 4 frames of 9, then close from where the card was.
        let y = card_y(10, &[(4, 9)], &[], None);
        (vec![(4u32, 9u32)], vec![(10u32, 6u32)], Some((10u32, y)))
    } else {
        (vec![(4, 9)], vec![(20, 6)], None)
    };
    let badge = |f: u32| (8..=15).contains(&f);
    video(&dir.join("clip.mp4"), n, 30, None, 0.0, |f, img| draw_card(img, card_y(f, &opens, &closes, cut), badge(f)))?;
    let mut r = Rows::default();
    for f in 0..n {
        let (fu, t) = (Some(f as u64), Some(f as f64 * step));
        if f == 0 {
            r.row(fu, t, "\"ev\":\"marker\",\"name\":\"run_start\"");
        }
        if !interrupt {
            match f {
                2 => r.row(fu, t, "\"ev\":\"down\",\"x\":16,\"y\":20,\"target\":\"button.open\""),
                3 => {
                    r.row(fu, t, "\"ev\":\"tap\",\"x\":16,\"y\":20");
                    r.row(fu, t, "\"ev\":\"consume\",\"target\":\"card\"");
                }
                17 => r.row(fu, t, "\"ev\":\"down\",\"x\":16,\"y\":6,\"target\":\"button.close\""),
                19 => {
                    r.row(fu, t, "\"ev\":\"tap\",\"x\":16,\"y\":6");
                    r.row(fu, t, "\"ev\":\"consume\",\"target\":\"card\"");
                }
                _ => {}
            }
            match f {
                4 => r.row(fu, t, "\"ev\":\"anim_start\",\"id\":\"card.open\",\"run\":1,\"target\":\"card\",\"dur\":0.3,\"ease\":\"linear\""),
                13 => r.row(fu, t, "\"ev\":\"anim_end\",\"id\":\"card.open\",\"run\":1,\"target\":\"card\",\"interrupted\":false"),
                20 => r.row(fu, t, "\"ev\":\"anim_start\",\"id\":\"card.close\",\"run\":\"close-1\",\"target\":\"card\",\"dur\":0.2,\"ease\":\"linear\""),
                26 => r.row(fu, t, "\"ev\":\"anim_end\",\"id\":\"card.close\",\"run\":\"close-1\",\"target\":\"card\",\"interrupted\":false"),
                _ => {}
            }
        } else {
            match f {
                2 => r.row(fu, t, "\"ev\":\"down\",\"x\":16,\"y\":20,\"target\":\"button.open\""),
                3 => {
                    r.row(fu, t, "\"ev\":\"tap\",\"x\":16,\"y\":20");
                    r.row(fu, t, "\"ev\":\"consume\",\"target\":\"card\"");
                }
                7 => r.row(fu, t, "\"ev\":\"down\",\"x\":16,\"y\":6,\"target\":\"button.close\""),
                9 => {
                    r.row(fu, t, "\"ev\":\"tap\",\"x\":16,\"y\":6");
                    r.row(fu, t, "\"ev\":\"consume\",\"target\":\"card\"");
                }
                _ => {}
            }
            match f {
                4 => r.row(fu, t, "\"ev\":\"anim_start\",\"id\":\"card.open\",\"run\":1,\"target\":\"card\",\"dur\":0.3,\"ease\":\"linear\""),
                10 => {
                    // The end of the interrupted run comes before the start of the next one.
                    r.row(fu, t, "\"ev\":\"anim_end\",\"id\":\"card.open\",\"run\":1,\"target\":\"card\",\"interrupted\":true");
                    r.row(
                        fu,
                        t,
                        "\"ev\":\"anim_start\",\"id\":\"card.close\",\"run\":2,\"target\":\"card\",\"dur\":0.2,\"ease\":\"linear\",\"interrupted\":false",
                    );
                }
                16 => r.row(fu, t, "\"ev\":\"anim_end\",\"id\":\"card.close\",\"run\":2,\"target\":\"card\",\"interrupted\":false"),
                _ => {}
            }
        }
        if f == 10 {
            r.row(fu, t, "\"ev\":\"telemetry\",\"channel\":\"frame_cpu_ms\",\"value\":null");
        } else {
            r.row(fu, t, &format!("\"ev\":\"telemetry\",\"channel\":\"frame_cpu_ms\",\"value\":{}", 2 + (f % 3)));
        }
        let y = card_y(f, &opens, &closes, cut);
        r.row(
            fu,
            t,
            &format!(
                "\"ev\":\"obj\",\"obj\":\"card\",\"x\":4,\"y\":{},\"sx\":1,\"sy\":1,\"rot\":0,\"a\":1,\"vis\":true,\"bbox_px\":[8,{},48,30]",
                ts(y),
                (y * 2.0).round()
            ),
        );
        if badge(f) {
            r.row(fu, t, "\"ev\":\"obj\",\"obj\":\"badge\",\"x\":25,\"y\":2,\"sx\":1,\"sy\":1,\"rot\":0,\"a\":1,\"vis\":true");
        }
    }
    manifest(
        dir,
        &json!({
            "schema": "motion/0.1",
            "mode": "fixed_offscreen",
            "media": "clip.mp4",
            "events": "events.jsonl",
            "clock": {"kind": "simulation", "description": "synthetic fixed step, one engine frame per video frame"},
            "step_num": 1,
            "step_den": 30,
            "frames": n,
            "viewport": {"width": W, "height": H},
            "logical_viewport": {"width": 32, "height": 24},
            "coordinates": {"origin": "top_left", "units": "logical_px", "pivot": "top_left", "angle": "degrees_cw", "y": "down"},
            "sample_phase": "after_animation_before_render",
            "sample": "one row per object per frame, after the animation step and before the picture is drawn",
            "animations": ["card.open", "card.close", "toast.show"],
            "inactive_policy": "omitted",
            "seed": 1,
            "build": {"name": "synthetic-rm01", "instrumentation": "fixture generator"},
            "regions": [{"id": "card", "bbox_px": [8, 16, 48, 32], "target": "card"}, {"id": "badge", "bbox": [25, 2, 4, 4], "target": "badge"}],
            "telemetry": [{"channel": "frame_cpu_ms", "unit": "ms", "source": "engine"}],
            "capture": {"source": "offscreen_render", "scope": "target_only", "permission": "not_required", "instrumentation": "development_build"},
        }),
    )?;
    write(&dir.join("events.jsonl"), r.0.as_bytes())?;
    Ok(r.0)
}

fn repeat_overlap(dir: &Path) -> Result<()> {
    let n = 30u32;
    let step = 1.0 / 30.0;
    let active = |f: u32| (2..12).contains(&f) || (6..16).contains(&f) || (18..22).contains(&f) || f >= 26;
    video(&dir.join("clip.mp4"), n, 30, None, 0.0, |f, img| {
        fill(img, 0, 0, W as i64, H as i64, [30, 30, 36]);
        if active(f) {
            fill(img, 4, 36, 56, 8, [250, 210, 80]);
        }
    })?;
    let mut r = Rows::default();
    for f in 0..n {
        let (fu, t) = (Some(f as u64), Some(f as f64 * step));
        match f {
            0 => r.row(fu, t, "\"ev\":\"anim_end\",\"id\":\"toast.show\",\"run\":9,\"interrupted\":false"),
            2 => r.row(fu, t, "\"ev\":\"anim_start\",\"id\":\"toast.show\",\"run\":\"t1\",\"dur\":0.333333333"),
            6 => r.row(fu, t, "\"ev\":\"anim_start\",\"id\":\"toast.show\",\"run\":\"t2\",\"dur\":0.333333333"),
            12 => r.row(fu, t, "\"ev\":\"anim_end\",\"id\":\"toast.show\",\"run\":\"t1\",\"interrupted\":false"),
            16 => r.row(fu, t, "\"ev\":\"anim_end\",\"id\":\"toast.show\",\"run\":\"t2\",\"interrupted\":false"),
            18 => r.row(fu, t, "\"ev\":\"anim_start\",\"id\":\"toast.show\",\"run\":3,\"dur\":0.133333333"),
            22 => r.row(fu, t, "\"ev\":\"anim_end\",\"id\":\"toast.show\",\"run\":3,\"interrupted\":false"),
            26 => r.row(fu, t, "\"ev\":\"anim_start\",\"id\":\"toast.show\",\"run\":4,\"dur\":0.4"),
            _ => {}
        }
        r.row(
            fu,
            t,
            &format!(
                "\"ev\":\"obj\",\"obj\":\"toast\",\"x\":2,\"y\":18,\"sx\":1,\"sy\":1,\"rot\":0,\"a\":{},\"vis\":{}",
                if active(f) { 1 } else { 0 },
                active(f)
            ),
        );
    }
    manifest(
        dir,
        &json!({
            "schema": "motion/0.1", "mode": "fixed_offscreen", "media": "clip.mp4", "events": "events.jsonl",
            "clock": "simulation", "step_num": 1, "step_den": 30, "frames": n,
            "coordinates": "logical units of a 32x24 viewport, origin top left",
            "inactive_policy": "sampled",
        }),
    )?;
    write(&dir.join("events.jsonl"), r.0.as_bytes())
}

/// Presentation spacing of the variable-rate video, 90 kHz ticks: 60 Hz with a doubled frame,
/// a 100 ms hole and a 30 Hz stretch.
pub const VFR_TICKS: [u32; 24] =
    [1500, 1500, 1500, 3000, 1500, 1500, 1500, 9000, 1500, 1500, 3000, 3000, 3000, 1500, 1500, 1500, 1500, 1500, 1500, 1500, 1500, 1500, 1500, 1500];
/// Where the variable-rate video's presentation starts, seconds.
pub const VFR_DELAY_S: f64 = 0.25;
/// Engine clock at the video's first presented frame (engine and media differ by this offset).
pub const VFR_ENGINE_AT_FIRST: f64 = 1234.5;

fn vfr_offset(dir: &Path) -> Result<()> {
    let n = VFR_TICKS.len() as u32;
    video(&dir.join("clip.mp4"), n, 60, Some(&VFR_TICKS), VFR_DELAY_S, |f, img| {
        fill(img, 0, 0, W as i64, H as i64, [20, 24, 30]);
        if f == 0 {
            fill(img, 0, 0, W as i64, H as i64, [255, 255, 255]);
        }
        fill(img, (f as i64 * 2) % 56, 20, 8, 8, [90, 200, 120]);
    })?;
    // Engine frames run at 60 Hz from id 5000; the recorder kept 24 pictures of them.
    let mut r = Rows::default();
    let e0 = VFR_ENGINE_AT_FIRST;
    for k in 0..36u64 {
        let f = Some(5000 + k);
        let t = Some(e0 + k as f64 / 60.0);
        match k {
            2 => r.row(f, t, "\"ev\":\"tap\",\"x\":10,\"y\":12,\"target\":\"menu.button\""),
            3 => r.row(f, t, "\"ev\":\"anim_start\",\"id\":\"menu.slide\",\"run\":1,\"target\":\"menu\",\"dur\":0.3,\"ease\":\"out_cubic\""),
            21 => r.row(f, t, "\"ev\":\"anim_end\",\"id\":\"menu.slide\",\"run\":1,\"target\":\"menu\",\"interrupted\":false"),
            _ => {}
        }
        let v = if k == 12 { "null".to_string() } else { format!("{}", 16 + (k % 2)) };
        r.row(f, t, &format!("\"ev\":\"telemetry\",\"channel\":\"present_ms\",\"value\":{v}"));
        r.row(f, t, &format!("\"ev\":\"obj\",\"obj\":\"menu\",\"x\":{},\"y\":10,\"vis\":true", (k.min(21) as f64 * 0.5).round()));
    }
    manifest(
        dir,
        &json!({
            "schema": "motion/0.1", "mode": "realtime_device", "media": "clip.mp4", "events": "events.jsonl",
            "clock": {"kind": "monotonic", "description": "synthetic engine seconds since an arbitrary start"},
            "viewport": {"width": W, "height": H},
            "coordinates": {"origin": "top_left", "units": "logical_px"},
            "animations": ["menu.slide"],
            "anchors": [{"engine_s": e0, "engine_f": 5000, "media_pts_s": VFR_DELAY_S, "uncertainty_s": 0.0085, "reference": "white first picture"}],
            "telemetry": [{"channel": "present_ms", "unit": "ms", "source": "os"}],
            "capture": {"source": "screen_recorder", "scope": "window", "permission": "granted", "target": "synthetic window"},
        }),
    )?;
    write(&dir.join("events.jsonl"), r.0.as_bytes())
}

fn no_anchors(dir: &Path) -> Result<()> {
    video(&dir.join("clip.mp4"), 20, 30, None, 0.0, |f, img| {
        fill(img, 0, 0, W as i64, H as i64, [50, 40, 60]);
        fill(img, 10, 40 - f as i64 * 2, 44, 6, [200, 200, 240]);
    })?;
    let mut r = Rows::default();
    r.row(None, Some(10.1), "\"ev\":\"down\",\"x\":20,\"y\":20");
    r.row(None, Some(10.15), "\"ev\":\"up\",\"x\":20,\"y\":12");
    r.row(None, Some(10.2), "\"ev\":\"anim_start\",\"id\":\"list.scroll\",\"run\":\"s1\",\"dur\":0.3");
    r.row(None, Some(10.5), "\"ev\":\"anim_end\",\"id\":\"list.scroll\",\"run\":\"s1\",\"interrupted\":false");
    manifest(
        dir,
        &json!({"schema": "motion/0.1", "mode": "realtime_device", "media": "clip.mp4", "events": "events.jsonl", "clock": "monotonic",
                "capture": {"source": "device_recorder", "scope": "display", "permission": "granted"}}),
    )?;
    write(&dir.join("events.jsonl"), r.0.as_bytes())
}

fn gaps(dir: &Path) -> Result<()> {
    // Twelve rendered frames; output 6 was dropped (its number stays missing).
    for f in 0..12u32 {
        if f == 6 {
            continue;
        }
        let mut img = Rgb::new(16, 16);
        fill(&mut img, 0, 0, 16, 16, [10, 10, 10]);
        fill(&mut img, f as i64, 6, 4, 4, [240, 240, 240]);
        let p = dir.join("frames").join(format!("{f:04}.png"));
        std::fs::create_dir_all(p.parent().unwrap())?;
        img.write_png(&p)?;
    }
    let mut r = Rows::default();
    let step = 1.0 / 24.0;
    for f in 0..12u64 {
        let (fu, t) = (Some(f), Some(f as f64 * step));
        if f == 4 {
            r.row(fu, None, "\"ev\":\"gap\",\"frames\":2,\"reason\":\"trace writer paused\"");
        }
        if f == 4 || f == 5 || f == 9 {
            continue;
        }
        match f {
            1 => r.row(fu, t, "\"ev\":\"anim_start\",\"id\":\"dot.move\",\"run\":1,\"dur\":0.375"),
            10 => r.row(fu, t, "\"ev\":\"anim_end\",\"id\":\"dot.move\",\"run\":1,\"interrupted\":false"),
            _ => {}
        }
        r.row(fu, t, &format!("\"obj\":\"dot\",\"x\":{f},\"y\":6,\"vis\":true"));
    }
    manifest(
        dir,
        &json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "media": "frames/%04d.png", "events": "events.jsonl",
                "clock": "simulation", "step_num": 1, "step_den": 24, "frames": 12,
                "animations": ["dot.move", "dot.fade"], "inactive_policy": "omitted"}),
    )?;
    write(&dir.join("events.jsonl"), r.0.as_bytes())
}

/// One invalid session per fault: (name, manifest, events, expected error code).
fn invalid(root: &Path, clip: &Path) -> Result<Vec<(String, &'static str)>> {
    let base = |extra: Value| {
        let mut v = json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": 30, "events": "events.jsonl"});
        for (k, x) in extra.as_object().unwrap() {
            if x.is_null() {
                v.as_object_mut().unwrap().remove(k);
            } else {
                v[k] = x.clone();
            }
        }
        v
    };
    let ok_rows = "{\"f\":0,\"obj\":\"p\",\"x\":0,\"y\":0}\n{\"f\":1,\"obj\":\"p\",\"x\":1,\"y\":0}\n";
    let cases: Vec<(&str, Option<Value>, &str, &'static str)> = vec![
        ("invalid-json", None, ok_rows, "manifest_malformed"),
        ("invalid-schema", Some(base(json!({"schema": "motion/0.2"}))), ok_rows, "schema_unsupported"),
        ("invalid-step", Some(base(json!({"step_num": null, "step_den": null}))), ok_rows, "step_missing"),
        ("invalid-clock", Some(base(json!({"clock": "monotonic"}))), ok_rows, "clock_mode_conflict"),
        ("invalid-live-step", Some(base(json!({"mode": "realtime_device", "clock": "monotonic"}))), ok_rows, "step_with_live_clock"),
        ("invalid-damaged-line", Some(base(json!({}))), "{\"f\":0,\"obj\":\"p\",\"x\":0,\"y\":0}\n{\"f\":1,\"obj\":\"p\",\"x\":\n", "row_malformed"),
        ("invalid-order", Some(base(json!({}))), "{\"f\":1,\"obj\":\"p\"}\n{\"f\":0,\"obj\":\"p\"}\n", "order_invalid"),
        ("invalid-alpha", Some(base(json!({}))), "{\"f\":0,\"obj\":\"p\",\"a\":1.5}\n", "sample_invalid"),
        (
            "invalid-duplicate-run",
            Some(base(json!({}))),
            "{\"f\":0,\"ev\":\"anim_start\",\"id\":\"a\",\"run\":1}\n{\"f\":1,\"ev\":\"anim_start\",\"id\":\"a\",\"run\":1}\n",
            "run_duplicate_start",
        ),
        (
            "invalid-anchor",
            Some(base(
                json!({"mode": "realtime_device", "clock": "monotonic", "step_num": null, "step_den": null, "anchors": [{"engine_s": 1.0, "media_pts_s": 0.0, "reference": "flash"}]}),
            )),
            "{\"t\":1.0,\"obj\":\"p\"}\n",
            "anchor_uncertainty_missing",
        ),
        ("invalid-label-trace", Some(base(json!({}))), "{\"f\":0,\"obj\":\"p\",\"expected\":\"scale_pop\"}\n", "label_in_runtime_input"),
        ("invalid-label-manifest", Some(base(json!({"labels": "labels.json"}))), ok_rows, "label_in_runtime_input"),
        ("invalid-path-absolute", Some(base(json!({"media": "/nonexistent/clip.mp4"}))), ok_rows, "path_absolute"),
        ("invalid-path-parent", Some(base(json!({"media": "../bare/clip.mp4"}))), ok_rows, "path_parent"),
        ("invalid-path-url", Some(base(json!({"media": "https://example.invalid/clip.mp4"}))), ok_rows, "path_scheme"),
        ("invalid-path-missing", Some(base(json!({"events": "missing.jsonl"}))), ok_rows, "path_missing"),
        ("invalid-path-dir", Some(base(json!({"media": "sub"}))), ok_rows, "path_not_file"),
        (
            "invalid-permission",
            Some(base(json!({"media": "clip.mp4", "capture": {"source": "screen_recorder", "scope": "display", "permission": "denied"}}))),
            ok_rows,
            "capture_permission_denied",
        ),
        ("invalid-media", Some(base(json!({"media": "clip.mp4"}))), ok_rows, "media_unreadable"),
    ];
    let mut out = vec![];
    for (name, m, rows, code) in cases {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir)?;
        match m {
            Some(m) => manifest(&dir, &m)?,
            None => write(&dir.join("session.json"), b"{\"schema\": \"motion/0.1\", \"mode\": \n")?,
        }
        write(&dir.join("events.jsonl"), rows.as_bytes())?;
        match name {
            "invalid-path-dir" => std::fs::create_dir_all(dir.join("sub"))?,
            "invalid-permission" => {
                std::fs::copy(clip, dir.join("clip.mp4"))?;
            }
            "invalid-media" => write(&dir.join("clip.mp4"), b"this is not a video\n")?,
            _ => {}
        }
        out.push((name.to_string(), code));
    }
    // A symbolic link out of the session directory (Unix only).
    #[cfg(unix)]
    {
        let dir = root.join("invalid-path-symlink");
        std::fs::create_dir_all(&dir)?;
        manifest(&dir, &base(json!({})))?;
        std::os::unix::fs::symlink("../clean-a/events.jsonl", dir.join("events.jsonl"))?;
        out.push(("invalid-path-symlink".into(), "path_escapes"));
    }
    Ok(out)
}

fn run_label(id: &str, run: Value, status: &str, frames: Option<[u32; 2]>, step: f64, media_basis: Option<&str>) -> Value {
    let engine_s = frames.map(|[a, b]| [crate::motion::r9(a as f64 * step), crate::motion::r9(b as f64 * step)]);
    json!({
        "what": "animation_run", "id": id, "run": run, "status": status,
        "engine_frames": frames, "engine_s": engine_s,
        "media_s": if media_basis.is_some() { json!(engine_s) } else { Value::Null },
        "media_s_basis": media_basis,
    })
}

/// Writes the synthetic set under `root` (sessions in their own directories, labels in
/// `root/labels/labels.json`) and returns the labels.
pub fn write_set(root: &Path) -> Result<Value> {
    std::fs::create_dir_all(root)?;
    // Bare video.
    let bare = root.join("bare");
    std::fs::create_dir_all(&bare)?;
    video(&bare.join("clip.mp4"), 24, 30, None, 0.0, |f, img| {
        fill(img, 0, 0, W as i64, H as i64, [60, 64, 70]);
        fill(img, (f as i64 * 2) % 52, 0, 12, H as i64, [235, 235, 235]);
    })?;
    // Two identical clean controls and an interrupted run.
    std::fs::create_dir_all(root.join("clean-a"))?;
    std::fs::create_dir_all(root.join("clean-b"))?;
    std::fs::create_dir_all(root.join("interrupt"))?;
    let a = fixed_scene(&root.join("clean-a"), false)?;
    let b = fixed_scene(&root.join("clean-b"), false)?;
    debug_assert_eq!(a, b);
    fixed_scene(&root.join("interrupt"), true)?;
    for d in ["repeat-overlap", "vfr-offset", "no-anchors", "gaps"] {
        std::fs::create_dir_all(root.join(d))?;
    }
    repeat_overlap(&root.join("repeat-overlap"))?;
    vfr_offset(&root.join("vfr-offset"))?;
    no_anchors(&root.join("no-anchors"))?;
    gaps(&root.join("gaps"))?;
    let invalid = invalid(root, &root.join("bare/clip.mp4"))?;

    let s30 = 1.0 / 30.0;
    let gap_from = VFR_DELAY_S + VFR_TICKS[..7].iter().map(|&t| t as f64).sum::<f64>() / 90000.0;
    let one_to_one = Some("one video frame per engine frame at the same rate, generated (not measured)");
    let clean_runs = vec![
        run_label("card.open", json!(1), "completed", Some([4, 13]), s30, one_to_one),
        run_label("card.close", json!("close-1"), "completed", Some([20, 26]), s30, one_to_one),
    ];
    let fixed_warn = json!([]);
    let mut cases = vec![
        json!({"case": "bare", "input": "bare/clip.mp4", "expect": "valid", "clean_control": true,
               "media": {"frames": 24, "first_pts_s": 0.0, "constant": true},
               "coverage": "unknown", "warning_codes": [], "note": "a video alone: event coverage, clock and cause are unknown"}),
        json!({"case": "clean-a", "input": "clean-a", "expect": "valid", "clean_control": true, "replay_of": "clean-b",
               "media": {"frames": 30, "first_pts_s": 0.0, "constant": true},
               "expected_ranges": clean_runs, "never_triggered": ["toast.show"], "coverage": "complete", "warning_codes": fixed_warn}),
        json!({"case": "clean-b", "input": "clean-b", "expect": "valid", "clean_control": true, "replay_of": "clean-a",
               "media": {"frames": 30, "first_pts_s": 0.0, "constant": true},
               "expected_ranges": clean_runs, "never_triggered": ["toast.show"], "coverage": "complete", "warning_codes": fixed_warn}),
        json!({"case": "interrupt", "input": "interrupt", "expect": "valid", "clean_control": true,
               "note": "a deliberate interruption is the intended behaviour here, not a defect: the end of run 1 precedes the start of run 2 in frame 10",
               "media": {"frames": 30, "first_pts_s": 0.0, "constant": true},
               "expected_ranges": [
                   run_label("card.open", json!(1), "interrupted", Some([4, 10]), s30, one_to_one),
                   run_label("card.close", json!(2), "completed", Some([10, 16]), s30, one_to_one)],
               "never_triggered": ["toast.show"], "coverage": "complete", "warning_codes": ["interrupted_on_start_ignored"]}),
        json!({"case": "repeat-overlap", "input": "repeat-overlap", "expect": "valid", "clean_control": true,
               "media": {"frames": 30, "first_pts_s": 0.0, "constant": true},
               "expected_ranges": [
                   run_label("toast.show", json!(9), "start_unseen", None, s30, None),
                   run_label("toast.show", json!("t1"), "completed", Some([2, 12]), s30, one_to_one),
                   run_label("toast.show", json!("t2"), "completed", Some([6, 16]), s30, one_to_one),
                   run_label("toast.show", json!(3), "completed", Some([18, 22]), s30, one_to_one),
                   run_label("toast.show", json!(4), "incomplete", None, s30, None)],
               "never_triggered": null, "coverage": "unknown", "warning_codes": ["end_without_start", "run_incomplete"]}),
        json!({"case": "vfr-offset", "input": "vfr-offset", "expect": "valid", "clean_control": true,
               "media": {"frames": VFR_TICKS.len(), "first_pts_s": VFR_DELAY_S, "constant": false, "time_base": "1/90000"},
               "expected_ranges": [{"what": "animation_run", "id": "menu.slide", "run": 1, "status": "completed",
                    "engine_frames": [5003, 5021], "engine_s": [crate::motion::r9(VFR_ENGINE_AT_FIRST + 3.0 / 60.0), crate::motion::r9(VFR_ENGINE_AT_FIRST + 21.0 / 60.0)],
                    "media_s": [crate::motion::r9(VFR_DELAY_S + 3.0 / 60.0), crate::motion::r9(VFR_DELAY_S + 21.0 / 60.0)],
                    "media_s_basis": "generated: engine and media differ by a constant offset (no drift); one anchor with 8.5 ms uncertainty"}],
               "recorder_gap": {"positions": [7, 8], "media_s": [crate::motion::r9(gap_from), crate::motion::r9(gap_from + VFR_TICKS[7] as f64 / 90000.0)], "note": "a 100 ms interval between presented frames 7 and 8; not judged by RM-01"},
               "never_triggered": null, "coverage": "unknown", "warning_codes": []}),
        json!({"case": "no-anchors", "input": "no-anchors", "expect": "valid", "clean_control": true,
               "media": {"frames": 20, "first_pts_s": 0.0, "constant": true},
               "expected_ranges": [{"what": "animation_run", "id": "list.scroll", "run": "s1", "status": "completed", "engine_frames": null, "engine_s": [10.2, 10.5], "media_s": null, "media_s_basis": null}],
               "never_triggered": null, "coverage": "unknown", "warning_codes": ["anchors_absent"]}),
        json!({"case": "gaps", "input": "gaps", "expect": "valid", "clean_control": true,
               "media": {"frames": 11, "first_pts_s": 0.0, "missing_numbers": [[6, 7]]},
               "trace_gaps": {"marked": [[4, 6]], "unmarked": [[9, 10]]},
               "expected_ranges": [run_label("dot.move", json!(1), "completed", Some([1, 10]), 1.0 / 24.0, None)],
               "never_triggered": null, "not_observed": ["dot.fade"], "coverage": "unknown", "warning_codes": ["sequence_numbers_missing", "frame_count_differs"]}),
    ];
    for (name, code) in invalid {
        let mut c = json!({"case": name, "input": name, "expect": "invalid", "clean_control": false, "error_codes": [code]});
        if name == "invalid-path-symlink" {
            c["platform"] = json!("unix");
        }
        cases.push(c);
    }
    let labels = json!({
        "schema": "motion-labels/0.1",
        "note": "Evaluation labels for the synthetic RM-01 set. No session references this file and the validator never reads it. Times are seconds; frame ranges are [start, end] engine frames of the run's start and end rows.",
        "generator": format!("retina gen --scenario {SCENARIO} --seed 1"),
        "cases": cases,
    });
    write(&root.join("labels").join("labels.json"), (serde_json::to_string_pretty(&labels)? + "\n").as_bytes())?;
    Ok(labels)
}
