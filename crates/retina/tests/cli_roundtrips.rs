//! Times and frame numbers that Retina
//! prints select the frames they describe in the commands that follow, a budget never
//! makes a valid clip impossible to analyze and the budget an error names works, `concat`
//! keeps the sound whatever the order of the clips, and other cases (edit
//! durations, Ogg Opus padding, stereo energy, the silence threshold, GIF detection).
//! Everything goes through the `retina` binary; no external program runs.

mod common;

use common::*;
use retina::media::audio::Pcm;
use retina::media::encode::{EncodeOpts, H264Writer};
use retina::util::Rgb;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn t(name: &str) -> PathBuf {
    tmp("cli_roundtrips", name)
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

fn n(v: &Value) -> u64 {
    v.as_u64().unwrap_or_else(|| panic!("not a count: {v}"))
}

fn arg(x: f64) -> String {
    format!("{x}")
}

// ---- printed times and frame numbers round-trip ----

/// A magenta block on a dark screen.
const BLOCK: [usize; 4] = [400, 200, 64, 64];

/// 640×360: a static dark screen with a few grey bars; the block shows on frames
/// `flash..flash + 2`. Frame `k` is shown at `pts(k)` seconds.
fn flash_video(path: &Path, fps: f64, frames: u32, flash: u32, pts: impl Fn(u32) -> f64) {
    let mut enc = H264Writer::new(640, 360, fps, &EncodeOpts { qp: 16, keyint: fps.round() as u32, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(640, 360);
    for k in 0..frames {
        fill(&mut img, 0, 0, 640, 360, [38, 40, 44]);
        for b in 0..4 {
            fill(&mut img, 40 + b * 150, 80, 110, 24, [70, 74, 82]);
        }
        if (flash..flash + 2).contains(&k) {
            fill(&mut img, BLOCK[0], BLOCK[1], BLOCK[2], BLOCK[3], [230, 30, 200]);
        }
        enc.push_at(&retina::media::frame::from_rgb(&img), pts(k)).unwrap();
    }
    enc.finish(path, vec![], &[]).unwrap();
}

/// The frame that `inspect --at <t>` exports.
fn frame_at_time(video: &Path, dir: &Path, t: f64) -> u64 {
    let m = json(&["inspect", s(video), "--at", &arg(t), "--crop", "0,0,32,32", "--out", s(dir), "--json"]);
    n(&m["images"][0]["frame"])
}

fn round_trip(name: &str, fps: f64, frames: u32, flash: u32, pts: impl Fn(u32) -> f64) {
    let dir = t(&format!("roundtrip_{name}"));
    let video = dir.join("v.mp4");
    flash_video(&video, fps, frames, flash, pts);
    let zoom = dir.join("zoom");
    let dur = f(&json(&["info", s(&video), "--json"])["duration_s"]);

    // 1. `inspect --stats-only` prints a time for every frame; each one, passed back as --at,
    //    must select that frame and no other.
    let stats = json(&["inspect", s(&video), "--window", &format!("0..{dur}"), "--stats-only", "--per-frame", "--json"]);
    let times: Vec<f64> = stats["frames"]["t_s"].as_array().unwrap().iter().map(f).collect();
    assert_eq!(times.len(), frames as usize, "{name}: stats measured every frame");
    let swept: Vec<usize> = (0..times.len().min(40)).chain(flash as usize - 3..flash as usize + 5).collect();
    for &k in &swept {
        assert_eq!(
            frame_at_time(&video, &zoom, times[k]),
            k as u64,
            "{name}: `inspect --at {}` (the t_s printed for frame {k}) exported another frame",
            times[k]
        );
    }
    // The frame stats singles out is the first frame of the flash, and its t_s leads back to it.
    let hit = stats["anomalies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["frame"] == flash)
        .unwrap_or_else(|| panic!("{name}: no anomaly on frame {flash}: {}", stats["anomalies"]));
    assert_eq!(frame_at_time(&video, &zoom, f(&hit["t_s"])), flash as u64, "{name}: the anomaly's t_s");

    // 2. Two printed times as a cut: start on frame k, stop before frame k + 2.
    for k in [1usize, flash as usize - 1, flash as usize, flash as usize + 1, times.len() - 3] {
        let cut = dir.join("cut.mp4");
        let m = json(&["trim", s(&video), "--start", &arg(times[k]), "--end", &arg(times[k + 2]), "-o", s(&cut), "--json"]);
        assert_eq!(
            m["frames"],
            2,
            "{name}: `trim --start {} --end {}` (the times of frames {k} and {}) must hold 2 frames: {m}",
            times[k],
            times[k + 2],
            k + 2
        );
        assert_eq!(m["frame_range"], serde_json::json!([k, k + 2]), "{name}: {m}");
    }

    // 3. The manifest of `analyze`: the event of the flash, by its printed times.
    let m = json(&["analyze", s(&video), "--out", s(&dir.join("out")), "--json"]);
    let events = m["events"].as_array().unwrap();
    let near = |e: &&Value| {
        let b = e["bbox_xywh"].as_array().map(|b| b.iter().map(|x| x.as_i64().unwrap()).collect::<Vec<_>>());
        b.is_some_and(|b| {
            b[0] < (BLOCK[0] + BLOCK[2]) as i64 && b[0] + b[2] > BLOCK[0] as i64 && b[1] < (BLOCK[1] + BLOCK[3]) as i64 && b[1] + b[3] > BLOCK[1] as i64
        }) && (f(&e["start_s"]) - times[flash as usize]).abs() < 0.002
    };
    let e = events.iter().find(near).unwrap_or_else(|| panic!("{name}: the flash is not an event: {events:?}"));
    assert_eq!(frame_at_time(&video, &zoom, f(&e["start_s"])), flash as u64, "{name}: `inspect --at <start_s>` of {e}");
    let cut = dir.join("event.mp4");
    let c = json(&["trim", s(&video), "--start", &arg(f(&e["start_s"])), "--end", &arg(f(&e["end_s"])), "-o", s(&cut), "--json"]);
    assert_eq!(c["frames"], 2, "{name}: `trim --start <start_s> --end <end_s>` of {e} must hold the 2 frames of the flash: {c}");
    // The cut shows the block on both frames.
    let src = retina::video::probe(&cut).unwrap();
    for img in retina::video::fetch_frames(&src, &[0, 1]).unwrap() {
        let p = &img.data[((BLOCK[1] + 32) * 640 + BLOCK[0] + 32) * 3..][..3];
        assert!(p[0] > 150 && p[1] < 110 && p[2] > 120, "{name}: a frame of the cut does not show the block: {p:?}");
    }

    // 4. The same span as frame numbers, exact by construction.
    assert_eq!(e["frame_range"], serde_json::json!([flash, flash + 2]), "{name}: {e}");
    let image = m["images"].as_array().unwrap().iter().find(|i| i["event"] == e["id"]).unwrap_or_else(|| panic!("{name}: no image for {e}"));
    let (pt, pf) = (image["panels_t_s"].as_array().unwrap(), image["panels_frames"].as_array().unwrap());
    assert_eq!(pt.len(), pf.len());
    for (t, fr) in pt.iter().zip(pf) {
        assert_eq!(frame_at_time(&video, &zoom, f(t)), n(fr), "{name}: panel time {t} of {image}");
    }
    assert_eq!(frame_at_time(&video, &zoom, f(&image["t_s"])), n(&image["frame"]), "{name}: {image}");
    let i = json(&["inspect", s(&video), "--frame", &flash.to_string(), "--out", s(&zoom), "--json"]);
    assert_eq!(i["images"][0]["frame"], flash);
    let i = json(&["inspect", s(&video), "--frames", &format!("{}..{}", flash - 1, flash + 3), "--out", s(&zoom), "--json"]);
    let got: Vec<u64> = i["images"].as_array().unwrap().iter().map(|x| n(&x["frame"])).collect();
    assert_eq!(got, (flash as u64 - 1..flash as u64 + 3).collect::<Vec<_>>(), "{name}: --frames is half-open: {i}");
    let st = json(&["inspect", s(&video), "--frames", &format!("{}..{}", flash - 1, flash + 3), "--stats-only", "--json"]);
    assert_eq!(st["window"]["frame_range"], serde_json::json!([flash - 1, flash + 3]));
    let sh = json(&["sheet", s(&video), "--frames", &format!("{flash}..{}", flash + 2), "--out", s(&dir.join("sheet.png")), "--json"]);
    let tiles: Vec<u64> = sh["tiles"].as_array().unwrap().iter().map(|x| n(&x["frame"])).collect();
    assert_eq!(tiles, vec![flash as u64, flash as u64 + 1], "{name}: {sh}");
    let c = json(&["trim", s(&video), "--start-frame", &flash.to_string(), "--end-frame", &(flash + 2).to_string(), "-o", s(&cut), "--json"]);
    assert_eq!((c["frames"].clone(), c["frame_range"].clone()), (serde_json::json!(2), serde_json::json!([flash, flash + 2])), "{name}: {c}");
    // The end of the video as an excluded end frame.
    let c = json(&["trim", s(&video), "--start-frame", &(frames - 3).to_string(), "--end-frame", &frames.to_string(), "-o", s(&cut), "--json"]);
    assert_eq!(c["frames"], 3, "{name}: {c}");
}

#[test]
fn printed_times_select_their_frames_at_24_fps() {
    round_trip("24", 24.0, 72, 50, |k| k as f64 / 24.0);
}

#[test]
fn printed_times_select_their_frames_at_30_fps() {
    round_trip("30", 30.0, 75, 46, |k| k as f64 / 30.0);
}

#[test]
fn printed_times_select_their_frames_at_60_fps() {
    round_trip("60", 60.0, 150, 107, |k| k as f64 / 60.0);
}

#[test]
fn printed_times_select_their_frames_at_59_94_fps() {
    round_trip("5994", 60000.0 / 1001.0, 150, 100, |k| k as f64 * 1001.0 / 60000.0);
}

#[test]
fn printed_times_select_their_frames_on_a_variable_frame_rate() {
    // Frame intervals of 20.3, 51.9 and 33.4 ms in turn.
    round_trip("vfr", 30.0, 75, 46, |k| (k / 3) as f64 * 0.1056 + [0.0, 0.0203, 0.0722][(k % 3) as usize]);
}

#[test]
fn frame_arguments_out_of_range_or_mixed_with_times_are_refused() {
    let dir = t("frame_args");
    let video = dir.join("v.mp4");
    flash_video(&video, 30.0, 30, 10, |k| k as f64 / 30.0);
    let cut = dir.join("cut.mp4");
    for args in [
        vec!["inspect", s(&video), "--frame", "30", "--json"],
        vec!["inspect", s(&video), "--frames", "5..31", "--json"],
        vec!["inspect", s(&video), "--frames", "5..5", "--json"],
        vec!["sheet", s(&video), "--frames", "40..50", "--json"],
        vec!["trim", s(&video), "--start-frame", "30", "-o", s(&cut), "--json"],
        vec!["trim", s(&video), "--start-frame", "5", "--end-frame", "5", "-o", s(&cut), "--json"],
        vec!["trim", s(&video), "--end-frame", "31", "-o", s(&cut), "--json"],
    ] {
        let (code, v) = json_any(&args);
        assert_eq!(code, Some(1), "{args:?}: {v}");
        assert!(v["error"].as_str().is_some_and(|e| e.contains("frame")), "{args:?}: {v}");
    }
    for args in [
        vec!["inspect", s(&video), "--frame", "3", "--at", "0.1", "--json"],
        vec!["inspect", s(&video), "--frames", "3..5", "--window", "0..1", "--json"],
        vec!["trim", s(&video), "--start-frame", "3", "--start", "0.1", "-o", s(&cut), "--json"],
    ] {
        let (code, v) = json_any(&args);
        assert_eq!(code, Some(2), "{args:?}: {v}");
    }
}

// ---- the budget ----

/// 320×180, 25 fps, 10 s, a ball that moves, and a 1 kHz tick every half second: one frame per
/// second of it costs 770 tokens, and its sound is 20 spans of silence and 20 of sound.
fn ticks_video(dir: &Path) -> PathBuf {
    let p = dir.join("ticks.mp4");
    let pcm = sound(10.0, |t| if t % 0.5 < 0.1 { sine(t, 1000.0, 0.5) } else { 0.0 });
    encode_av(
        &p,
        320,
        180,
        25,
        250,
        |k, img| {
            fill(img, 0, 0, 320, 180, [20, 20, 24]);
            let a = k as f64 * 0.11;
            fill(img, (150.0 + 110.0 * a.cos()) as usize, (80.0 + 60.0 * (1.7 * a).sin()) as usize, 22, 22, [235, 235, 235]);
        },
        Some(&pcm),
    );
    p
}

#[test]
fn a_clip_with_a_long_audio_list_is_analyzed_at_any_budget() {
    let dir = t("ticks");
    let video = ticks_video(&dir);
    let a = json(&["audio", s(&video), "--json"]);
    assert!(a["audio"]["silences"].as_array().unwrap().len() >= 19, "the fixture has a silence after every tick: {}", a["audio"]["silences"]);
    let info = json(&["info", s(&video), "--json"]);
    // The budget `info` announces is the one `analyze` holds itself to.
    let announced = n(&info["tokens"]["retina_budget"]);
    for budget in [None, Some("800"), Some("12000"), Some("100000")] {
        let out = dir.join(format!("out_{}", budget.unwrap_or("default")));
        let mut args = vec!["analyze", s(&video), "--out", s(&out), "--json"];
        if let Some(b) = budget {
            args.extend(["--budget-tokens", b]);
        }
        let (code, m) = json_any(&args);
        assert_eq!(code, Some(0), "analyze with budget {budget:?} must not fail: {m}");
        let tk = &m["tokens"];
        let effective = n(&tk["budget_effective"]);
        match budget {
            // A given budget is used as given, not held to the cost of one frame per second.
            Some(b) => assert_eq!((n(&tk["budget"]), effective), (b.parse().unwrap(), b.parse().unwrap()), "{tk}"),
            None => assert_eq!(effective, announced, "{tk} against info's {}", info["tokens"]),
        }
        assert!(n(&tk["estimated"]) <= effective, "{tk}");
        assert_eq!(n(&tk["estimated"]), n(&tk["images"]) + n(&tk["manifest"]), "{tk}");
        // The manifest's own text is what it says it is, to within the path allowance.
        let text = std::fs::read_to_string(out.join("manifest.json")).unwrap();
        assert!((text.len() as f64 / 3.0) < n(&tk["manifest"]) as f64 + 80.0, "{} characters against {tk}", text.len());
        // Long lists are summarised: the count, the first entries or none, and where the rest is.
        let au = &m["audio"];
        assert!(n(&au["silences_total"]) >= 19, "{au}");
        assert!(au["silences"].as_array().is_none_or(|l| l.len() <= 8), "{au}");
        assert!(au["lists"].as_str().is_some_and(|l| l.contains("retina audio")), "{au}");
        if budget == Some("100000") {
            assert!(m["sheets"].as_array().is_some_and(|l| !l.is_empty()), "a large budget buys the overview: {m}");
        }
    }
}

/// 320×180, 30 fps, 20 s, a cut every half second: 40 shots, whose list no budget drops.
fn many_cuts_video(dir: &Path) -> PathBuf {
    let p = dir.join("cuts.mp4");
    encode_av(
        &p,
        320,
        180,
        30,
        600,
        |k, img| {
            let shot = (k / 15) as usize;
            let bg = [[40, 40, 40], [210, 210, 200], [60, 110, 60], [150, 60, 50], [50, 60, 150]][shot % 5];
            let fg = [[200, 200, 200], [30, 30, 60], [230, 230, 120], [20, 20, 20], [240, 240, 240]][shot % 5];
            let period = [40, 24, 64, 32, 48][shot % 5];
            fill(img, 0, 0, 320, 180, bg);
            for y in (0..180).step_by(period) {
                for x in (0..320).step_by(period) {
                    if (x / period + y / period + shot) % 2 == 0 {
                        fill(img, x, y, period / 2, period / 2, fg);
                    }
                }
            }
            fill(img, 10 + (k as usize % 15) * 8, 150, 16, 16, [255, 255, 255]);
        },
        None,
    );
    p
}

#[test]
fn the_budget_an_error_recommends_is_one_that_works() {
    let dir = t("recommended");
    let video = many_cuts_video(&dir);
    // A budget that cannot hold the text fails, and names one that can.
    let (code, v) = json_any(&["analyze", s(&video), "--out", s(&dir.join("small")), "--budget-tokens", "800", "--json"]);
    assert_eq!(code, Some(1), "{v}");
    let err = v["error"].as_str().unwrap();
    let next = err.split("--budget-tokens ").nth(1).and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()).and_then(|d| d.parse::<u64>().ok());
    let next = next.unwrap_or_else(|| panic!("the error must name a budget to run again with: {err}"));
    assert!(next > 800, "{err}");
    assert!(!dir.join("small").join("manifest.json").exists(), "a failed run leaves no manifest");
    let (code, m) = json_any(&["analyze", s(&video), "--out", s(&dir.join("next")), "--budget-tokens", &next.to_string(), "--json"]);
    assert_eq!(code, Some(0), "the command the error recommended (--budget-tokens {next}) failed: {m}");
    assert_eq!(n(&m["tokens"]["budget_effective"]), next);
    assert!(n(&m["tokens"]["estimated"]) <= next, "{}", m["tokens"]);
    // Without a budget the clip is analyzed, even though its shot list alone is more text than
    // one frame per second of it costs.
    let (code, m) = json_any(&["analyze", s(&video), "--out", s(&dir.join("default")), "--json"]);
    assert_eq!(code, Some(0), "the default budget must not make a clip impossible: {m}");
    assert!(m["shots"].as_array().is_some_and(|l| l.len() >= 30), "the fixture has 40 shots: {}", m["shots"]);
    assert!(n(&m["tokens"]["estimated"]) <= n(&m["tokens"]["budget_effective"]), "{}", m["tokens"]);
}

// ---- concat and audio ----

/// 320×180, 24 fps, 2 s of the moving bar, with `audio` or silent.
fn clip(path: &Path, audio: Option<&Pcm>) {
    encode_av(path, 320, 180, 24, 48, bar, audio);
}

fn spans(a: &Value, key: &str) -> Vec<(f64, f64)> {
    a[key].as_array().unwrap_or_else(|| panic!("no {key}: {a}")).iter().map(|x| (f(&x[0]), f(&x[1]))).collect()
}

/// The sound of `video` is exactly the stretches `want` (to within 60 ms).
fn assert_sound(video: &Path, want: &[(f64, f64)], what: &str) {
    let a = json(&["audio", s(video), "--json"])["audio"].clone();
    let got = spans(&a, "active_segments");
    assert_eq!(got.len(), want.len(), "{what}: sound at {got:?}, expected {want:?}");
    for (g, w) in got.iter().zip(want) {
        assert!((g.0 - w.0).abs() < 0.06 && (g.1 - w.1).abs() < 0.06, "{what}: sound at {got:?}, expected {want:?}");
    }
}

#[test]
fn concat_keeps_the_sound_whatever_the_order_of_a_silent_clip() {
    let dir = t("concat_silent");
    let (title, scene) = (dir.join("title.mp4"), dir.join("scene.mp4"));
    clip(&title, None);
    clip(&scene, Some(&sound(2.0, |t| sine(t, 440.0, 0.3))));
    let pictures = frames_luma(&scene);
    for (order, want) in [
        (vec![&title, &scene], vec![(2.0, 4.0)]),
        (vec![&scene, &title], vec![(0.0, 2.0)]),
        (vec![&title, &scene, &title, &scene], vec![(2.0, 4.0), (6.0, 8.0)]),
    ] {
        let out = dir.join("joined.mp4");
        let mut args = vec!["concat"];
        args.extend(order.iter().map(|p| s(p)));
        args.extend(["-o", s(&out), "--json"]);
        let m = json(&args);
        let what = format!("concat of {} clips, sound expected at {want:?}: {m}", order.len());
        assert_eq!(m["frames"], 48 * order.len(), "{what}");
        assert!(!m["audio"].is_null(), "an input had sound and the output has no audio track, without a word: {what}");
        assert_eq!(m["audio_mode"], "flac", "{what}");
        assert!(m["notes"].to_string().contains("no audio track"), "the silent clip is named: {what}");
        assert_sound(&out, &want, &what);
        // The picture is still every frame of every clip, in order.
        let got: Vec<usize> = frames_luma(&out).iter().map(|fr| which(fr, &pictures)).collect();
        assert_eq!(got, (0..order.len()).flat_map(|_| 0..48).collect::<Vec<_>>(), "{what}");
    }
}

#[test]
fn concat_encodes_audio_it_cannot_copy_instead_of_dropping_it() {
    let dir = t("concat_encode");
    // Two tracks of different kinds: mono and stereo Opus.
    let (mono, stereo) = (dir.join("mono.mp4"), dir.join("stereo.mp4"));
    clip(&mono, Some(&sound(2.0, |t| if t < 1.0 { sine(t, 440.0, 0.3) } else { 0.0 })));
    let st = sound(2.0, |t| sine(t, 660.0, 0.3));
    clip(&stereo, Some(&Pcm { channels: 2, samples: st.samples.iter().flat_map(|x| [*x, *x]).collect(), ..st }));
    let out = dir.join("joined.mp4");
    let m = json(&["concat", s(&mono), s(&stereo), "-o", s(&out), "--json"]);
    assert_eq!((m["audio_mode"].as_str(), m["audio"]["codec"].as_str(), m["audio"]["channels"].as_u64()), (Some("flac"), Some("flac"), Some(2)), "{m}");
    assert_sound(&out, &[(0.0, 1.0), (2.0, 4.0)], "mono then stereo");

    // Vorbis from WebM cannot be copied into MP4: two copies of the same file keep their sound.
    let webm = fixture("vp8_vorbis.webm");
    let one = json(&["audio", s(&webm), "--json"])["audio"].clone();
    let m = json(&["concat", s(&webm), s(&webm), "-o", s(&out), "--json"]);
    assert_eq!((m["audio_mode"].as_str(), m["audio"]["codec"].as_str()), (Some("flac"), Some("flac")), "{m}");
    let two = json(&["audio", s(&out), "--json"])["audio"].clone();
    assert!((f(&two["duration_s"]) - f(&m["duration_s"])).abs() < 0.03, "sound as long as the picture: {two} against {m}");
    assert!((f(&two["rms_db"]) - f(&one["rms_db"])).abs() < 1.5, "as loud as the source: {} against {}", two["rms_db"], one["rms_db"]);
    assert!(f(&two["silent_pct"]) < 5.0, "{two}");
}

// ---- durations, padding and detection ----

#[test]
fn an_edit_reports_the_length_of_its_own_timeline() {
    let dir = t("edit_duration");
    let video = dir.join("v.mp4");
    clip(&video, Some(&sound(2.0, |t| sine(t, 440.0, 0.3))));
    let out = dir.join("cut.mp4");
    // 0.3 s at 24 fps ends part-way through the eighth frame.
    let m = json(&["trim", s(&video), "--start", "0", "--end", "0.3", "-o", s(&out), "--json"]);
    assert_eq!((m["frames"].as_u64(), m["end_s"].as_f64(), m["duration_s"].as_f64()), (Some(8), Some(0.3), Some(0.3)), "{m}");
    let m = json(&["trim", s(&video), "--start", "0.5", "--end", "1.0", "-o", s(&out), "--json"]);
    assert_eq!((m["frames"].as_u64(), m["duration_s"].as_f64()), (Some(12), Some(0.5)), "{m}");
}

/// Ogg's CRC-32: polynomial 0x04C11DB7, not reflected, initial value 0.
fn ogg_crc(b: &[u8]) -> u32 {
    let mut c = 0u32;
    for &x in b {
        c ^= (x as u32) << 24;
        for _ in 0..8 {
            c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
        }
    }
    c
}

/// One Ogg page holding one packet.
fn ogg_page(flags: u8, granule: i64, seq: u32, pkt: &[u8]) -> Vec<u8> {
    let mut lacing = vec![255u8; pkt.len() / 255];
    lacing.push((pkt.len() % 255) as u8);
    let mut p = b"OggS".to_vec();
    p.push(0);
    p.push(flags);
    p.extend_from_slice(&granule.to_le_bytes());
    p.extend_from_slice(&0x5245_5449u32.to_le_bytes());
    p.extend_from_slice(&seq.to_le_bytes());
    p.extend_from_slice(&[0; 4]);
    p.push(lacing.len() as u8);
    p.extend_from_slice(&lacing);
    p.extend_from_slice(pkt);
    let crc = ogg_crc(&p);
    p[22..26].copy_from_slice(&crc.to_le_bytes());
    p
}

#[test]
fn ogg_opus_ends_at_its_final_granule_position() {
    let dir = t("ogg_end");
    // 0.99 s: 47,520 samples, which is not a whole number of 20 ms packets.
    let frames = 47_520i64;
    let track = retina::media::audio::opus_track(&sound(0.99, |t| sine(t, 440.0, 0.3)), 96_000).unwrap();
    let packets: Vec<&Vec<u8>> = track
        .samples
        .iter()
        .map(|x| match &x.src {
            retina::media::mux::Src::Mem(b) => b,
            _ => panic!("expected in-memory Opus packets"),
        })
        .collect();
    let dops = track.entry.windows(4).position(|w| w == b"dOps").unwrap() + 4;
    let preskip = u16::from_be_bytes([track.entry[dops + 2], track.entry[dops + 3]]);
    assert!(packets.len() as i64 * 960 > preskip as i64 + frames, "the last packet is padded");
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, 1]);
    head.extend_from_slice(&preskip.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]);
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&6u32.to_le_bytes());
    tags.extend_from_slice(b"retina");
    tags.extend_from_slice(&0u32.to_le_bytes());
    let mut ogg = ogg_page(2, 0, 0, &head);
    ogg.extend(ogg_page(0, 0, 1, &tags));
    for (i, p) in packets.iter().enumerate() {
        let last = i + 1 == packets.len();
        // The granule position of a page is the last sample it completes; the final page
        // says where the stream ends, short of its packet's end.
        let granule = if last { preskip as i64 + frames } else { 960 * (i as i64 + 1) };
        ogg.extend(ogg_page(if last { 4 } else { 0 }, granule, i as u32 + 2, p));
    }
    let path = dir.join("tone.opus");
    std::fs::write(&path, &ogg).unwrap();
    let wav = dir.join("tone.wav");
    let a = json(&["audio", s(&path), "--wav", s(&wav), "--json"]);
    assert_eq!(a["audio"]["duration_s"], 0.99, "the padding after the final granule position is not sound: {}", a["audio"]);
    assert_eq!(std::fs::metadata(&wav).unwrap().len(), 44 + 2 * frames as u64, "{}", a["audio"]["wav"]);
}

