//! End-to-end tests of the `retina` binary on small generated videos. No model is called and
//! no external program runs: fixtures are encoded with Retina's own H.264 encoder.

mod common;
use retina::media::encode::{EncodeOpts, H264Writer};
use retina::util::Rgb;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_retina");

/// A fresh directory under Cargo's per-target scratch space (`target/tmp`), never under the
/// system temp directory: a run leaves nothing behind in `/tmp`, and the next run reuses the
/// same paths instead of piling up new ones.
fn tmp(name: &str) -> PathBuf {
    common::bounded();
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("retina_cli").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn fill(img: &mut Rgb, x0: usize, y0: usize, w: usize, h: usize, c: [u8; 3]) {
    for y in y0..(y0 + h).min(img.h) {
        for x in x0..(x0 + w).min(img.w) {
            img.data[(y * img.w + x) * 3..(y * img.w + x) * 3 + 3].copy_from_slice(&c);
        }
    }
}

fn encode(path: &Path, w: usize, h: usize, fps: u32, frames: u32, draw: impl FnMut(u32, &mut Rgb)) {
    encode_timed(path, w, h, fps, frames, |f| f as f64 / fps as f64, draw)
}

/// Encode `frames` frames, frame `f` shown at `pts(f)` seconds; a key frame every second.
fn encode_timed(path: &Path, w: usize, h: usize, fps: u32, frames: u32, pts: impl Fn(u32) -> f64, mut draw: impl FnMut(u32, &mut Rgb)) {
    let mut enc = H264Writer::new(w, h, fps as f64, &EncodeOpts { qp: 16, keyint: fps, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(w, h);
    for f in 0..frames {
        draw(f, &mut img);
        enc.push_at(&retina::media::frame::from_rgb(&img), pts(f)).unwrap();
    }
    enc.finish(path, vec![], &[]).unwrap();
}

/// Where the 3-frame flash of the UI fixture is: frames 45, 46 and 47, t = 1500 ms.
const FLASH: [usize; 4] = [896, 496, 208, 64];
const FLASH_FRAMES: [u32; 2] = [45, 47];
/// A badge that appears at frame 80 (t = 2667 ms) and stays.
const BADGE: [usize; 4] = [96, 96, 128, 48];

/// 1280×720, 30 fps, 4 s: a static screen with a red flash and a badge that stays.
fn ui_video() -> &'static Path {
    static V: OnceLock<PathBuf> = OnceLock::new();
    V.get_or_init(|| {
        let p = tmp("fixture_ui").join("ui.mp4");
        encode(&p, 1280, 720, 30, 120, |f, img| {
            fill(img, 0, 0, 1280, 720, [38, 40, 44]);
            for k in 0..8 {
                fill(img, 40 + k * 150, 300, 110, 30, [70, 74, 82]);
            }
            if (FLASH_FRAMES[0]..=FLASH_FRAMES[1]).contains(&f) {
                fill(img, FLASH[0], FLASH[1], FLASH[2], FLASH[3], [200, 40, 40]);
                for k in 0..6 {
                    fill(img, FLASH[0] + 16 + k * 30, FLASH[1] + 20, 14, 24, [250, 250, 250]);
                }
            }
            if f >= 80 {
                fill(img, BADGE[0], BADGE[1], BADGE[2], BADGE[3], [40, 170, 80]);
            }
        });
        p
    })
}

/// 640×360, 30 fps, 3 s: a bar that moves 8 px per frame and stands still on frames 61 to 64.
fn motion_video() -> &'static Path {
    static V: OnceLock<PathBuf> = OnceLock::new();
    V.get_or_init(|| {
        let p = tmp("fixture_motion").join("motion.mp4");
        let mut step = 0usize;
        encode(&p, 640, 360, 30, 90, |f, img| {
            if !(61..=64).contains(&f) {
                step += 1;
            }
            fill(img, 0, 0, 640, 360, [30, 30, 30]);
            fill(img, (step * 8) % 520, 0, 120, 360, [190, 190, 190]);
        });
        p
    })
}

fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().expect("run retina")
}

fn json(args: &[&str]) -> Value {
    let out = run(args);
    assert!(out.status.success(), "retina {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON ({e}): {}", String::from_utf8_lossy(&out.stdout)))
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn png_rgb(path: &Path) -> (u32, u32, Vec<u8>) {
    let mut r = png::Decoder::new(std::fs::File::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()))).read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgb);
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

/// Where an image of a manifest or an inspect index is on disk: `out_dir` joined with `file`.
fn img_path(m: &Value, image: &Value) -> PathBuf {
    Path::new(m["out_dir"].as_str().expect("out_dir")).join(image["file"].as_str().expect("file"))
}

fn arr(v: &Value) -> Vec<i64> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default()
}

/// The event whose box overlaps `r` (x, y, w, h) and that is active at `t` seconds.
fn event_at(m: &Value, r: [usize; 4], t: f64) -> Option<&Value> {
    m["events"].as_array().unwrap().iter().find(|e| {
        let b = arr(&e["bbox_xywh"]);
        let (t0, t1) = (e["start_s"].as_f64().unwrap(), e["end_s"].as_f64().unwrap());
        b.len() == 4
            && b[0] < (r[0] + r[2]) as i64
            && b[0] + b[2] > r[0] as i64
            && b[1] < (r[1] + r[3]) as i64
            && b[1] + b[3] > r[1] as i64
            && t >= t0 - 0.04
            && t <= t1 + 0.04
    })
}

/// Every event carries the same time fields, whatever the selector.
fn check_event_fields(m: &Value) {
    for e in m["events"].as_array().unwrap() {
        let (a, b) = (e["start_s"].as_f64(), e["end_s"].as_f64());
        assert!(a.is_some() && b.is_some() && a <= b, "event without start_s <= end_s: {e}");
        for old in ["t_start_ms", "duration_ms", "active_ms"] {
            assert!(e.get(old).is_none(), "event still has {old}: {e}");
        }
    }
}

fn png_count(dir: &Path) -> usize {
    std::fs::read_dir(dir).map(|d| d.filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".png")).count()).unwrap_or(0)
}

#[test]
fn info_reports_metadata_and_token_costs() {
    let v = json(&["info", s(ui_video()), "--json"]);
    assert_eq!((v["width"].as_u64(), v["height"].as_u64(), v["frames"].as_u64()), (Some(1280), Some(720), Some(120)));
    assert_eq!(v["fps"].as_f64(), Some(30.0));
    assert_eq!(v["duration_s"].as_f64(), Some(4.0));
    assert_eq!(v["codec"].as_str(), Some("h264"));
    assert_eq!(v["key_frames"].as_u64(), Some(4));
    // Pixel cost model: 1280×720 / 750 = 1229 tokens per frame, four frames at 1 fps.
    assert_eq!(v["tokens"]["per_full_frame"].as_u64(), Some(1229));
    assert_eq!(v["tokens"]["ffmpeg_1fps"].as_u64(), Some(4 * 1229));
    // The default budget grows with the video: 4000 + 60 per second.
    assert_eq!(v["tokens"]["retina_budget"].as_u64(), Some(4240));
    // The text form names the same facts.
    let text = String::from_utf8(run(&["info", s(ui_video())]).stdout).unwrap();
    assert!(text.contains("1280x720") && text.contains("h264") && text.contains("4.000s"), "{text}");
}

