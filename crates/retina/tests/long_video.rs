//! Long videos (field report, 2026-12-13): `analyze` spent ~6 minutes on a 52-minute talk and
//! its default budget showed none of the four contact sheets ("0 of 4 contact sheets fit the
//! budget", one keyframe instead), and `info --json` listed ~325 silences and as many active
//! spans inline. Here a 32-minute talk made with Retina's own encoders: a speaker who sways
//! beside a slide that changes every 25 s, a key frame every 5 s, and speech (4.2 s of sound,
//! 1.7 s of silence, 325 times). `long_dev_footage_*` runs the same checks on a dev clip
//! played seven times (33 minutes of 4K VP9) where the footage has been fetched.

mod common;

use common::*;
use retina::media::encode::{EncodeOpts, H264Writer};
use retina::media::mux::MOVIE_TIMESCALE;
use retina::util::Rgb;
use serde_json::Value;
use std::path::{Path, PathBuf};

const W: usize = 320;
const H: usize = 180;
const FPS: u32 = 4;
const SECONDS: u32 = 32 * 60;
const SLIDE_S: u32 = 25;
const SPEECH_RATE: u32 = 8000;

fn t(name: &str) -> PathBuf {
    tmp("long_video", name)
}

fn n(v: &Value) -> u64 {
    v.as_u64().unwrap_or_else(|| panic!("not a count: {v}"))
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

/// Speech: sound for the first 4.2 s of every 5.9 s.
fn speaking(t: f64) -> bool {
    t % 5.9 < 4.2
}

/// Slide `k`: a background of its own and lines of "text" of its own lengths.
fn draw(frame: u32, img: &mut Rgb) {
    let k = (frame / FPS / SLIDE_S) as usize;
    let bg = [[236, 236, 228], [30, 40, 70], [250, 245, 210], [40, 70, 50], [220, 225, 240]][k % 5];
    let ink = if bg[0] > 128 { [30, 30, 40] } else { [235, 235, 235] };
    fill(img, 0, 0, W, H, bg);
    fill(img, 16, 14, 40 + (k * 37) % 160, 14, ink);
    for line in 0..5 {
        fill(img, 24, 44 + line * 22, 60 + (k * 53 + line * 71) % 150, 8, ink);
    }
    // The speaker: a head and shoulders that sway by a few pixels.
    let sway = ((frame as f64 * 0.7).sin() * 3.0).round() as i64;
    let x = (250 + sway) as usize;
    fill(img, x, 60, 36, 40, [205, 160, 130]);
    fill(img, x - 14, 100, 64, 80, [60, 60, 90]);
}

fn long_talk(dir: &Path) -> PathBuf {
    let p = dir.join("talk32.mp4");
    let mut enc = H264Writer::new(W, H, FPS as f64, &EncodeOpts { qp: 24, keyint: 5 * FPS, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(W, H);
    for fr in 0..SECONDS * FPS {
        draw(fr, &mut img);
        enc.push_rgb(&img).unwrap();
    }
    let frames = (SECONDS * SPEECH_RATE) as usize;
    let fill_speech = |first: usize, count: usize, out: &mut Vec<f32>| {
        out.extend((first..first + count).map(|i| {
            let t = i as f64 / SPEECH_RATE as f64;
            if speaking(t) {
                sine(t, 220.0, 0.3)
            } else {
                0.0
            }
        }))
    };
    let track = retina::media::flac::track_from(frames, 1, SPEECH_RATE, 16, SECONDS as u64 * MOVIE_TIMESCALE as u64, &fill_speech).unwrap();
    enc.finish(&p, vec![track], &[]).unwrap();
    p
}

fn tiles_t(m: &Value) -> Vec<f64> {
    m["sheets"].as_array().unwrap().iter().flat_map(|s| s["tiles_t_s"].as_array().unwrap().iter().map(f)).collect()
}

/// The budget a note names, from "`--budget-tokens N`".
fn named_budget(m: &Value) -> Option<u64> {
    m["notes"]
        .as_array()?
        .iter()
        .filter_map(|n| n.as_str())
        .find_map(|n| n.split("--budget-tokens ").nth(1)?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
}

/// The audio summary: counts, the silent share, the longest silences, and every span on request.
fn check_audio_summary(a: &Value, what: &str) {
    assert!(n(&a["silences_total"]) >= 320, "{what}: {a}");
    assert!(n(&a["active_segments_total"]) >= 320, "{what}: {a}");
    assert!(a["silences"].as_array().unwrap().len() <= 8, "{what}: {a}");
    assert!(a["active_segments"].as_array().unwrap().len() <= 8, "{what}: {a}");
    assert!((f(&a["silent_pct"]) - 100.0 * 1.7 / 5.9).abs() < 2.0, "{what}: {a}");
    assert!((f(&a["longest_silence_s"]) - 1.7).abs() < 0.1, "{what}: {a}");
    assert!(a["lists"].as_str().is_some_and(|l| l.contains("retina audio")), "{what}: {a}");
}

#[test]
fn a_long_talk_is_read_at_key_frames_inside_the_default_budget() {
    let dir = t("default");
    let video = long_talk(&dir);

    // info: a summary of the sound by default, every span on request.
    let out = run(&["info", s(&video), "--json"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.stdout.len() < 6000, "info --json printed {} bytes", out.stdout.len());
    let info: Value = serde_json::from_slice(&out.stdout).unwrap();
    check_audio_summary(&info["audio"], "info");
    let all = json(&["info", s(&video), "--json", "--audio-lists"]);
    assert_eq!(all["audio"]["silences"].as_array().unwrap().len() as u64, n(&info["audio"]["silences_total"]));
    assert_eq!(all["audio"]["active_segments"].as_array().unwrap().len() as u64, n(&info["audio"]["active_segments_total"]));

    // analyze: key frames only, every sheet within the default budget.
    let m = json(&["analyze", s(&video), "--out", s(&dir.join("out")), "--json"]);
    assert_eq!(m["selector"], "keyframes", "{}", m["summary"]);
    let read: u64 = m["summary"].as_str().unwrap().split("Read at ").nth(1).and_then(|r| r.split(' ').next()).and_then(|x| x.parse().ok()).unwrap();
    assert!((380..=400).contains(&read), "one frame every 5 s of 32 minutes, not {read}: {}", m["summary"]);
    // The 76 slide changes are changes; the speaker's sway is not.
    assert!(m["summary"].as_str().unwrap().contains("changed between 76 of"), "{}", m["summary"]);
    let tk = &m["tokens"];
    assert!(n(&tk["estimated"]) <= n(&tk["budget_effective"]), "{tk}");
    assert_eq!(n(&tk["budget_effective"]), 12000, "{tk}");
    let tiles = tiles_t(&m);
    assert_eq!(tiles.len(), 64, "four sheets of sixteen: {}", m["sheets"]);
    for sheet in m["sheets"].as_array().unwrap() {
        assert!(dir.join("out").join(sheet["file"].as_str().unwrap()).exists(), "{sheet}");
    }
    // Spread over the whole talk: no two tiles in the same 25 s slide, and no gap over a minute.
    let slides: std::collections::BTreeSet<u64> = tiles.iter().map(|t| (*t / SLIDE_S as f64) as u64).collect();
    assert_eq!(slides.len(), tiles.len(), "tiles at {tiles:?}");
    assert!(tiles[0] < 60.0 && tiles[tiles.len() - 1] > SECONDS as f64 - 60.0, "{tiles:?}");
    assert!(tiles.windows(2).all(|w| w[1] - w[0] < 60.0), "{tiles:?}");
    assert!(m["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("--scan full")), "{}", m["notes"]);
    check_audio_summary(&m["audio"], "analyze");

    // A tight budget still gets an overview: one smaller sheet, and a note naming the budget
    // that shows every tile, which does.
    let small = json(&["analyze", s(&video), "--out", s(&dir.join("small")), "--json", "--budget-tokens", "1500"]);
    assert_eq!(small["sheets"].as_array().unwrap().len(), 1, "{}", small["sheets"]);
    let few = tiles_t(&small).len();
    assert!((4..64).contains(&few), "{}", small["sheets"]);
    assert!(n(&small["tokens"]["estimated"]) <= 1500, "{}", small["tokens"]);
    let b = named_budget(&small).unwrap_or_else(|| panic!("no budget named: {}", small["notes"]));
    let named = json(&["analyze", s(&video), "--out", s(&dir.join("named")), "--json", "--budget-tokens", &b.to_string()]);
    assert_eq!(tiles_t(&named).len(), 64, "--budget-tokens {b}: {}", named["sheets"]);
}

#[test]
fn a_long_talk_read_in_full_keeps_a_sheet_whatever_the_budget() {
    let dir = t("full");
    let video = long_talk(&dir);
    // 77 slides are 77 shots: at a tight budget their list leaves for shots.json and the
    // overview is never dropped (the field report: "0 of 4 contact sheets fit the budget").
    for budget in ["1500", "3000", "6000"] {
        let out = dir.join(format!("b{budget}"));
        let m = json(&["analyze", s(&video), "--out", s(&out), "--json", "--scan", "full", "--budget-tokens", budget]);
        assert_ne!(m["selector"], "keyframes");
        assert!(!m["sheets"].as_array().unwrap().is_empty(), "budget {budget}: no sheet: {}", m["notes"]);
        assert!(m["images"].as_array().unwrap().iter().all(|i| i["kind"] != "keyframe"), "budget {budget}: {}", m["images"]);
        assert!(n(&m["tokens"]["estimated"]) <= budget.parse().unwrap(), "{}", m["tokens"]);
        if m["shots_file"] == "shots.json" {
            let list: Value = serde_json::from_slice(&std::fs::read(out.join("shots.json")).unwrap()).unwrap();
            assert_eq!(list.as_array().unwrap().len() as u64, n(&m["shots_total"]));
            assert!(m["shots"].is_null());
        }
        if tiles_t(&m).len() < 64 {
            let b = named_budget(&m).unwrap_or_else(|| panic!("budget {budget}: no budget named: {}", m["notes"]));
            assert!(b > budget.parse().unwrap());
        }
    }
    let m = json(&["analyze", s(&video), "--out", s(&dir.join("b1500")), "--json", "--scan", "full", "--budget-tokens", "1500"]);
    assert_eq!(m["shots_file"], "shots.json", "{}", m["notes"]);
    assert!(n(&m["shots_total"]) >= 70, "{}", m["shots_total"]);
}

/// The dev clip `o95i0rBLUsI` (4K VP9, 284 s, a dev clip of `bench/footage.json`) played seven
/// times by stream copy: 33 minutes. Needs the footage (`RETINA_FOOTAGE`, or `bench/footage`).
#[test]
#[ignore = "dev footage, about a minute: RETINA_FOOTAGE=<dir> cargo test --release --test long_video -- --ignored"]
fn long_dev_footage_is_read_at_key_frames_inside_the_default_budget() {
    let clip = std::env::var_os("RETINA_FOOTAGE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bench/footage"))
        .join("o95i0rBLUsI.webm");
    if !clip.exists() {
        eprintln!("{} not fetched: skipped", clip.display());
        return;
    }
    let dir = t("dev");
    let list = dir.join("list.txt");
    std::fs::write(&list, format!("file '{}'\n", clip.canonicalize().unwrap().display()).repeat(7)).unwrap();
    let video = dir.join("o95x7.mp4");
    let out = run(&["-v", "error", "-y", "-f", "concat", "-safe", "0", "-i", s(&list), "-c", "copy", s(&video)]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let info = json(&["info", s(&video), "--json"]);
    assert!(f(&info["duration_s"]) >= 30.0 * 60.0, "{}", info["duration_s"]);
    let t0 = std::time::Instant::now();
    let m = json(&["analyze", s(&video), "--out", s(&dir.join("out")), "--json"]);
    let secs = t0.elapsed().as_secs_f64();
    assert_eq!(m["selector"], "keyframes");
    assert_eq!(tiles_t(&m).len(), 64, "{}", m["sheets"]);
    assert!(n(&m["tokens"]["estimated"]) <= n(&m["tokens"]["budget_effective"]), "{}", m["tokens"]);
    // Every frame of it is 99,260 4K pictures, minutes of decoding; its key frames are seconds.
    assert!(secs < 120.0, "analyze took {secs:.0} s");
}
