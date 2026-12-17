//! `--repeat-details` (M05): exact copies of decoded samples, near-identical changes and the
//! stutter heuristic, apart, from `qa`, `analyze --scan full` and `inspect --stats-only`. The
//! synthetic clips are lossless VP9 generated here (every decoded sample is the one generated);
//! the expected answers come from the generator, never from the code under test.
mod common;
use common::*;
use retina::gen::repeats as g;
use retina::media::frame::Yuv;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn clip(dir: &Path, name: &str, frames: &[Yuv]) -> PathBuf {
    let p = dir.join(format!("{name}.webm"));
    g::write_webm(&p, frames, 30, None, None).unwrap();
    p
}

fn json_of(args: &[&str]) -> (i32, Value) {
    let o = run(args);
    let text = String::from_utf8_lossy(&o.stdout);
    let v = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.code().unwrap_or(-1), v)
}

fn qa(p: &Path, extra: &[&str]) -> Value {
    let mut a = vec!["qa", s(p), "--json", "--brief", "--no-audio"];
    a.extend_from_slice(extra);
    let (code, v) = json_of(&a);
    assert_eq!(code, 0, "{v}");
    v
}

fn ranges(k: &Value) -> Vec<(u64, u64)> {
    k["runs"].as_array().unwrap().iter().map(|r| (r["frame_range"][0].as_u64().unwrap(), r["frame_range"][1].as_u64().unwrap())).collect()
}