#[test]
fn analyze_finds_the_flash_and_writes_a_native_crop() {
    let out = tmp("analyze");
    let m = json(&["analyze", s(ui_video()), "--out", s(&out), "--json"]);
    // What is printed is what is on disk.
    let disk: Value = serde_json::from_slice(&std::fs::read(out.join("manifest.json")).unwrap()).expect("manifest.json is JSON");
    assert_eq!(m, disk);
    assert_eq!(m["selector"], "fast");
    assert_eq!(m["retina"], env!("CARGO_PKG_VERSION"));
    assert_eq!(m["profile"], "ui", "a static screen recording must be detected as ui");
    assert_eq!(m["video"]["frames"].as_u64(), Some(120));
    check_event_fields(&m);

    // The 3-frame red flash: a colour flash, exact onset and end, to the frame.
    let e = event_at(&m, FLASH, 1.5).expect("flash not in the events");
    assert_eq!(e["kind"], "color_flash");
    assert_eq!(e["color"], "red");
    assert_eq!((e["start_s"].as_f64(), e["end_s"].as_f64()), (Some(1.5), Some(1.6)));
    // The box is the region tracker's: within one analysis cell (12 source pixels) of the flash.
    let eb = arr(&e["bbox_xywh"]);
    for (k, v) in [FLASH[0], FLASH[1], FLASH[0] + FLASH[2], FLASH[1] + FLASH[3]].iter().enumerate() {
        let got = if k < 2 { eb[k] } else { eb[k - 2] + eb[k] };
        assert!((got - *v as i64).abs() <= 12, "flash box {eb:?} against {FLASH:?}");
    }
    let name = e["image"].as_str().expect("the flash has no image");
    // The event names its image by the same string the image entry carries.
    let img = m["images"].as_array().unwrap().iter().find(|i| i["file"].as_str() == Some(name)).expect("image entry");
    assert_eq!((img["kind"].as_str(), img["event"].as_str()), (Some("crop"), e["id"].as_str()));
    let path = img_path(&m, img);
    assert!(path.is_absolute() && path.exists(), "{}", path.display());
    assert!(!out.join(".manifest.json.tmp").exists());
    // Before, at and after, side by side: the frame before the flash, its first frame, and
    // the frame after its last.
    let panels: Vec<f64> = img["panels_t_s"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    assert_eq!(panels, vec![1.467, 1.5, 1.6]);

    // Native resolution: three panels of the crop's size under a 20 px label bar.
    let b = arr(&img["bbox_xywh"]);
    assert!(b[2] >= 320 && b[3] >= 120, "a crop below the minimum size: {b:?}");
    let (w, h, px) = png_rgb(&path);
    assert_eq!((w as i64, h as i64), (3 * b[2] + 8, b[3] + 20));
    assert!(
        b[0] <= FLASH[0] as i64 && b[1] <= FLASH[1] as i64 && b[0] + b[2] >= (FLASH[0] + FLASH[2]) as i64 && b[1] + b[3] >= (FLASH[1] + FLASH[3]) as i64,
        "crop {b:?} does not contain the flash"
    );
    let at = |panel: i64, x: usize, y: usize| {
        let i = ((y as i64 - b[1] + 20) * w as i64 + panel * (b[2] + 4) + (x as i64 - b[0])) as usize * 3;
        [px[i], px[i + 1], px[i + 2]]
    };
    let red = at(1, FLASH[0] + 6, FLASH[1] + 6);
    assert!(red[0] > 150 && red[1] < 90 && red[2] < 90, "expected red, got {red:?}");
    let white = at(1, FLASH[0] + 16 + 7, FLASH[1] + 32);
    assert!(white.iter().all(|c| *c > 200), "expected white, got {white:?}");
    for panel in [0, 2] {
        let p = at(panel, FLASH[0] + 6, FLASH[1] + 6);
        assert!(p[0] < 90, "panel {panel} shows the flash: {p:?}");
    }

    // The trace the flash leaves in the background model is not reported as further events.
    assert_eq!(m["events"].as_array().unwrap().len(), 2, "{}", m["events"]);

    // The badge that stays is reported at its onset, and as lasting.
    let badge = event_at(&m, BADGE, 2.7).expect("badge not in the events");
    assert_eq!(badge["start_s"].as_f64(), Some(2.667));
    assert_eq!(badge["persistent"], true);

    // Every box is inside the frame.
    for e in m["events"].as_array().unwrap() {
        let b = arr(&e["bbox_xywh"]);
        assert!(b[0] >= 0 && b[1] >= 0 && b[0] + b[2] <= 1280 && b[1] + b[3] <= 720 && b[2] > 0 && b[3] > 0, "box {b:?} leaves the frame");
    }

    // The overview is a sheet with the times burned in, and it is the first thing to read.
    let sheets = m["sheets"].as_array().unwrap();
    assert_eq!(sheets.len(), 1, "{}", m["sheets"]);
    assert_eq!(sheets[0]["kind"], "timeline");
    let tiles: Vec<f64> = sheets[0]["tiles_t_s"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    assert!(tiles.windows(2).all(|p| p[0] < p[1]), "repeated or unordered tiles: {tiles:?}");
    assert!(img_path(&m, &sheets[0]).exists());
    let first: Vec<&str> = m["read_first"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(first.first().copied(), sheets[0]["file"].as_str());
    assert!(first.contains(&name), "read_first {first:?} misses the colour flash");

    // Every listed image exists; the budget holds and adds up.
    let images = m["images"].as_array().unwrap();
    assert!(images.iter().all(|i| img_path(&m, i).exists()));
    let (est, budget) = (m["tokens"]["estimated"].as_u64().unwrap(), m["tokens"]["budget"].as_u64().unwrap());
    assert!(est <= budget && budget == 4240, "{est} > {budget}");
    assert_eq!(est, m["tokens"]["images"].as_u64().unwrap() + m["tokens"]["manifest"].as_u64().unwrap());
    let spent: u64 = images.iter().chain(sheets).map(|i| i["tokens"].as_u64().unwrap()).sum();
    assert_eq!(m["tokens"]["images"].as_u64().unwrap(), spent);
    // Speed: the best of up to three runs, so that a burst of load from other processes on the
    // machine (the whole suite runs at once) does not fail it. The clip is small enough for the
    // CPU (hardware decoding's `auto` threshold keeps it there: starting a GPU costs ~0.13 s).
    let mut best = m["elapsed_ms"].as_u64().unwrap();
    for k in 0..2 {
        if best < 5000 {
            break;
        }
        let again = tmp(&format!("analyze_again{k}"));
        best = best.min(json(&["analyze", s(ui_video()), "--out", s(&again), "--json"])["elapsed_ms"].as_u64().unwrap());
    }
    assert!(best < 5000, "analyze took {best} ms on a 4 s clip (best of three)");
}

#[test]
fn brief_preserves_timeline_frames_and_native_event_crops() {
    let dir = tmp("brief");
    let b = json(&["analyze", s(ui_video()), "--out", s(&dir), "--json", "--brief"]);
    let disk: Value = serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    let preview = b["read_first"][0].as_str().unwrap();
    assert_eq!(disk["brief_preview"]["file"], preview);
    assert_eq!(b["times_s"][preview], disk["sheets"][0]["tiles_t_s"]);
    assert!(dir.join(preview).is_file() && img_path(&disk, &disk["sheets"][0]).is_file());
    assert!(disk["brief_preview"]["tokens"].as_u64().unwrap() < disk["sheets"][0]["tokens"].as_u64().unwrap());
    assert_eq!(&b["read_first"].as_array().unwrap()[1..], &disk["read_first"].as_array().unwrap()[1..]);
    assert!(b["top_events"].as_array().unwrap().iter().any(|e| e["kind"] == "color_flash" && e["color"] == "red"));
    assert!(b.to_string().len() < disk.to_string().len());
    let full = json(&["analyze", s(ui_video()), "--out", s(&dir), "--json"]);
    assert!(!dir.join(preview).exists());
    assert_eq!(full["read_first"], disk["read_first"]);
    assert_eq!(full["events"], disk["events"]);
    assert!(full.get("brief_preview").is_none());
    assert!(!run(&["analyze", s(ui_video()), "--brief"]).status.success());
}

#[test]
fn analyze_stays_inside_any_budget() {
    for budget in [800u64, 1000, 1500, 12000] {
        let out = tmp(&format!("budget_{budget}"));
        let m = json(&["analyze", s(ui_video()), "--out", s(&out), "--budget-tokens", &budget.to_string(), "--json"]);
        let est = m["tokens"]["estimated"].as_u64().unwrap();
        assert!(est <= budget, "budget {budget}: estimated {est}");
        // The estimate covers the manifest as it is printed, with the two absolute paths
        // normalized to 64 characters each (matching digest.rs) so checkout path length cannot
        // skew the budget.
        let mut nominal = m.clone();
        nominal["out_dir"] = serde_json::json!("p".repeat(64));
        nominal["video"]["path"] = serde_json::json!("p".repeat(64));
        let text = (nominal.to_string().len() as f64 / 3.0).ceil() as u64;
        assert!(m["tokens"]["manifest"].as_u64().unwrap() + 8 >= text, "budget {budget}: manifest text is {text} tokens");
        let images: Vec<&Value> = m["images"].as_array().unwrap().iter().chain(m["sheets"].as_array().unwrap()).collect();
        assert!(!images.is_empty(), "budget {budget}: no image at all");
        assert!(images.iter().all(|i| img_path(&m, i).exists()));
    }
    // A generous budget pays for the flash crop; so does a tight one, before any extra context.
    let tight = json(&["analyze", s(ui_video()), "--out", s(&tmp("budget_tight")), "--budget-tokens", "2000", "--json"]);
    assert!(event_at(&tight, FLASH, 1.5).is_some_and(|e| e["image"].is_string()), "the flash lost its crop at 2000 tokens");
    // Below the minimum the tool says so.
    let out = run(&["analyze", s(ui_video()), "--out", s(&tmp("budget_low")), "--budget-tokens", "100", "--json"]);
    assert!(!out.status.success());
    let err: Value = serde_json::from_slice(&out.stdout).expect("error is JSON");
    assert!(err["error"].as_str().unwrap().contains("at least 800"));
}

#[test]
fn analyze_cleans_the_images_of_a_previous_run() {
    let out = tmp("rerun");
    json(&["analyze", s(ui_video()), "--out", s(&out), "--json"]);
    std::fs::write(out.join("notes.txt"), "mine").unwrap();
    let m = json(&["analyze", s(ui_video()), "--out", s(&out), "--budget-tokens", "1000", "--json"]);
    let listed: Vec<String> =
        m["images"].as_array().unwrap().iter().chain(m["sheets"].as_array().unwrap()).map(|i| i["file"].as_str().unwrap().to_string()).collect();
    let on_disk: Vec<String> =
        std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".png")).collect();
    assert_eq!(on_disk.len(), listed.len(), "stale images left behind: {on_disk:?}");
    assert!(on_disk.iter().all(|n| listed.contains(n)));
    assert!(out.join("notes.txt").exists(), "a file retina did not write was removed");
}

#[test]
fn profiles_and_the_motion_selector_share_one_manifest() {
    for extra in [&["--profile", "gameplay"][..], &["--profile", "general"], &["--profile", "talk"], &["--motion"]] {
        let out = tmp(&format!("profile_{}", extra.join("").replace('-', "")));
        let mut args = vec!["analyze", s(ui_video()), "--out", s(&out), "--json"];
        args.extend_from_slice(extra);
        let m = json(&args);
        assert_eq!(m["selector"], if extra == ["--motion"] { "motion" } else { "fast" });
        if extra.len() == 2 {
            assert_eq!(m["profile"], extra[1]);
        }
        assert!(m["tokens"]["estimated"].as_u64().unwrap() <= 4240);
        check_event_fields(&m);
        // A red error flash is never dropped, whichever selector runs.
        let e = event_at(&m, FLASH, 1.5).unwrap_or_else(|| panic!("{extra:?}: flash not found"));
        assert_eq!(e["kind"], "color_flash", "{extra:?}");
        let name = e["image"].as_str().unwrap_or_else(|| panic!("{extra:?}: flash has no image"));
        assert!(out.join(name).exists());
        for key in ["events", "images", "sheets", "stutters", "notes", "read_first"] {
            assert!(m[key].is_array(), "{extra:?}: `{key}` missing");
        }
    }
    let out = run(&["analyze", s(ui_video()), "--out", s(&tmp("profile_bad")), "--profile", "sports", "--json"]);
    assert!(!out.status.success());
    assert!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"].as_str().unwrap().contains("auto, ui, talk, gameplay or general"));
}

#[test]
fn stutter_is_reported_with_its_time_and_length() {
    let m = json(&["analyze", s(motion_video()), "--out", s(&tmp("stutter")), "--json"]);
    let st = m["stutters"].as_array().unwrap();
    assert_eq!(st.len(), 1, "{st:?}");
    // Frames 61 to 64 repeat frame 60: 4 frames from t = 2.033 s.
    assert_eq!((st[0]["t_s"].as_f64(), st[0]["frames"].as_u64(), st[0]["dur_s"].as_f64()), (Some(2.033), Some(4), Some(0.134)));
    assert!(m["summary"].as_str().unwrap().contains("repeated frames"));
}

#[test]
fn inspect_exports_exact_frames_and_regions() {
    let out = tmp("inspect");
    let crop = format!("{},{},{},{}", FLASH[0], FLASH[1], FLASH[2], FLASH[3]);
    // One moment, one region, at native resolution.
    let m = json(&["inspect", s(ui_video()), "--at", "1.5", "--crop", &crop, "--out", s(&out), "--json"]);
    let images = m["images"].as_array().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!((images[0]["frame"].as_u64(), images[0]["t_s"].as_f64()), (Some(45), Some(1.5)));
    let (w, h, px) = png_rgb(&img_path(&m, &images[0]));
    assert_eq!((w as usize, h as usize), (FLASH[2], FLASH[3]));
    assert!(px[0] > 150 && px[1] < 90, "the flash is not in the inspected crop: {:?}", &px[..3]);
    assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(out.join("inspect.json")).unwrap()).unwrap(), m);

    // One frame earlier the flash is not there: timestamps are exact.
    let m = json(&["inspect", s(ui_video()), "--at", "1.49", "--crop", &crop, "--out", s(&out), "--json"]);
    assert_eq!(m["images"][0]["frame"].as_u64(), Some(44));
    let (_, _, px) = png_rgb(&img_path(&m, &m["images"][0]));
    assert!(px[0] < 90, "frame 44 already shows the flash");
    assert_eq!(
        std::fs::read_dir(&out).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".png")).count(),
        1,
        "the previous inspect image was left behind"
    );

    // --scale enlarges; without --crop the whole frame comes at native size.
    let m = json(&["inspect", s(ui_video()), "--at", "1.5", "--crop", &crop, "--scale", "2", "--out", s(&out), "--json"]);
    assert_eq!(arr(&m["images"][0]["size"]), vec![2 * FLASH[2] as i64, 2 * FLASH[3] as i64]);
    let m = json(&["inspect", s(ui_video()), "--at", "0", "--out", s(&out), "--json"]);
    let (w, h, _) = png_rgb(&img_path(&m, &m["images"][0]));
    assert_eq!((w, h), (1280, 720));
    assert_eq!(m["tokens"]["per_image"].as_u64(), Some(1229));

    // A window returns every frame in it, and repeated frames are marked. Windows are
    // half-open: the frame that starts at the end (66, at 2.2 s) is not in 1.95..2.2.
    let m = json(&["inspect", s(motion_video()), "--window", "1.95..2.2", "--out", s(&tmp("inspect_window_half_open")), "--json"]);
    assert_eq!(m["window"]["frame_range"], serde_json::json!([58, 66]));
    assert_eq!(m["images"].as_array().unwrap().len(), 8);
    let m = json(&["inspect", s(motion_video()), "--window", "1.95..2.21", "--out", s(&tmp("inspect_window")), "--json"]);
    let images = m["images"].as_array().unwrap();
    let frames: Vec<u64> = images.iter().map(|i| i["frame"].as_u64().unwrap()).collect();
    // Evenly in time: the frames on screen at 1.95 + k * 0.26 / 7 s.
    assert_eq!(frames, vec![58, 59, 60, 61, 62, 64, 65, 66], "9 frames in the window, 8 exported evenly");
    let same: Vec<u64> = images.iter().filter(|i| i["same_as_prev"] == true).map(|i| i["frame"].as_u64().unwrap()).collect();
    assert_eq!(same, vec![61, 62, 64]);
    assert_eq!(m["window"]["frames_in_window"].as_u64(), Some(9));
    assert!(m["notes"][0].as_str().unwrap().contains("--max-frames"));
    let m = json(&["inspect", s(motion_video()), "--window", "1.95..2.21", "--max-frames", "20", "--out", s(&tmp("inspect_window_all")), "--json"]);
    assert_eq!(m["images"].as_array().unwrap().len(), 9);
}