#[test]
fn stereo_in_opposite_phase_is_loud_and_a_300_ms_gap_is_a_silence_wherever_it_starts() {
    let dir = t("audio_measure");
    // Left = x, right = -x: the mono mix is silence, the sound is not.
    let x = sound(4.0, |t| sine(t, 1000.0, 0.5));
    let write = |name: &str, right: f32| {
        let p = dir.join(name);
        retina::media::audio::write_wav(&Pcm { channels: 2, samples: x.samples.iter().flat_map(|v| [*v, right * *v]).collect(), ..x.clone() }, &p).unwrap();
        json(&["audio", s(&p), "--json"])["audio"].clone()
    };
    let (anti, left, both) = (write("anti.wav", -1.0), write("left.wav", 0.0), write("both.wav", 1.0));
    // A half-scale sine is -9.03 dBFS RMS; one silent channel of two halves the energy.
    for (a, rms, what) in [(&anti, -9.0, "opposite phase"), (&left, -12.0, "left only"), (&both, -9.0, "both")] {
        assert!((f(&a["rms_db"]) - rms).abs() <= 0.11, "{what}: rms {} dBFS, expected {rms}: {a}", a["rms_db"]);
        assert_eq!((f(&a["silent_pct"]), a["is_muted"].as_bool()), (0.0, Some(false)), "{what}: {a}");
        assert_eq!(spans(a, "active_segments"), vec![(0.0, 4.0)], "{what}");
    }
    assert!(f(&anti["mono_rms_db"]) < -60.0 && f(&both["mono_rms_db"]) > -9.2, "{anti} {both}");
    assert!(f(&left["channel_rms_db"][0]) > -9.2 && f(&left["channel_rms_db"][1]) < -100.0, "{left}");

    // Exactly 300 ms of digital silence, the default threshold, starting at different times.
    for start in [0.28, 0.4, 1.2, 2.29] {
        let p = dir.join("gap.wav");
        retina::media::audio::write_wav(&sound(4.0, |t| if t >= start - 1e-9 && t < start + 0.3 - 1e-9 { 0.0 } else { sine(t, 1000.0, 0.5) }), &p).unwrap();
        let a = json(&["audio", s(&p), "--json"])["audio"].clone();
        let got = spans(&a, "silences");
        assert_eq!(got.len(), 1, "a 300 ms silence at {start} s: {a}");
        assert!((got[0].0 - start).abs() < 0.011 && (got[0].1 - start - 0.3).abs() < 0.011, "{got:?} for {start}");
    }
}

#[test]
fn a_gif_is_named_a_gif_not_mpeg_ts() {
    let dir = t("gif");
    for magic in [&b"GIF89a"[..], b"GIF87a"] {
        let p = dir.join("picture.gif");
        let mut bytes = magic.to_vec();
        bytes.extend_from_slice(&[16, 0, 16, 0, 0x80, 0, 0, 0, 0, 0, 255, 255, 255, 0x3B]);
        std::fs::write(&p, &bytes).unwrap();
        let (code, v) = json_any(&["info", s(&p), "--json"]);
        assert_eq!(code, Some(1), "{v}");
        assert_eq!(v["unsupported"]["detected"], "gif", "{v}");
    }
    // An MPEG transport stream still is one.
    let p = dir.join("stream.ts");
    let mut ts = vec![0u8; 188 * 3];
    (0..3).for_each(|k| ts[k * 188] = 0x47);
    std::fs::write(&p, &ts).unwrap();
    let (_, v) = json_any(&["info", s(&p), "--json"]);
    assert_eq!(v["unsupported"]["detected"], "mpeg-ts", "{v}");
}