/// The decoded clip is the generated one, sample for sample (the controls rest on it).
fn assert_lossless(p: &Path, frames: &[Yuv]) {
    let (w, h) = (frames[0].w, frames[0].h);
    let out = p.with_extension("yuv");
    let o = run(&["-v", "error", "-y", "-i", s(p), "-f", "rawvideo", "-pix_fmt", "yuv420p", s(&out)]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let got = std::fs::read(&out).unwrap();
    let want: Vec<u8> = frames.iter().flat_map(|f| [f.y.clone(), f.u.clone(), f.v.clone()].concat()).collect();
    assert_eq!(got.len(), want.len(), "{w}x{h}");
    assert!(got == want, "the lossless round trip changed samples");
}

#[test]
fn mixed_clip_separates_copies_changes_and_stutter() {
    let dir = tmp("repeat_details", "mixed");
    let frames = g::mixed();
    let p = clip(&dir, "mixed", &frames);
    assert_lossless(&p, &frames);
    let legacy = qa(&p, &[]);
    let v = qa(&p, &["--repeat-details", "--repeat-search-window", "48"]);
    // The legacy answer is unchanged by the option.
    let mut without = v.clone();
    without.as_object_mut().unwrap().remove("repeat_details");
    assert_eq!(without, legacy);
    assert_eq!((legacy["repeat_runs"].clone(), legacy["repeated_frames"].clone()), (json!(3), json!(4)));
    let d = &v["repeat_details"];
    assert_eq!(d["version"], json!(1));
    assert_eq!(d["scope"], json!("full"));
    assert_eq!(d["frame_range"], json!([0, 49]));
    assert_eq!(d["motion_size"], json!([96, 64]));
    assert_eq!(d["exact_representation"]["status"], json!("native"));
    assert_eq!(
        d["adjacent_coverage"],
        json!({"eligible_pairs": 48, "compared_pairs": 48, "exact_pairs": 2, "unequal_pairs": 46, "unknown_pairs": 0, "unknown_by_reason": {}})
    );
    assert_eq!(ranges(&d["exact_adjacent"]), [(15, 17)]);
    assert_eq!(d["exact_adjacent"]["runs"][0]["previous_frame"], json!(14));
    assert_eq!(ranges(&d["near_identical"]), [(25, 26), (30, 31)]);
    assert_eq!(ranges(&d["inferred_stutter"]), [(15, 17), (25, 26), (30, 31)]);
    let r = &d["exact_recurrences"];
    assert_eq!((r["lookback_frames"].clone(), r["events_total"].clone(), r["unknown_candidates"].clone()), (json!(48), json!(1), json!(0)));
    assert_eq!((r["events"][0]["frame"].clone(), r["events"][0]["matches_frame"].clone()), (json!(35), json!(4)));
    // A 16-frame lookback does not reach frame 4: the search is finite and says so.
    let v16 = qa(&p, &["--repeat-details", "--repeat-search-window", "16"]);
    let r = &v16["repeat_details"]["exact_recurrences"];
    assert_eq!((r["lookback_frames"].clone(), r["events_total"].clone()), (json!(16), json!(0)));
    // Without a window, recurrences are not searched (not "none found").
    let v0 = qa(&p, &["--repeat-details"]);
    assert_eq!(v0["repeat_details"]["exact_recurrences"]["status"], json!("not_requested"));
}

#[test]
fn hold_movement_and_one_frame_controls() {
    let dir = tmp("repeat_details", "controls");
    let hold = clip(&dir, "hold", &g::hold());
    let d = qa(&hold, &["--repeat-details"])["repeat_details"].clone();
    assert_eq!(d["adjacent_coverage"]["exact_pairs"], json!(48));
    assert_eq!(ranges(&d["exact_adjacent"]), [(1, 49)]);
    assert_eq!((d["near_identical"]["frames_total"].clone(), d["inferred_stutter"]["frames_total"].clone()), (json!(0), json!(0)));
    let mv = clip(&dir, "movement", &g::movement());
    let d = qa(&mv, &["--repeat-details", "--repeat-search-window", "48"])["repeat_details"].clone();
    assert_eq!((d["adjacent_coverage"]["unequal_pairs"].clone(), d["adjacent_coverage"]["unknown_pairs"].clone()), (json!(48), json!(0)));
    for k in ["exact_adjacent", "near_identical", "inferred_stutter"] {
        assert_eq!(d[k]["runs_total"], json!(0), "{k}");
    }
    assert_eq!(d["exact_recurrences"]["events_total"], json!(0));
    let one = clip(&dir, "one", &g::movement()[..1]);
    let d = qa(&one, &["--repeat-details"])["repeat_details"].clone();
    assert_eq!(d["adjacent_coverage"]["eligible_pairs"], json!(0));
}

#[test]
fn qa_analyze_and_inspect_agree() {
    let dir = tmp("repeat_details", "parity");
    let p = clip(&dir, "mixed", &g::mixed());
    let q = qa(&p, &["--repeat-details", "--repeat-search-window", "48"])["repeat_details"].clone();
    let out = dir.join("an");
    let (code, a) =
        json_of(&["analyze", s(&p), "--scan", "full", "--profile", "general", "--out", s(&out), "--json", "--repeat-details", "--repeat-search-window", "48"]);
    assert_eq!(code, 0, "{a}");
    assert_eq!(a["repeat_details"], q);
    let manifest: Value = serde_json::from_slice(&std::fs::read(out.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["repeat_details"], q);
    let (code, b) = json_of(&[
        "analyze",
        s(&p),
        "--scan",
        "full",
        "--profile",
        "general",
        "--out",
        s(&dir.join("anb")),
        "--json",
        "--brief",
        "--repeat-details",
        "--repeat-search-window",
        "48",
    ]);
    assert_eq!(code, 0);
    assert_eq!(b["repeat_details"], q);
    let (code, i) = json_of(&["inspect", s(&p), "--frames", "0..49", "--stats-only", "--json", "--repeat-details", "--repeat-search-window", "48"]);
    assert_eq!(code, 0, "{i}");
    assert_eq!(i["repeat_details"], q);
    // The legacy outputs are what they were: analyze's stutters, inspect's luma repeats.
    let (_, a0) = json_of(&["analyze", s(&p), "--scan", "full", "--profile", "general", "--out", s(&dir.join("an0")), "--json"]);
    assert_eq!(a0["stutters"], a["stutters"]);
    assert_eq!(a0["stutter_totals"], json!({"runs": 3, "frames": 4}));
    assert!(a0.get("repeat_details").is_none());
    let (_, i0) = json_of(&["inspect", s(&p), "--frames", "0..49", "--stats-only", "--json"]);
    assert_eq!(i0["repeats"], i["repeats"]);
    assert_eq!(i0["repeats"].as_array().unwrap().len(), 4, "inspect's luma-only heuristic also flags the chroma change at 21");
}

#[test]
fn an_offset_window_keeps_absolute_ids() {
    let dir = tmp("repeat_details", "window");
    let p = clip(&dir, "mixed", &g::mixed());
    let (code, i) = json_of(&["inspect", s(&p), "--frames", "20..40", "--stats-only", "--json", "--repeat-details", "--repeat-search-window", "48"]);
    assert_eq!(code, 0, "{i}");
    let d = &i["repeat_details"];
    assert_eq!(d["scope"], json!("window"));
    assert_eq!(d["frame_range"], json!([20, 40]));
    assert_eq!(d["context_frames"], json!([0, 49]));
    assert_eq!(d["adjacent_coverage"]["eligible_pairs"], json!(20));
    assert_eq!(ranges(&d["near_identical"]), [(25, 26), (30, 31)]);
    assert_eq!(ranges(&d["inferred_stutter"]), [(25, 26), (30, 31)]);
    assert_eq!(d["exact_adjacent"]["runs_total"], json!(0));
    assert_eq!(d["exact_recurrences"]["events"][0], json!({"frame": 35, "matches_frame": 4, "t_s": 1.167, "matches_t_s": 0.133}));
    // A window that cuts the copies clips the run and says so.
    let (_, i) = json_of(&["inspect", s(&p), "--frames", "16..30", "--stats-only", "--json", "--repeat-details"]);
    let r = &i["repeat_details"]["exact_adjacent"]["runs"][0];
    assert_eq!((r["frame_range"].clone(), r["clipped"].clone()), (json!([16, 17]), json!(true)));
}

/// More than 20 runs: uncapped totals, listings in order, every event in the NDJSON file, the
/// same object in normal and brief QA.
#[test]
fn long_listings_stay_bounded_and_complete() {
    let dir = tmp("repeat_details", "many");
    // 150 frames; every fifth frame repeats the one before: 30 one-frame runs.
    let frames: Vec<Yuv> = (0..150).map(|i| g::bar(if i % 5 == 4 { i - 1 } else { i }, 96, 64)).collect();
    let p = clip(&dir, "many", &frames);
    let events = dir.join("events.ndjson");
    let b = qa(&p, &["--repeat-details", "--repeat-events", s(&events)]);
    let d = &b["repeat_details"]["exact_adjacent"];
    assert_eq!((d["runs_total"].clone(), d["frames_total"].clone(), d["runs_omitted"].clone()), (json!(30), json!(30), json!(10)));
    let listed = ranges(d);
    assert_eq!(listed.len(), 20);
    assert_eq!(listed[0], (4, 5));
    assert!(listed.windows(2).all(|w| w[0].0 < w[1].0));
    let lines: Vec<Value> = std::fs::read_to_string(&events).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let exact: Vec<&Value> = lines.iter().filter(|l| l["kind"] == "exact_adjacent").collect();
    assert_eq!(exact.len(), 30);
    assert_eq!(exact[29]["frame_range"], json!([149, 150]));
    let (code, full) = json_of(&["qa", s(&p), "--json", "--no-audio", "--repeat-details"]);
    assert_eq!(code, 0);
    assert_eq!(full["repeat_details"], b["repeat_details"]);
    // Legacy QA keys and counts are untouched.
    assert_eq!(full["video"]["repeat_runs"], b["repeat_runs"]);
    let text = run(&["qa", s(&p), "--no-audio", "--repeat-details"]);
    let t = String::from_utf8_lossy(&text.stdout);
    assert!(t.contains("exact adjacent copies: 30 frames in 30 runs"), "{t}");
    assert!(t.contains("(+10 more)"), "{t}");
}

/// A long hold between moving stretches and a hold through the end: exact runs, the legacy
/// freeze warning (its own rules) and the canonical stutter runs equal to QA's legacy ones.
#[test]
fn long_holds_and_holds_through_the_end() {
    let dir = tmp("repeat_details", "holds");
    let frames: Vec<Yuv> = (0..100).map(|i| g::bar(if (30..70).contains(&i) { 29 } else { i }, 96, 64)).collect();
    let p = clip(&dir, "hold_mid", &frames);
    let v = qa(&p, &["--repeat-details"]);
    let d = &v["repeat_details"];
    assert_eq!(ranges(&d["exact_adjacent"]), [(30, 70)]);
    assert!(v["warn"].as_array().unwrap().iter().any(|w| w[0] == "freeze"), "{v}");
    let legacy: Vec<(u64, u64)> = v["repeat_frames"].as_array().unwrap().iter().map(|r| (r[0].as_u64().unwrap(), r[1].as_u64().unwrap())).collect();
    assert_eq!(ranges(&d["inferred_stutter"]), legacy);
    let frames: Vec<Yuv> = (0..60).map(|i| g::bar(i.min(35), 96, 64)).collect();
    let p = clip(&dir, "hold_end", &frames);
    let v = qa(&p, &["--repeat-details"]);
    let d = &v["repeat_details"];
    assert_eq!(ranges(&d["exact_adjacent"]), [(36, 60)]);
    let legacy: Vec<(u64, u64)> = v["repeat_frames"].as_array().unwrap().iter().map(|r| (r[0].as_u64().unwrap(), r[1].as_u64().unwrap())).collect();
    assert_eq!(ranges(&d["inferred_stutter"]), legacy);
}

/// Changes a downscaled or converted view cannot see: native comparison still sees them.
#[test]
fn native_samples_decide_equality() {
    let dir = tmp("repeat_details", "native");
    // A tall picture analysed at 480 rows: one luma sample +1 averages away.
    let (w, h) = (32, 960);
    let base: Vec<Yuv> = (0..20).map(|i| g::bar(i.min(10), w, h)).collect();
    let mut frames = base.clone();
    frames[15].y[w * 500 + 7] ^= 1;
    let p = clip(&dir, "fine", &frames);
    assert_lossless(&p, &frames);
    let d = qa(&p, &["--repeat-details"])["repeat_details"].clone();
    assert_eq!(d["motion_size"], json!([16, 480]));
    // 11..15 and 17..20 copy; 15 and 16 differ from their predecessors by one sample.
    assert_eq!(ranges(&d["exact_adjacent"]), [(11, 15), (17, 20)]);
    assert_eq!(ranges(&d["near_identical"]), [(15, 17)]);
    // Alpha only: the colour planes are equal, the alpha planes are not.
    let frames = vec![g::bar(0, 96, 64); 6];
    let alpha: Vec<Vec<u8>> = (0..6).map(|i| vec![if i == 3 { 200 } else { 255 }; 96 * 64]).collect();
    let p = dir.join("alpha.webm");
    g::write_webm(&p, &frames, 30, Some(&alpha), None).unwrap();
    let d = qa(&p, &["--repeat-details"])["repeat_details"].clone();
    assert_eq!(d["exact_representation"]["alpha"], json!(true));
    assert_eq!(ranges(&d["exact_adjacent"]), [(1, 3), (5, 6)]);
    assert_eq!(d["adjacent_coverage"]["unequal_pairs"], json!(2));
}

/// Real fixtures: 10-bit samples are compared as decoded, 4:4:4 converted to 4:2:0 cannot prove
/// equality, a resolution change is a layout change, reordered decoding keeps display ids.
#[test]
fn decoder_domains_are_reported() {
    let fx = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let d = qa(&fx.join("hevc10_blur.mp4"), &["--repeat-details"])["repeat_details"].clone();
    assert_eq!((d["exact_representation"]["status"].clone(), d["exact_representation"]["bit_depth"].clone()), (json!("native"), json!(10)));
    let d = qa(&fx.join("vp9_444_10bit.webm"), &["--repeat-details"])["repeat_details"].clone();
    assert_eq!(d["exact_representation"]["status"], json!("derived: chroma_converted_to_420"));
    assert_eq!(d["adjacent_coverage"]["exact_pairs"], json!(0));
    let d = qa(&fx.join("hevc_reschange_hev1.mp4"), &["--repeat-details"])["repeat_details"].clone();
    assert!(d["adjacent_coverage"]["unknown_by_reason"]["layout_mismatch"].as_u64().unwrap_or(0) >= 1, "{d}");
    let v = qa(&fx.join("hevc_open_gop.mp4"), &["--repeat-details"]);
    let d = &v["repeat_details"];
    let n = d["frame_range"][1].as_u64().unwrap();
    assert_eq!(d["adjacent_coverage"]["eligible_pairs"].as_u64().unwrap(), n - 1);
    assert_eq!(d["adjacent_coverage"]["unknown_pairs"], json!(0), "{d}");
}

/// Variable spacing, a nonzero start and frames closer than a millisecond keep their ids.
#[test]
fn vfr_and_offsets_keep_frame_ids() {
    use retina::media::encode::{EncodeOpts, H264Writer};
    use retina::media::mux;
    let dir = tmp("repeat_details", "vfr");
    let mut enc = H264Writer::new(64, 48, 30.0, &EncodeOpts { qp: 18, keyint: 30, screen: false, bt709: false }).unwrap();
    let mut img = retina::util::Rgb::new(64, 48);
    for f in 0..12u32 {
        let k = if (4..7).contains(&f) { 3 } else { f };
        fill(&mut img, 0, 0, 64, 48, [60, 64, 70]);
        fill(&mut img, (k as usize * 4) % 52, 0, 12, 48, [235, 235, 235]);
        enc.push_rgb(&img).unwrap();
    }
    let mut t = enc.into_track().unwrap();
    t.timescale = 90_000;
    // 1/60, 1/30, 0.4 ms (two frames in one millisecond) and 0.1 s spacing.
    let durs = [1500u32, 3000, 36, 3000, 9000, 1500, 3000, 3000, 1500, 3000, 3000, 3000];
    for (s, d) in t.samples.iter_mut().zip(durs) {
        s.duration = d;
    }
    let total: u64 = t.samples.iter().map(|s| s.duration as u64).sum();
    t.edits = vec![(mux::ticks(0.25), -1), (mux::ticks(total as f64 / 90_000.0), 0)];
    let p = dir.join("vfr.mp4");
    mux::write(&p, &[t], &[]).unwrap();
    let d = qa(&p, &["--repeat-details"])["repeat_details"].clone();
    assert_eq!(ranges(&d["exact_adjacent"]), [(4, 7)]);
    let r = &d["exact_adjacent"]["runs"][0];
    // Seconds from the first frame on the stored timestamps: frame 4 at (1500+3000+36+3000)/90000.
    assert_eq!((r["start_s"].clone(), r["end_s"].clone()), (json!(0.083733333), json!(0.233733333)));
    assert_eq!(d["frame_range"], json!([0, 12]));
}

#[test]
fn defaults_and_usage_are_unchanged() {
    let dir = tmp("repeat_details", "usage");
    let p = clip(&dir, "mixed", &g::mixed());
    let o = run(&["qa", s(&p), "--json", "--repeat-search-window", "4"]);
    assert_eq!(o.status.code(), Some(2), "the window needs --repeat-details");
    let o = run(&["inspect", s(&p), "--frames", "0..10", "--repeat-details", "--json"]);
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stdout));
    let o = run(&["analyze", s(&p), "--scan", "keys", "--out", s(&dir.join("k")), "--json", "--repeat-details"]);
    assert_eq!(o.status.code(), Some(1));
    let o = run(&["qa", s(&p), "--json", "--repeat-details", "--repeat-events", s(&p)]);
    assert_eq!(o.status.code(), Some(2), "the event file cannot be the input (a usage error)");
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["usage"], json!(true));
    let (code, v) = json_of(&["qa", s(&p), "--json", "--no-audio"]);
    assert_eq!(code, 0);
    assert!(v.get("repeat_details").is_none());
    assert_eq!(v["video"]["repeat_runs"], json!(3));
}