#[test]
fn failures_are_reported_as_json_and_a_non_zero_exit() {
    let cases: [(&[&str], &str); 5] = [
        (&["info", "/no/such/video.mp4", "--json"], "no such file"),
        (&["analyze", "/no/such/video.mp4", "--json"], "no such file"),
        (&["inspect", s(ui_video()), "--at", "99", "--json"], "outside the video"),
        (&["inspect", s(ui_video()), "--json"], "--at"),
        (&["inspect", s(ui_video()), "--at", "1", "--crop", "5000,5000,10,10", "--json"], "outside the 1280x720 frame"),
    ];
    for (args, needle) in cases {
        let out = run(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{args:?}: stdout is not JSON"));
        assert!(v["error"].as_str().unwrap().contains(needle), "{args:?}: {}", v["error"]);
    }
    // A file that is not a video.
    let junk = tmp("junk").join("junk.mp4");
    std::fs::write(&junk, b"not a video").unwrap();
    let out = run(&["analyze", s(&junk), "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"].is_string());
}

#[test]
fn help_lists_public_commands_but_not_the_fixture_generator() {
    let text = String::from_utf8(run(&["--help"]).stdout).unwrap();
    for c in ["analyze", "inspect", "sheet", "info"] {
        assert!(text.contains(c), "--help does not mention {c}");
    }
    assert!(!text.contains("gen --scenario") && !text.contains("  gen "));
    // What 0.5 reads, not what 0.3 read.
    for word in ["WebM", "MKV", "HEVC", "VP8", "VP9", "AV1", "Vorbis", "qa", "trim"] {
        assert!(text.contains(word), "--help does not mention {word}");
    }
    // The FFmpeg command line comes first (0.8), in --help, -h and a bare `retina`.
    for phrase in ["retina -i in.mp4", "retina probe", "ffprobe", "-filters", "exit status 69"] {
        assert!(text.contains(phrase), "--help does not mention {phrase}");
    }
    let short = String::from_utf8(run(&["-h"]).stdout).unwrap();
    assert!(short.contains("retina -i in.mp4") && short.contains("retina probe"), "{short}");
    let bare = run(&[]);
    let bare = String::from_utf8_lossy(&bare.stderr).to_string() + &String::from_utf8_lossy(&bare.stdout);
    assert!(bare.contains("retina -i in.mp4") && bare.contains("retina probe"), "{bare}");
    let text = String::from_utf8(run(&["analyze", "--help"]).stdout).unwrap();
    for flag in ["--budget-tokens", "--profile", "--motion", "--json", "--out", "manifest.json"] {
        assert!(text.contains(flag), "analyze --help does not mention {flag}");
    }
}

/// Cut `full` at frame `k` the way a stream copy does: the packets from the key frame before
/// it, and an MP4 edit list that hides the frames before `k`. They stay in the file, the
/// decoder needs them and never shows them.
fn cut_with_edit_list(full: &Path, cut: &Path, k: usize) {
    use retina::media::{
        mp4::{Kind, Mp4},
        mux,
    };
    let m = Mp4::open(full).unwrap();
    let t = m.video().unwrap();
    let ks = t.samples[..=k].iter().rposition(|s| s.sync).unwrap();
    let samples: Vec<mux::OutSample> = t.samples[ks..]
        .iter()
        .map(|s| mux::OutSample { src: mux::Src::File(0, s.offset), size: s.size, duration: s.duration, cto: s.cts - s.dts, sync: s.sync })
        .collect();
    let end: i64 = t.samples.iter().map(|s| s.cts + s.duration as i64).max().unwrap();
    let dur = mux::ticks((end - t.samples[k].cts) as f64 / t.timescale as f64);
    let e = t.entry();
    let track = mux::OutTrack {
        kind: Kind::Video,
        timescale: t.timescale,
        entry: e.raw.clone(),
        samples,
        edits: vec![(dur, t.samples[k].cts - t.samples[ks].dts)],
        width: e.width as u32,
        height: e.height as u32,
        rotation: 0,
        mirror: false,
        language: *b"und",
    };
    mux::write(cut, &[track], &[&m]).unwrap();
}

/// 320×240, 30 fps: a white bar whose position (4 px a frame) says which frame it is, a key
/// frame every second, cut at frame 45 (1.5 s) with an edit list that hides frames 30 to 44.
/// The truth is the rendered pictures themselves.
fn trimmed_video() -> &'static (PathBuf, Vec<Vec<u8>>) {
    static V: OnceLock<(PathBuf, Vec<Vec<u8>>)> = OnceLock::new();
    V.get_or_init(|| {
        let dir = tmp("fixture_trim");
        let (full, cut) = (dir.join("full.mp4"), dir.join("cut.mp4"));
        let mut pictures = vec![];
        encode(&full, 320, 240, 30, 120, |f, img| {
            fill(img, 0, 0, 320, 240, [20, 20, 20]);
            fill(img, (f as usize * 4) % 300, 0, 12, 240, [235, 235, 235]);
            pictures.push(img.luma());
        });
        cut_with_edit_list(&full, &cut, 45);
        (cut, pictures[45..].to_vec())
    })
}

#[test]
fn a_clip_trimmed_with_stream_copy_keeps_exact_frames_to_its_end() {
    let (cut, truth) = trimmed_video();
    let n = truth.len();
    // The fixture must have the edit list: more packets in the file than frames that show.
    let mp4 = retina::media::mp4::Mp4::open(cut).unwrap();
    let packets = mp4.video().unwrap().samples.len();
    assert!(packets > n && !mp4.video().unwrap().edits.is_empty(), "the fixture hides no packets: {packets} packets, {n} frames");

    let info = json(&["info", s(cut), "--json"]);
    assert_eq!(info["frames"].as_u64(), Some(n as u64));
    assert_eq!(info["duration_s"].as_f64(), Some((n as f64 * 1000.0 / 30.0).round() / 1000.0));

    // Every frame of the last 400 ms can be exported, and the last one is the last decoded frame.
    let end = n as f64 / 30.0;
    let out = tmp("trim_window");
    let m = json(&["inspect", s(cut), "--window", &format!("{:.3}..{:.3}", end - 0.4, end), "--max-frames", "30", "--out", s(&out), "--json"]);
    let images = m["images"].as_array().unwrap();
    assert_eq!(images.last().unwrap()["frame"].as_u64(), Some(n as u64 - 1));
    assert!(images.len() >= 12);

    // A frame asked for by time is that frame of the decoded video: first, middle, last.
    for k in [0, 1, n / 2, n - 2, n - 1] {
        let m = json(&["inspect", s(cut), "--at", &format!("{:.4}", k as f64 / 30.0 + 0.005), "--out", s(&tmp(&format!("trim_at_{k}"))), "--json"]);
        assert_eq!(m["images"][0]["frame"].as_u64(), Some(k as u64));
        let (_, _, px) = png_rgb(&img_path(&m, &m["images"][0]));
        let luma: Vec<u8> = px.chunks_exact(3).map(|p| ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8).collect();
        let diff = |t: &[u8]| luma.iter().zip(t).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / luma.len() as f64;
        assert!(diff(&truth[k]) < 3.0, "frame {k}: the exported image is not decoded frame {k} (difference {:.1})", diff(&truth[k]));
        if k + 1 < n {
            assert!(diff(&truth[k + 1]) > 3.0, "frame {k}: the fixture does not tell neighbouring frames apart");
        }
    }

    // Both selectors analyse it, agree with the decoder on the frame count, and need no repair.
    for extra in [&[][..], &["--motion"]] {
        let mut args = vec!["analyze", s(cut), "--out", s(&out), "--json"];
        args.extend_from_slice(extra);
        let m = json(&args);
        assert_eq!(m["video"]["frames"].as_u64(), Some(n as u64), "{extra:?}");
        assert_eq!(m["video"]["duration_s"].as_f64(), info["duration_s"].as_f64());
        assert!(!m["notes"].to_string().contains("container lists"), "{}", m["notes"]);
        assert!(m["images"].as_array().unwrap().iter().all(|i| img_path(&m, i).exists()));
    }
}

#[test]
fn a_file_name_with_a_colon_or_a_leading_dash_is_a_file() {
    let dir = tmp("names");
    // A colon is not allowed in a Windows file name: there, the names with one are left out
    // and a space and a leading dash are still tested.
    let (spaced, names): (&str, &[&str]) =
        if cfg!(windows) { ("capture 10 42.mp4", &["capture 10 42.mp4", "-v.mp4"]) } else { ("capture 10:42.mp4", &["capture 10:42.mp4", "pipe:0", "-v.mp4"]) };
    for name in names {
        std::fs::copy(ui_video(), dir.join(name)).unwrap();
    }
    // Relative names, as a user in that directory would type them.
    let here = |args: &[&str]| -> Value {
        let out = Command::new(BIN).args(args).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "retina {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    };
    for name in names.iter().map(|n| if n.starts_with('-') { format!("./{n}") } else { n.to_string() }) {
        assert_eq!(here(&["info", &name, "--json"])["frames"].as_u64(), Some(120), "{name}");
    }
    let m = here(&["analyze", spaced, "--out", "out a", "--json"]);
    assert!(event_at(&m, FLASH, 1.5).is_some_and(|e| e["image"].is_string()));
    assert!(m["images"].as_array().unwrap().iter().all(|i| img_path(&m, i).exists()));
    let m = here(&["inspect", spaced, "--at", "1.5", "--out", "out b", "--json"]);
    assert_eq!(m["images"][0]["frame"].as_u64(), Some(45));
    assert!(img_path(&m, &m["images"][0]).exists());
}

#[test]
fn usage_errors_are_json_with_the_json_flag_and_exit_status_2() {
    let cases: [(&[&str], &str); 4] = [
        (&["analyze", s(ui_video()), "--bogus", "--json"], "--bogus"),
        (&["inspect", s(ui_video()), "--at", "1", "--crop", "-100,-100,150,150", "--json"], "unexpected argument"),
        (&["analyze", "--json"], "required"),
        (&["inspect", s(ui_video()), "--at", "soon", "--json"], "soon"),
    ];
    for (args, needle) in cases {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{args:?}: stdout is not JSON: {}", String::from_utf8_lossy(&out.stdout)));
        assert!(v["error"].as_str().unwrap().contains(needle), "{args:?}: {}", v["error"]);
        assert!(!out.stderr.is_empty(), "{args:?}: the usage text for people is gone");
    }
    // Without --json nothing is printed on stdout; --help and --version still succeed.
    let out = run(&["analyze", s(ui_video()), "--bogus"]);
    assert!(out.status.code() == Some(2) && out.stdout.is_empty());
    for args in [&["--help"][..], &["--version"], &["analyze", "--help", "--json"]] {
        let out = run(args);
        assert!(out.status.success() && !out.stdout.starts_with(b"{"), "{args:?}");
    }
}

#[test]
fn a_video_in_which_nothing_moves_costs_one_keyframe() {
    let v = tmp("fixture_static").join("static.mp4");
    encode(&v, 432, 768, 30, 60, |_, img| fill(img, 0, 0, 432, 768, [128, 128, 128]));
    let m = json(&["analyze", s(&v), "--out", s(&tmp("static")), "--json"]);
    assert_eq!(m["summary"], "No change detected.");
    assert_eq!(m["images"].as_array().unwrap().len(), 1, "{}", m["images"]);
    assert!(m["sheets"].as_array().unwrap().is_empty(), "a sheet of a still picture: {}", m["sheets"]);
    // Two frames at one per second is the blind alternative; retina does not spend more.
    let (est, blind) = (m["tokens"]["estimated"].as_u64().unwrap(), m["tokens"]["ffmpeg_1fps"].as_u64().unwrap());
    assert!(est <= blind.max(800), "{est} tokens against {blind} for one frame per second");
    assert!(m["notes"].to_string().contains("Short clip"));
}

#[test]
fn inspect_refuses_images_no_model_accepts() {
    // 1280 px × 8 = 10240 px.
    let out = run(&["inspect", s(ui_video()), "--at", "1", "--scale", "8", "--out", s(&tmp("scale_big")), "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"].as_str().unwrap().contains("8000 px"));
    // 2560×1440 is exported, with a note that the cost model will shrink it.
    let m = json(&["inspect", s(ui_video()), "--at", "1", "--scale", "2", "--out", s(&tmp("scale_2")), "--json"]);
    assert_eq!(arr(&m["images"][0]["size"]), vec![2560, 1440]);
    assert!(m["notes"][0].as_str().unwrap().contains("1568"));
}

#[test]
fn a_failed_run_leaves_no_index_from_the_run_before() {
    let out = tmp("stale");
    json(&["inspect", s(ui_video()), "--at", "1", "--out", s(&out), "--json"]);
    assert!(out.join("inspect.json").exists());
    // The second run fails while exporting: the output name it needs is taken by a directory.
    std::fs::create_dir(out.join("inspect_f000060_2000ms.png")).unwrap();
    let failed = run(&["inspect", s(ui_video()), "--at", "2", "--out", s(&out), "--json"]);
    assert_eq!(failed.status.code(), Some(1));
    assert!(!out.join("inspect.json").exists(), "the index of the previous run survived a failed run");
    assert!(!out.join("inspect_f000030_1000ms.png").exists());
}

#[test]
fn sheet_puts_evenly_timed_tiles_with_burned_in_times_in_one_image() {
    let out = tmp("sheet");
    let file = out.join("flash.png");
    let m = json(&["sheet", s(ui_video()), "--window", "1..2", "--max-tiles", "8", "--out", s(&file), "--json"]);
    let tiles: Vec<(u64, f64)> = m["tiles"].as_array().unwrap().iter().map(|t| (t["frame"].as_u64().unwrap(), t["t_s"].as_f64().unwrap())).collect();
    assert_eq!(tiles.len(), 8);
    // Half-open: the last tile is the last frame before 2 s (frame 59), not the one at 2 s.
    assert_eq!((tiles[0], tiles[7]), ((30, 1.0), (59, 1.967)), "first and last tile are the first and last frame of the window");
    assert_eq!(m["window"]["frame_range"], serde_json::json!([30, 60]));
    // Evenly spaced in time: 1/7 s apart, to the frame.
    for (k, &(_, t)) in tiles.iter().enumerate() {
        assert!((t - (1.0 + k as f64 / 7.0)).abs() <= 0.034, "tile {k} at {t} s");
    }
    // The flash (frames 45 to 47) is on a tile.
    assert!(tiles.iter().any(|&(f, _)| (45..=47).contains(&f)), "{tiles:?}");
    let (w, h, px) = png_rgb(&file);
    assert_eq!((w, h), (m["size"][0].as_u64().unwrap() as u32, m["size"][1].as_u64().unwrap() as u32));
    assert!(w <= 1568 && h <= 1568, "{w}x{h}");
    assert_eq!((m["cols"].as_u64(), m["rows"].as_u64()), (Some(4), Some(2)));
    // The time is burned into the top-left corner of every tile: white text on a dark box,
    // where the video itself is a flat grey.
    let tw = (w as usize - 3 * 2) / 4;
    let th = (h as usize - 2) / 2;
    for k in 0..8 {
        let (x0, y0) = ((k % 4) * (tw + 2), (k / 4) * (th + 2));
        let mut white = 0;
        for y in y0..y0 + 20 {
            for x in x0..x0 + 50 {
                let i = (y * w as usize + x) * 3;
                white += (px[i] > 200 && px[i + 1] > 200 && px[i + 2] > 200) as usize;
            }
        }
        assert!(white >= 15, "tile {k}: no burned-in label ({white} white pixels)");
    }
    // A crop and a directory as --out.
    let m = json(&[
        "sheet",
        s(ui_video()),
        "--crop",
        &format!("{},{},{},{}", FLASH[0], FLASH[1], FLASH[2], FLASH[3]),
        "--window",
        "1.4..1.7",
        "--cols",
        "3",
        "--rows",
        "1",
        "--out",
        s(&out),
        "--json",
    ]);
    assert_eq!(Path::new(m["file"].as_str().unwrap()), out.join("sheet.png").canonicalize().unwrap());
    assert_eq!(arr(&m["bbox_xywh"]), FLASH.iter().map(|&v| v as i64).collect::<Vec<_>>());
    assert_eq!(m["tiles"].as_array().unwrap().len(), 3);
    // Usage errors.
    let bad = run(&["sheet", s(ui_video()), "--cols", "0", "--out", s(&file), "--json"]);
    assert_eq!(bad.status.code(), Some(1));
}

#[test]
fn stats_only_measures_every_frame_and_writes_no_image() {
    let out = tmp("stats");
    let m = json(&["inspect", s(ui_video()), "--window", "0..4", "--stats-only", "--per-frame", "--out", s(&out), "--json"]);
    assert_eq!(m["images_written"].as_u64(), Some(0));
    assert_eq!(png_count(&out), 0, "--stats-only wrote images");
    assert!(!out.join("inspect.json").exists());
    assert_eq!(m["window"]["frames"].as_u64(), Some(120));
    assert_eq!(m["frames"]["diff_prev"].as_array().unwrap().len(), 120);
    let an = m["anomalies"].as_array().unwrap();
    // The red flash appears on frame 45 as a new colour, where it is.
    let flash = an.iter().find(|a| a["frame"] == 45).unwrap_or_else(|| panic!("no anomaly on frame 45: {an:?}"));
    assert_eq!(flash["why"], "new_colour");
    assert_eq!(flash["t_s"].as_f64(), Some(1.5));
    let b = arr(&flash["peak_bbox"]);
    assert!(
        b[0] < (FLASH[0] + FLASH[2]) as i64 && b[0] + b[2] > FLASH[0] as i64 && b[1] < (FLASH[1] + FLASH[3]) as i64 && b[1] + b[3] > FLASH[1] as i64,
        "{b:?}"
    );
    // The green badge on frame 80.
    assert!(an.iter().any(|a| a["frame"] == 80), "{an:?}");
    // Quiet frames are not singled out.
    assert!(an.len() <= 4, "{an:?}");
    // A crop limits the measurement to its region: the badge is outside this one.
    let crop = format!("{},{},{},{}", FLASH[0] - 50, FLASH[1] - 50, FLASH[2] + 100, FLASH[3] + 100);
    let m = json(&["inspect", s(ui_video()), "--window", "0..4", "--stats-only", "--crop", &crop, "--json"]);
    assert!(m["anomalies"].as_array().unwrap().iter().all(|a| a["frame"] != 80), "{}", m["anomalies"]);
    // It needs a window.
    let bad = run(&["inspect", s(ui_video()), "--at", "1", "--stats-only", "--json"]);
    assert_eq!(bad.status.code(), Some(1));
}

/// 640×360, 30 fps, 4 s: four different scenes of one second each, hard cuts between them.
fn cuts_video() -> &'static Path {
    static V: OnceLock<PathBuf> = OnceLock::new();
    V.get_or_init(|| {
        let p = tmp("fixture_cuts").join("cuts.mp4");
        encode(&p, 640, 360, 30, 120, |f, img| {
            let k = (f / 30) as usize;
            let (bg, fg, period) = [
                ([40, 40, 40], [200, 200, 200], 40),
                ([210, 210, 200], [30, 30, 60], 24),
                ([60, 110, 60], [230, 230, 120], 64),
                ([150, 60, 50], [20, 20, 20], 32),
            ][k];
            fill(img, 0, 0, 640, 360, bg);
            for y in (0..360).step_by(period) {
                for x in (0..640).step_by(period) {
                    if (x / period + y / period) % 2 == 0 {
                        fill(img, x, y, period / 2, period / 2, fg);
                    }
                }
            }
            // Something small moves inside each shot.
            fill(img, 20 + (f as usize % 30) * 8, 300, 24, 24, [255, 255, 255]);
        });
        p
    })
}

#[test]
fn a_video_with_cuts_gets_a_shot_list_and_a_sheet_of_shots() {
    let out = tmp("cuts");
    let m = json(&["analyze", s(cuts_video()), "--out", s(&out), "--json"]);
    let shots = m["shots"].as_array().unwrap_or_else(|| panic!("no shots: {m}"));
    let bounds: Vec<(f64, f64)> = shots.iter().map(|s| (s["start_s"].as_f64().unwrap(), s["end_s"].as_f64().unwrap())).collect();
    assert_eq!(bounds, vec![(0.0, 1.0), (1.0, 2.0), (2.0, 3.0), (3.0, 4.0)]);
    for s in shots {
        let r = s["rep_t"].as_f64().unwrap();
        assert!(r >= s["start_s"].as_f64().unwrap() && r < s["end_s"].as_f64().unwrap());
    }
    let sheets = m["sheets"].as_array().unwrap();
    assert_eq!(sheets.len(), 1, "{sheets:?}");
    assert_eq!(sheets[0]["kind"], "shots");
    let tiles = sheets[0]["tiles_t_s"].as_array().unwrap();
    assert!(tiles.len() >= 4, "one tile per shot at least: {tiles:?}");
    assert!(m["summary"].as_str().unwrap().starts_with("4 shots"), "{}", m["summary"]);
    // The cuts themselves are not events.
    for e in m["events"].as_array().unwrap() {
        let t = e["start_s"].as_f64().unwrap();
        assert!([1.0, 2.0, 3.0].iter().all(|c| (t - c).abs() > 0.05) || e["kind"] == "scene_change", "a cut listed as {e}");
    }
    let (w, h, _) = png_rgb(&img_path(&m, &sheets[0]));
    assert!(w <= 1568 && h <= 1568);
}

/// 640×360, 30 fps, 3 s, a camera that pans over a dull landscape: a magenta block shows for
/// two frames (40 and 41) mid-screen, and a cyan object pops in on frame 60 and stays.
const MAGENTA: [usize; 4] = [296, 150, 48, 48];
const POP: [usize; 4] = [440, 200, 40, 40];
fn glitch_video() -> &'static Path {
    static V: OnceLock<PathBuf> = OnceLock::new();
    V.get_or_init(|| {
        let p = tmp("fixture_glitch").join("glitch.mp4");
        encode(&p, 640, 360, 30, 90, |f, img| {
            for x in 0..640 {
                let k = ((x + f as usize * 3) / 23) % 5;
                let c = [[90, 100, 80], [120, 115, 95], [70, 80, 70], [140, 135, 120], [100, 95, 85]][k];
                fill(img, x, 0, 1, 260, c);
                fill(img, x, 260, 1, 100, [c[0] - 20, c[1] - 10, c[2] - 20]);
            }
            if (40..=41).contains(&f) {
                fill(img, MAGENTA[0], MAGENTA[1], MAGENTA[2], MAGENTA[3], [255, 0, 255]);
            }
            if f >= 60 {
                fill(img, POP[0], POP[1], POP[2], POP[3], [0, 210, 255]);
            }
        });
        p
    })
}

#[test]
fn gameplay_colour_flashes_and_pop_in_are_found_under_a_moving_camera() {
    let out = tmp("glitch");
    let m = json(&["analyze", s(glitch_video()), "--out", s(&out), "--profile", "gameplay", "--json"]);
    check_event_fields(&m);
    let flash = event_at(&m, MAGENTA, 1.35).unwrap_or_else(|| panic!("no magenta flash: {}", m["events"]));
    assert_eq!((flash["kind"].as_str(), flash["color"].as_str()), (Some("color_flash"), Some("magenta")));
    assert_eq!((flash["start_s"].as_f64(), flash["end_s"].as_f64()), (Some(1.333), Some(1.4)));
    let pop = event_at(&m, POP, 2.1).unwrap_or_else(|| panic!("no pop-in: {}", m["events"]));
    assert_eq!(pop["kind"], "pop_in");
    assert_eq!(pop["start_s"].as_f64(), Some(2.0));
    assert_eq!(pop["persistent"], true, "the cyan object never leaves: {pop}");
    // Both have an image with the moment before; both are among the first images to read.
    let first: Vec<&str> = m["read_first"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    for e in [flash, pop] {
        let name = e["image"].as_str().unwrap_or_else(|| panic!("no image for {e}"));
        let img = m["images"].as_array().unwrap().iter().find(|i| i["file"].as_str() == Some(name)).unwrap();
        let panels = img["panels_t_s"].as_array().unwrap_or_else(|| panic!("no before/after panels: {img}"));
        assert!(panels[0].as_f64().unwrap() < e["start_s"].as_f64().unwrap());
        assert!(first.contains(&name), "{name} not in read_first {first:?}");
    }
    // The --motion selector reports the same colour events with the same fields.
    let m = json(&["analyze", s(glitch_video()), "--out", s(&tmp("glitch_motion")), "--motion", "--json"]);
    check_event_fields(&m);
    assert_eq!(event_at(&m, MAGENTA, 1.35).map(|e| e["kind"].clone()), Some(Value::from("color_flash")), "{}", m["events"]);
}

/// 320×240: twenty frames 0.1 s apart, then sixty frames 1/30 s apart.
fn vfr_video() -> &'static Path {
    static V: OnceLock<PathBuf> = OnceLock::new();
    V.get_or_init(|| {
        let p = tmp("fixture_vfr").join("vfr.mp4");
        encode_timed(
            &p,
            320,
            240,
            30,
            80,
            |n| if n < 20 { n as f64 * 0.1 } else { 2.0 + (n - 20) as f64 / 30.0 },
            |f, img| {
                fill(img, 0, 0, 320, 240, [20, 20, 20]);
                fill(img, (f as usize * 3) % 300, 0, 12, 240, [235, 235, 235]);
            },
        );
        p
    })
}

#[test]
fn windows_are_sampled_evenly_in_time_on_a_variable_frame_rate_video() {
    let v = vfr_video();
    // Most frames are in the last second; even in time means three of four tiles before it.
    let m = json(&["sheet", s(v), "--window", "0..2.9", "--max-tiles", "4", "--out", s(&tmp("vfr_sheet")), "--json"]);
    let t: Vec<f64> = m["tiles"].as_array().unwrap().iter().map(|x| x["t_s"].as_f64().unwrap()).collect();
    assert_eq!(t.len(), 4);
    for (k, t) in t.iter().enumerate() {
        assert!((t - k as f64 * 2.9 / 3.0).abs() <= 0.1, "tile {k} at {t} s, not even in time");
    }
    let m = json(&["inspect", s(v), "--window", "0..2.9", "--max-frames", "4", "--out", s(&tmp("vfr_inspect")), "--json"]);
    let t2: Vec<f64> = m["images"].as_array().unwrap().iter().map(|x| x["t_s"].as_f64().unwrap()).collect();
    assert_eq!(t, t2, "inspect and sheet sample the same moments");
}

/// 960×540, 30 fps, 4 s: a terminal that streams 30 lines of text from frame 10 to frame 70,
/// scrolling once the screen is full, then stays still.
fn terminal_video() -> &'static Path {
    static V: OnceLock<PathBuf> = OnceLock::new();
    V.get_or_init(|| {
        let p = tmp("fixture_term").join("term.mp4");
        let lines: Vec<String> = (0..30).map(|k| format!("{k:02} the quick brown fox jumps over the lazy dog, line {k} of the answer")).collect();
        let total: usize = lines.iter().map(|l| l.len()).sum();
        encode(&p, 960, 540, 30, 120, |f, img| {
            fill(img, 0, 0, 960, 540, [24, 26, 28]);
            let shown = if f < 10 { 0 } else { (total * (f as usize - 10) / 60).min(total) };
            let (mut left, mut visible) = (shown, vec![]);
            for l in &lines {
                if left == 0 {
                    break;
                }
                let n = left.min(l.len());
                visible.push(&l[..n]);
                left -= n;
            }
            let start = visible.len().saturating_sub(20);
            for (row, l) in visible[start..].iter().enumerate() {
                retina::gen::text(img, 16, 16 + row as i32 * 25, 12.0, [220, 220, 210], l);
            }
        });
        p
    })
}

#[test]
fn a_terminal_that_streams_text_is_read_as_a_transcript_without_letter_crops() {
    let out = tmp("term");
    let m = json(&["analyze", s(terminal_video()), "--out", s(&out), "--json"]);
    assert_eq!(m["profile"], "ui");
    check_event_fields(&m);
    let sheets = m["sheets"].as_array().unwrap();
    assert!(!sheets.is_empty() && sheets.iter().all(|s| s["kind"] == "transcript"), "{sheets:?}");
    for sh in sheets {
        let (w, _, _) = png_rgb(&img_path(&m, sh));
        // Text at its own size (960 px wide), not shrunk into a tile, after a 64 px column
        // of times.
        assert_eq!(w, 64 + 960);
    }
    let screens: Vec<&Value> = m["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "screen").collect();
    // One `screen` event per transcript sheet, pointing at it.
    assert_eq!(screens.len(), sheets.len(), "{}", m["events"]);
    // The final screen stays, and it is on a sheet.
    let last = screens.last().unwrap();
    assert_eq!(last["persistent"], true, "{last}");
    assert!(last["end_s"].as_f64().unwrap() >= 3.9);
    assert!(sheets.iter().any(|s| s["file"] == last["image"]), "{last}");
    // No crop of a few letters.
    for i in m["images"].as_array().unwrap() {
        let b = arr(&i["bbox_xywh"]);
        assert!(b.is_empty() || (b[2] >= 320 && b[3] >= 120), "a letter crop: {i}");
    }
    assert!(m["tokens"]["estimated"].as_u64().unwrap() <= m["tokens"]["budget"].as_u64().unwrap());
}

#[test]
fn tests_and_runs_leave_nothing_in_the_system_temp_directory() {
    // Every fixture and output of this suite is under target/tmp.
    assert!(tmp("probe").starts_with(env!("CARGO_TARGET_TMPDIR")));
    let leaked = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(&format!("retina_cli_{}_", std::process::id())))
        .count();
    assert_eq!(leaked, 0);
    // analyze, inspect --stats-only and sheet write only where they are told to.
    let before: Vec<String> = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("retina"))
        .collect();
    json(&["inspect", s(ui_video()), "--window", "1..2", "--stats-only", "--json"]);
    json(&["sheet", s(ui_video()), "--out", s(&tmp("probe").join("x.png")), "--json"]);
    let after: Vec<String> = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("retina"))
        .collect();
    assert!(after.iter().all(|n| before.contains(n)), "new entries in the temp directory: {after:?}");
}
