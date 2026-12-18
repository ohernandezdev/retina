//! Retina Motion RM-04: `retina motion track` on the synthetic controls (`motion-rm04`). The
//! truth the renderer exports to `labels/` is read here, after the runs; no session references
//! it and no command reads it. Every fixture is generated here.
mod common;
use common::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The development set (seed 1), generated once for every test in this file.
fn set() -> &'static (PathBuf, Value) {
    static SET: OnceLock<(PathBuf, Value)> = OnceLock::new();
    SET.get_or_init(|| {
        let dir = tmp("motion_track", "set");
        let index = retina::motion::rm04::write_some_seed(&dir, 1, |_| true).unwrap();
        (dir, index)
    })
}

fn json_run(args: &[&str]) -> (i32, Value) {
    let o = run(args);
    let text = String::from_utf8_lossy(&o.stdout);
    let v = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.code().unwrap_or(-1), v)
}

fn track(input: &Path, extra: &[&str]) -> (i32, Value) {
    let mut a = vec!["motion", "track", s(input), "--json"];
    a.extend_from_slice(extra);
    json_run(&a)
}

/// Runs one scene as the index says (its session and region ids); returns the report.
fn run_case(name: &str) -> Value {
    let (root, index) = set();
    let c = index["cases"].as_array().unwrap().iter().find(|c| c["case"] == name).unwrap_or_else(|| panic!("no case {name}"));
    let cli: Vec<&str> = c["cli"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    let (code, r) = track(&root.join(c["input"].as_str().unwrap()), &cli);
    assert_eq!(code, 0, "{name}: {r}");
    r
}

/// Scored candidates as (class, scope or region, first frame).
fn candidates(r: &Value) -> Vec<(String, String, u64)> {
    r["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["status"] == "candidate")
        .map(|e| (e["class"].as_str().unwrap().to_string(), e["region"].as_str().unwrap_or("picture").to_string(), e["frames"][0].as_u64().unwrap()))
        .collect()
}

fn strip(mut r: Value) -> Value {
    r["method"]["seconds"] = Value::Null;
    r
}

/// Each kind of discontinuity is found once, at its frame and on its region, and nothing else is
/// claimed; the distractors (a pause in an interrupted reversal, a bounce, an overshoot, a still
/// title, a fade, a smooth growth, a pan, a dissolve, a hard cut) claim nothing.
#[test]
fn discontinuities_are_found_once_and_distractors_claim_nothing() {
    let want: &[(&str, &[(&str, &str, u64)])] = &[
        ("gap-1f", &[("transient_gap", "r1", 24)]),
        ("gap-1f-fade", &[("transient_gap", "r1", 24)]),
        ("reversal-jump", &[("position_jump", "r1", 21)]),
        ("pos-jump", &[("position_jump", "r1", 24)]),
        ("rate60-jump", &[("position_jump", "r1", 48)]),
        ("vfr-jump", &[("position_jump", "r1", 24)]),
        ("camera-pan-jump", &[("position_jump", "r1", 24)]),
        ("camera-jump", &[("position_jump", "picture", 24)]),
        ("scale-step-fade", &[("scale_jump", "r1", 24)]),
        ("flash-region-dark", &[("flash", "r1", 24)]),
        ("flash-global-bright", &[("flash", "picture", 24)]),
        ("disappear-reappear", &[("disappearance", "r1", 16), ("reappearance", "r1", 30)]),
        ("title-change", &[("content_change", "r1", 24)]),
        ("cut-same-layout", &[("cut", "picture", 24)]),
        ("dissolve-moving", &[("dissolve", "picture", 18)]),
        ("timing-gap", &[("timing_gap", "picture", 20)]),
        ("reversal-pause", &[]),
        ("bounce", &[]),
        ("overshoot", &[]),
        ("title-still", &[]),
        ("overlay-fade-ok", &[]),
        ("scale-smooth", &[]),
        ("camera-pan", &[]),
        ("hold-planned", &[]),
        ("layer-sync", &[]),
        ("competing-panel", &[]),
    ];
    let mut bad = vec![];
    for (name, events) in want {
        let r = run_case(name);
        let got = candidates(&r);
        let want: Vec<(String, String, u64)> = events.iter().map(|(c, g, f)| (c.to_string(), g.to_string(), *f)).collect();
        if got != want {
            bad.push(format!("{name}: got {got:?}, want {want:?}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A flash names its direction, a global one blames no region, and a scale step under a fade is
/// the region's.
#[test]
fn flashes_and_steps_carry_their_evidence() {
    let r = run_case("flash-global-dark");
    let e = r["events"].as_array().unwrap().iter().find(|e| e["class"] == "flash").unwrap();
    assert_eq!((e["scope"].as_str(), e["direction"].as_str(), e["box"].is_null()), (Some("global"), Some("darker"), true), "{e}");
    let r = run_case("flash-region-bright");
    let e = r["events"].as_array().unwrap().iter().find(|e| e["class"] == "flash").unwrap();
    assert_eq!((e["region"].as_str(), e["direction"].as_str()), (Some("r1"), Some("brighter")), "{e}");
    assert!(e["evidence"]["contrast_excursion_luma"].as_f64().unwrap() > 30.0, "{e}");
    assert!(e["pts_s"][0].as_f64().unwrap() > 0.79 && e["pts_s"][0].as_f64().unwrap() < 0.81, "{e}");
    // Interpretations are hypotheses, kept apart from the evidence.
    assert!(e["interpretations"].as_array().unwrap().len() >= 2);
}

/// Tracks break at every loss and every cut; nothing is filled in across a blind interval; a
/// region is taken up again only where its identity is observable.
#[test]
fn tracks_break_and_never_cross_a_blind_interval() {
    let pieces = |r: &Value| -> Vec<(u64, u64, String)> {
        r["tracks"]["r1"]["pieces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p["from"].as_u64().unwrap(), p["to"].as_u64().unwrap(), p["start"]["reason"].as_str().unwrap().to_string()))
            .collect()
    };
    let r = run_case("disappear-reappear");
    assert_eq!(pieces(&r), [(0, 15, "given".to_string()), (30, 47, "reacquired".to_string())]);
    for o in r["tracks"]["r1"]["observations"].as_array().unwrap() {
        let k = o["pos"].as_u64().unwrap();
        if (16..30).contains(&k) {
            assert_eq!(o["state"], "hidden", "{o}");
            assert!(o["centre_px"].is_null() && o["velocity_px_s"].is_null(), "{o}");
        }
    }
    // After a cut the track ends for good, even with an identical card on screen.
    let r = run_case("cut-same-layout");
    let p = pieces(&r);
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(p[0].1 < 24);
    assert!(r["tracks"]["r1"]["observations"].as_array().unwrap().iter().filter(|o| o["pos"].as_u64().unwrap() >= 24).all(|o| o["state"] == "ended"));
    // An identical card in view: the return is undetermined, never a reacquisition.
    let r = run_case("competing-twin");
    assert!(pieces(&r).iter().all(|p| p.2 == "given"), "{:?}", pieces(&r));
    let u = r["undetermined"].as_array().unwrap();
    assert!(u.iter().any(|e| e["class"] == "reappearance" && e["frames"][0] == 30), "{u:?}");
    assert!(!candidates(&r).iter().any(|c| c.0 == "reappearance"));
    // A timing gap breaks the track without an event of the region.
    let r = run_case("timing-gap");
    let p = pieces(&r);
    assert_eq!(p.len(), 2, "{p:?}");
    assert_eq!(p[1].0, 20);
    // Velocities use the stored timestamps: about 90 px/s on either side of the gap.
    for o in r["tracks"]["r1"]["observations"].as_array().unwrap() {
        if let Some(v) = o["velocity_px_s"].as_array() {
            assert!((v[0].as_f64().unwrap() - 90.0).abs() < 6.0, "{o}");
        }
    }
}

/// The lag between a label and its card, at 30 and 60 frames per second, and none when they move
/// together.
#[test]
fn layer_lags_are_measured_in_frames_and_seconds() {
    for (name, fps) in [("layer-delay", 30.0), ("layer-delay-60", 60.0)] {
        let r = run_case(name);
        let row = &r["layer_timing"][0];
        assert_eq!((row["status"].as_str(), row["leader"].as_str(), row["follower"].as_str()), (Some("lag"), Some("r1"), Some("r2")), "{row}");
        let lag = row["lag_frames"].as_f64().unwrap();
        assert!((lag - 2.0).abs() < 0.3, "{row}");
        assert!((row["lag_s"].as_f64().unwrap() - 2.0 / fps).abs() < 0.3 / fps + 0.002, "{row}");
    }
    let r = run_case("layer-sync");
    assert_eq!(r["layer_timing"][0]["status"], "in_step", "{}", r["layer_timing"]);
}

/// With two anchors a jump is given to the run of the region's object that certainly overlaps
/// it; without them nothing is; two overlapping runs stay ambiguous.
#[test]
fn associations_need_an_alignment() {
    let assoc = |name: &str| -> Value {
        let r = run_case(name);
        r["events"].as_array().unwrap().iter().find(|e| e["class"] == "position_jump").unwrap()["association"].clone()
    };
    let a = assoc("trace-jump-aligned");
    assert_eq!((a["status"].as_str(), a["run"].as_str()), (Some("run"), Some("card.back#2")), "{a}");
    for name in ["trace-jump-unaligned", "trace-jump-offset-only"] {
        let a = assoc(name);
        assert_eq!(a["status"], "unknown", "{name}: {a}");
        assert!(a.get("run").is_none() && a.get("candidates").is_none(), "{name}: {a}");
    }
    let a = assoc("trace-overlap");
    assert_eq!(a["status"], "ambiguous", "{a}");
    assert_eq!(a["candidates"], json!(["card.pulse#1", "card.pulse#2"]));
    // Claims of the trace are checked against the pixels.
    let claim = |name: &str| run_case(name)["claims"][0].clone();
    let c = claim("trace-live");
    assert_eq!(c["status"], "visible", "{c}");
    assert!((c["visible_s"].as_f64().unwrap() - 0.6).abs() < 0.04, "{c}");
    assert_eq!(c["duration_check"]["status"], "consistent", "{c}");
    assert_eq!(c["curve_check"]["status"], "consistent", "{c}");
    assert_eq!(claim("trace-frozen")["status"], "not_visible");
    assert_eq!(claim("trace-removed")["status"], "unknown");
}

/// A control's release: its first return and settling, a second touch on another control that
/// does not reset the clock, a pause on the way back, and the cases with no answer.
#[test]
fn release_responses() {
    let rows = |name: &str| run_case(name)["releases"].as_array().unwrap().clone();
    let frames = |row: &Value| (row["status"].as_str().unwrap().to_string(), row["first_return"]["frame"].as_u64(), row["settle"]["frame"].as_u64());
    assert_eq!(frames(&rows("release-return")[0]), ("returned".into(), Some(21), Some(27)));
    let two = rows("release-second-touch");
    assert_eq!(frames(two.iter().find(|r| r["region"] == "r1").unwrap()), ("returned".into(), Some(21), Some(27)));
    assert_eq!(frames(two.iter().find(|r| r["region"] == "r2").unwrap()), ("returned".into(), Some(31), Some(37)));
    assert_eq!(frames(&rows("release-pause")[0]), ("returned".into(), Some(21), Some(32)));
    let c = &rows("release-cancel")[0];
    assert_eq!((c["release_kind"].as_str(), c["status"].as_str()), (Some("cancel"), Some("returned")));
    for (name, status) in [
        ("release-persist", "no_return"),
        ("release-removed", "not_visible"),
        ("release-wrong-target", "no_region"),
        ("release-ambiguous-owner", "ambiguous_owner"),
        ("release-missing-trace", "no_trace"),
        ("release-unaligned", "unaligned"),
    ] {
        let r = rows(name);
        assert_eq!(r.len(), 1, "{name}: {r:?}");
        assert_eq!(r[0]["status"], status, "{name}: {}", r[0]);
        assert!(r[0]["first_return"].is_null() || status == "not_visible", "{name}: {}", r[0]);
    }
}

/// Labels never reach the command: changed or removed, the reports stay identical; and repeated
/// runs agree.
#[test]
fn labels_cannot_change_reports_and_runs_repeat() {
    let dir = tmp("motion_track", "isolation");
    retina::motion::rm04::write_some_seed(&dir, 1, |c| ["gap-1f", "trace-jump-aligned", "release-return"].contains(&c.name)).unwrap();
    let index: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("labels/index.json")).unwrap()).unwrap();
    let runs = || -> Vec<Value> {
        index["cases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                let cli: Vec<&str> = c["cli"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
                let (code, r) = track(&dir.join(c["input"].as_str().unwrap()), &cli);
                assert_eq!(code, 0, "{r}");
                strip(r)
            })
            .collect()
    };
    let before = runs();
    assert_eq!(before, runs());
    for e in std::fs::read_dir(dir.join("labels")).unwrap() {
        std::fs::write(e.unwrap().path(), b"{\"events\": [{\"class\": \"cut\", \"first\": 3}], \"expected\": \"anything\"}").unwrap();
    }
    assert_eq!(before, runs());
    std::fs::remove_dir_all(dir.join("labels")).unwrap();
    assert_eq!(before, runs());
}

/// A bare video with an explicit box gives the same track and events as the session; the
/// existing commands still read the sessions; the text output is short.
#[test]
fn bare_video_matches_the_session_and_older_commands_read_it() {
    let (root, _) = set();
    let input = root.join("pos-jump");
    let session: Value = serde_json::from_str(&std::fs::read_to_string(input.join("session.json")).unwrap()).unwrap();
    let b = &session["regions"][0]["bbox_px"];
    let spec = format!("r1={},{},{},{}", b[0], b[1], b[2], b[3]);
    let (_, a) = track(&input, &["--target", "r1"]);
    let (code, v) = track(&input.join("clip.webm"), &["--target", &spec]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["input"]["kind"], "bare_video");
    assert_eq!(a["tracks"], v["tracks"]);
    assert_eq!(candidates(&a), candidates(&v));
    assert_eq!(v["alignment"]["status"], "unknown");
    for cmd in ["validate", "cadence"] {
        let (code, r) = json_run(&["motion", cmd, s(&input), "--json"]);
        assert_eq!(code, 0, "{cmd}: {r}");
    }
    let (code, _) = json_run(&["motion", "regions", s(&input), "--target", "r1", "--json"]);
    assert_eq!(code, 0);
    let o = run(&["motion", "track", s(&input), "--target", "r1"]);
    let t = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success() && t.contains("position_jump r1") && t.lines().count() < 30, "{t}");
    // A window keeps absolute positions; the box is the region's at the window's first frame
    // (the card moves 3 px per frame).
    let at10 = format!("r1={},{},{},{}", b[0].as_f64().unwrap() + 30.0, b[1], b[2], b[3]);
    let (code, w) = track(&input, &["--target", at10.as_str(), "--frames", "10..40"]);
    assert_eq!(code, 0, "{w}");
    assert_eq!(w["tracks"]["r1"]["observations"][0]["pos"], 10);
    assert_eq!(candidates(&w), [("position_jump".to_string(), "r1".to_string(), 24)]);
}

/// Flat content: states unknown, no position, velocity or scale, and no event.
#[test]
fn missing_quantities_stay_unknown() {
    let dir = tmp("motion_track", "flat");
    let video = dir.join("bar.mp4");
    encode_av(&video, 160, 96, 30, 30, bar, None);
    let (code, r) = track(&video, &["--target", "100,20,40,40"]);
    assert_eq!(code, 0, "{r}");
    let t = &r["tracks"]["t1"];
    assert_eq!(t["states"], json!({"unknown": 30}), "{t}");
    assert!(t["observations"].as_array().unwrap().iter().all(|o| o["centre_px"].is_null() && o["velocity_px_s"].is_null() && o["scale_in_piece"].is_null()));
    assert!(t["pieces"].as_array().unwrap().is_empty());
    assert!(candidates(&r).iter().all(|c| c.1 == "picture"), "{:?}", candidates(&r));
}

/// Malformed and out-of-range input, and the limits.
#[test]
fn bad_input_is_refused() {
    let (root, _) = set();
    let input = root.join("pos-jump");
    let video = input.join("clip.webm");
    let usage = |args: &[&str]| {
        let (code, r) = json_run(args);
        assert_eq!(code, 2, "{args:?}: {r}");
        assert_eq!(r["usage"], true, "{args:?}: {r}");
        r["error"].as_str().unwrap().to_string()
    };
    let (v, i) = (s(&video), s(&input));
    assert!(usage(&["motion", "track", v, "--json"]).contains("at least one --target"));
    assert!(usage(&["motion", "track", v, "--target", "300,10,40,40", "--json"]).contains("outside"));
    assert!(usage(&["motion", "track", v, "--target", "10,10,4,40", "--json"]).contains("at least"));
    assert!(usage(&["motion", "track", v, "--target", "r1", "--json"]).contains("bare video"));
    assert!(usage(&["motion", "track", i, "--target", "nope", "--json"]).contains("no such region"));
    assert!(usage(&["motion", "track", i, "--target", "r1", "--reference", "r1", "--json"]).contains("twice"));
    assert!(usage(&["motion", "track", v, "--target", "1,1,20,20", "--frames", "5..6", "--json"]).contains("FIRST..END"));
    assert!(usage(&["motion", "track", v, "--target", "1,1,20,20", "--frames", "5..99", "--json"]).contains("48 frames"));
    assert!(usage(&["motion", "track", v, "--target", "1,1,20,20", "--method", "magic", "--json"]).contains("block or flow"));
    assert!(usage(&["motion", "track", v, "--target", "1,1,20,20", "--max-side", "10", "--json"]).contains("--max-side"));
    let mut many = vec!["motion", "track", v, "--json"];
    for _ in 0..9 {
        many.extend(["--target", "10,10,20,20"]);
    }
    assert!(usage(&many).contains("at most 8"));
    let dir = tmp("motion_track", "bad");
    std::fs::copy(&video, dir.join("clip.webm")).unwrap();
    let write = |m: Value| std::fs::write(dir.join("session.json"), m.to_string()).unwrap();
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown", "media": "clip.webm", "regions": [{"id": "e", "bbox": [1, 2, 30, 30]}]}));
    assert!(usage(&["motion", "track", s(&dir), "--target", "e", "--json"]).contains("never mapped"));
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown"}));
    assert!(usage(&["motion", "track", s(&dir), "--target", "1,1,20,20", "--json"]).contains("needs a video"));
    // --media pairs a video only with a manifest that names none.
    let (code, r) = track(&dir, &["--media", s(&dir.join("clip.webm")), "--target", "1,1,20,20"]);
    assert_eq!(code, 0, "{r}");
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown", "media": "clip.webm"}));
    assert!(usage(&["motion", "track", s(&dir), "--media", s(&dir.join("clip.webm")), "--target", "1,1,20,20", "--json"]).contains("already names"));
    // An invalid session (a label in it, a path leaving the session, a denied capture): exit 3,
    // nothing measured, the label's value never echoed.
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown", "media": "clip.webm", "notes": {"expected": "a jump at 24"}}));
    let (code, r) = track(&dir, &["--target", "1,1,20,20"]);
    assert_eq!((code, r["measured"].as_bool()), (3, Some(false)), "{r}");
    assert!(!r.to_string().contains("a jump at 24"));
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown", "media": "../clip.webm"}));
    assert_eq!(track(&dir, &["--target", "1,1,20,20"]).0, 3);
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown", "media": "clip.webm", "capture": {"permission": "denied"}}));
    assert_eq!(track(&dir, &["--target", "1,1,20,20"]).0, 3);
    std::fs::write(dir.join("session.json"), b"{not json").unwrap();
    assert_eq!(track(&dir, &["--target", "1,1,20,20"]).0, 3);
    // A trace row with a label rejects the session's trace (invalid session).
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown", "media": "clip.webm", "events": "events.jsonl"}));
    std::fs::write(dir.join("events.jsonl"), "{\"t\": 0.1, \"ev\": \"marker\", \"name\": \"x\", \"defect\": \"jump\"}\n").unwrap();
    let (code, r) = track(&dir, &["--target", "1,1,20,20"]);
    assert_eq!(code, 3, "{r}");
    assert!(!r.to_string().contains("\"jump\""));
    // Unreadable input.
    assert_eq!(track(&dir.join("missing.mp4"), &["--target", "1,1,20,20"]).0, 1);
    std::fs::write(dir.join("junk.mp4"), b"not a video at all").unwrap();
    assert_eq!(track(&dir.join("junk.mp4"), &["--target", "1,1,20,20"]).0, 3);
}

/// More frames than one run analyses are refused before anything is decoded.
#[test]
fn frame_limit_is_enforced() {
    let dir = tmp("motion_track", "long");
    let video = dir.join("long.mp4");
    let n = retina::motion::track::MAX_FRAMES as u32 + 1;
    encode_av(&video, 64, 64, 60, n, |f, img| fill(img, 0, 0, 64, 64, [(f % 200) as u8, 90, 90]), None);
    let (code, r) = track(&video, &["--target", "8,8,24,24"]);
    assert_eq!(code, 2, "{r}");
    assert!(r["error"].as_str().unwrap().contains("--frames"), "{r}");
    let (code, r) = track(&video, &["--target", "8,8,24,24", "--frames", "0..40"]);
    assert_eq!(code, 0, "{r}");
}

/// `gen --scenario motion-rm04` writes only to a new path and leaves what is there as it was.
#[test]
fn gen_publishes_only_to_a_new_path() {
    let dir = tmp("motion_track", "gen");
    let gen = |out: &Path| run(&["gen", "--scenario", "motion-rm04", "--seed", "1", "--out", s(out)]);
    let taken = dir.join("taken");
    std::fs::create_dir_all(&taken).unwrap();
    std::fs::write(taken.join("mine.txt"), "mine").unwrap();
    let o = gen(&taken);
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(std::fs::read_dir(&taken).unwrap().count(), 1);
    assert_eq!(std::fs::read(taken.join("mine.txt")).unwrap(), b"mine");
    let file = dir.join("file");
    std::fs::write(&file, "data").unwrap();
    assert_eq!(gen(&file).status.code(), Some(2));
    assert_eq!(std::fs::read(&file).unwrap(), b"data");
    #[cfg(unix)]
    {
        let l = dir.join("link");
        std::os::unix::fs::symlink(&taken, &l).unwrap();
        assert_eq!(gen(&l).status.code(), Some(2));
        assert_eq!(std::fs::read_dir(&taken).unwrap().count(), 1);
    }
    let fresh = dir.join("fresh");
    let o = gen(&fresh);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(fresh.join("labels/index.json").is_file() && fresh.join("gap-1f/session.json").is_file());
    let names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    assert!(!names.iter().any(|n| n.contains("retina-gen")), "{names:?}");
    assert_eq!(run(&["gen", "--scenario", "motion-rm04", "--seed", "4", "--out", s(&dir.join("x"))]).status.code(), Some(2));
    // No session references the labels.
    for e in std::fs::read_dir(&fresh).unwrap() {
        let p = e.unwrap().path().join("session.json");
        if p.is_file() {
            assert!(!std::fs::read_to_string(&p).unwrap().contains("labels"), "{}", p.display());
        }
    }
}

/// The examples in `motion track --help` run as written.
#[test]
fn help_examples_run() {
    let dir = tmp("motion_track", "examples");
    let o = run(&["motion", "track", "--help"]);
    let help = String::from_utf8_lossy(&o.stdout).to_string();
    let lines: Vec<&str> = help.lines().skip_while(|l| !l.starts_with("Examples:")).skip(1).map(str::trim).filter(|l| l.starts_with("retina ")).collect();
    assert!(lines.len() >= 4, "{help}");
    for l in lines {
        let args: Vec<String> = l.split_whitespace().skip(1).map(|a| if a.starts_with("rm04") { s(&dir.join(a)).to_string() } else { a.to_string() }).collect();
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = run(&a);
        assert!(o.status.success(), "{l}: {}", String::from_utf8_lossy(&o.stderr));
    }
}

// ---- Regression controls for the review of 6353b98 (seed 3, development) ----

/// The review regression controls (seed 3), generated once.
fn set3() -> &'static (PathBuf, Value) {
    static SET: OnceLock<(PathBuf, Value)> = OnceLock::new();
    SET.get_or_init(|| {
        let dir = tmp("motion_track", "set3");
        let index = retina::motion::rm04::write_some_seed(&dir, 3, |_| true).unwrap();
        (dir, index)
    })
}

fn input3(name: &str) -> PathBuf {
    let (root, index) = set3();
    let c = index["cases"].as_array().unwrap().iter().find(|c| c["case"] == name).unwrap_or_else(|| panic!("no case {name}"));
    root.join(c["input"].as_str().unwrap())
}

fn run3(name: &str, extra: &[&str]) -> Value {
    let mut a = vec!["--target", "r1"];
    a.extend_from_slice(extra);
    let (code, r) = track(&input3(name), &a);
    assert_eq!(code, 0, "{name}: {r}");
    r
}

fn pieces_of(r: &Value) -> Vec<(u64, u64, String, String)> {
    r["tracks"]["r1"]["pieces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["from"].as_u64().unwrap(),
                p["to"].as_u64().unwrap(),
                p["start"]["reason"].as_str().unwrap().to_string(),
                p["end"]["reason"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// A window that starts after the first frame: indices inside the track are relative, frames and
/// timestamps in the report absolute. A jump at the window's relative index FIRST (and next to
/// it) is found, the track is one piece, and its velocities use the stored (nonzero, irregular)
/// timestamps.
#[test]
fn a_window_keeps_one_track_and_finds_a_late_jump() {
    let (root, _) = set3();
    let labels: Value = serde_json::from_str(&std::fs::read_to_string(root.join("labels/jump-late-vfr.json")).unwrap()).unwrap();
    for first in [14u64, 15, 16] {
        let w = format!("{first}..50");
        // The card's box at the window's first frame, rounded inward (as the user would give it).
        let b: Vec<f64> = labels["per_frame"][first as usize]["regions"]["r1"]["box"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        let (x0, y0) = (b[0].ceil(), b[1].ceil());
        let spec = format!("r1={},{},{},{}", x0, y0, (b[0] + b[2]).floor() - x0, (b[1] + b[3]).floor() - y0);
        let (code, r) = track(&input3("jump-late-vfr"), &["--target", &spec, "--frames", &w]);
        assert_eq!(code, 0, "{r}");
        assert_eq!(candidates(&r), [("position_jump".to_string(), "r1".to_string(), 30)], "--frames {w}: {}", r["events"]);
        assert_eq!(pieces_of(&r), [(first, 49, "given".to_string(), "end_of_analysis".to_string())], "--frames {w}");
        let obs = r["tracks"]["r1"]["observations"].as_array().unwrap();
        assert_eq!(obs[0]["pos"], first);
        assert!(obs[0]["pts_s"].as_f64().unwrap() > 0.5, "{}", obs[0]);
        // About 60 px/s away from the jump, on the stored timestamps.
        let v: Vec<f64> = obs.iter().filter(|o| !(29..=31).contains(&o["pos"].as_u64().unwrap())).filter_map(|o| o["velocity_px_s"][0].as_f64()).collect();
        assert!(v.len() >= 30, "--frames {w}: {} velocities", v.len());
        assert!(v.iter().all(|x| (x - 60.0).abs() < 8.0), "--frames {w}: {v:?}");
    }
}

/// Every path inside a track uses window-relative indices: a window that starts after the first
/// frame gives the same events (re-detection, a timing gap, a layer lag, an irregular rate) as
/// the whole clip, with absolute frames.
#[test]
fn windows_give_the_events_of_the_whole_clip() {
    let (root, index) = set();
    for (name, first) in [("disappear-reappear", 5u64), ("reappear-elsewhere", 7), ("timing-gap", 6), ("layer-delay", 9), ("vfr-jump", 4)] {
        let c = index["cases"].as_array().unwrap().iter().find(|c| c["case"] == name).unwrap();
        let labels: Value = serde_json::from_str(&std::fs::read_to_string(root.join(c["labels"].as_str().unwrap())).unwrap()).unwrap();
        let input = root.join(c["input"].as_str().unwrap());
        let full = run_case(name);
        // Each region's box at the window's first frame, rounded inward.
        let mut specs = vec![];
        for (id, r) in labels["per_frame"][first as usize]["regions"].as_object().unwrap() {
            let b: Vec<f64> = r["box"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
            let (x0, y0) = (b[0].ceil(), b[1].ceil());
            specs.push(format!("{id}={},{},{},{}", x0, y0, (b[0] + b[2]).floor() - x0, (b[1] + b[3]).floor() - y0));
        }
        let end = labels["frames"].as_u64().unwrap();
        let w = format!("{first}..{end}");
        let mut a: Vec<&str> = vec![];
        for sp in &specs {
            a.extend(["--target", sp.as_str()]);
        }
        a.extend(["--frames", w.as_str()]);
        let (code, r) = track(&input, &a);
        assert_eq!(code, 0, "{name}: {r}");
        // A layer lag spans the analysed frames: it starts with the window.
        let at = |r: &Value| -> Vec<(String, String, u64)> { candidates(r).into_iter().map(|c| if c.0 == "layer_lag" { (c.0, c.1, 0) } else { c }).collect() };
        assert_eq!(at(&r), at(&full), "{name} --frames {w}: {}\n{}", r["events"], full["events"]);
        assert_eq!(r["tracks"]["r1"]["pieces"][0]["from"], first, "{name}");
        if name == "layer-delay" {
            let (l0, l1) = (full["layer_timing"][0]["lag_frames"].as_f64().unwrap(), r["layer_timing"][0]["lag_frames"].as_f64().unwrap());
            assert!((l0 - l1).abs() < 0.2, "{name}: {l0} {l1}");
        }
    }
}

/// An object that looks like the region, anywhere in the picture (near, beyond four box sides,
/// in a 1280x720 picture at two phases of the search grid), makes the return's identity
/// undetermined; a visually different object does not, and a unique return is taken up.
#[test]
fn rivals_anywhere_in_the_picture_make_identity_ambiguous() {
    for (name, back) in
        [("twin-near-inplace", 28), ("twin-far-inplace", 28), ("twin-far-elsewhere", 28), ("twin-720", 25), ("twin-720-shift7", 25), ("twin-arrives", 28)]
    {
        let r = run3(name, &[]);
        assert!(pieces_of(&r).iter().all(|p| p.2 == "given"), "{name}: {:?}", pieces_of(&r));
        assert!(!candidates(&r).iter().any(|c| c.0 == "reappearance"), "{name}: {}", r["events"]);
        let u = r["undetermined"].as_array().unwrap();
        let e = u.iter().find(|e| e["class"] == "reappearance").unwrap_or_else(|| panic!("{name}: {u:?}"));
        assert_eq!(e["frames"][0], back, "{name}: {e}");
        let rs = &e["evidence"]["rival_scan"];
        assert_eq!(rs["rivals_at_loss"].as_u64().unwrap_or(0) + rs["rivals_now"].as_u64().unwrap_or(0), 1, "{name}: {e}");
    }
    for (name, back) in [("rival-distinct", 28u64), ("unique-720", 25)] {
        let r = run3(name, &[]);
        assert!(candidates(&r).contains(&("reappearance".to_string(), "r1".to_string(), back)), "{name}: {}", r["events"]);
        let p = pieces_of(&r);
        assert_eq!((p.len(), p[1].0, p[1].2.as_str()), (2, back, "reacquired"), "{name}: {p:?}");
        let ev = &r["tracks"]["r1"]["pieces"][1]["start"]["identity"]["rival_scan"];
        assert_eq!((ev["rivals_at_loss"].as_u64(), ev["rivals_now"].as_u64()), (Some(0), Some(0)), "{name}: {ev}");
    }
}

/// A scale step between the search's scales is a scale jump, not an occlusion; a new glyph layout
/// on a title's panel is a content change, the title removed a disappearance; a long dissolve is
/// a dissolve and explains the region's change; permanent brightness steps and a change of
/// colour only are not events (the colour is not read: a documented limitation).
#[test]
fn scale_steps_titles_blends_and_steps() {
    for name in ["scale-135", "scale-135-fade"] {
        let r = run3(name, &[]);
        assert_eq!(candidates(&r), [("scale_jump".to_string(), "r1".to_string(), 13)], "{name}: {}", r["events"]);
    }
    for (name, at) in [("title-swap", 30u64), ("title-swap-early", 12)] {
        let r = run3(name, &[]);
        assert_eq!(candidates(&r), [("content_change".to_string(), "r1".to_string(), at)], "{name}: {}", r["events"]);
        let e = &r["events"][0]["evidence"]["box_vs_ring"];
        assert_eq!(e["surroundings_shown"], false, "{name}: {e}");
    }
    let r = run3("title-removed", &[]);
    assert_eq!(candidates(&r), [("disappearance".to_string(), "r1".to_string(), 30)], "{}", r["events"]);
    let r = run3("dissolve-long", &[]);
    let c = candidates(&r);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!((c[0].0.as_str(), c[0].1.as_str()), ("dissolve", "picture"));
    assert!((19..=22).contains(&c[0].2), "{c:?}");
    let d = r["events"].as_array().unwrap().iter().find(|e| e["class"] == "dissolve").unwrap();
    assert!((107..=111).contains(&d["frames"][1].as_u64().unwrap()), "{d}");
    assert_eq!(d["evidence"]["compared_frames_apart"], 8, "{d}");
    assert!(r["undetermined"].as_array().unwrap().iter().any(|u| u["region"] == "r1" && u["evidence"]["explained_by"] == "dissolve"));
    assert_eq!(pieces_of(&r)[0].3, "transition");
    for name in ["luma-step-global", "luma-step-region", "chroma-step"] {
        let r = run3(name, &[]);
        assert!(candidates(&r).is_empty(), "{name}: {}", r["events"]);
        assert_eq!(pieces_of(&r).len(), 1, "{name}");
    }
}

/// Releases measure the return toward the state before the press, in the frame of reference
/// where the control rested: motion away from rest is not a return, a camera that moves while the
/// control stays pressed is not one, a world control under a pan returns against the picture, an
/// overshoot settles at rest, and a second press before settling leaves no baseline.
#[test]
fn releases_measure_recovery_toward_rest() {
    let row = |name: &str, pointer: u64| -> Value {
        let r = run3(name, &[]);
        r["releases"].as_array().unwrap().iter().find(|x| x["pointer"] == pointer).unwrap_or_else(|| panic!("{name}: {}", r["releases"])).clone()
    };
    let f = |x: &Value| (x["status"].as_str().unwrap().to_string(), x["first_return"]["frame"].as_u64(), x["settle"]["frame"].as_u64());
    assert_eq!(f(&row("release-wrong-way-scale", 0)), ("moved_away".into(), None, None));
    assert_eq!(f(&row("release-wrong-way-pos", 0)), ("moved_away".into(), None, None));
    assert_eq!(f(&row("release-camera-only", 0)), ("no_return".into(), None, None));
    let w = row("release-world-pan", 0);
    assert_eq!(f(&w), ("returned".into(), Some(21), Some(27)), "{w}");
    assert_eq!(w["rest_frame_of_reference"], "picture");
    let o = row("release-overshoot", 0);
    assert_eq!(f(&o), ("returned".into(), Some(21), Some(29)), "{o}");
    assert!(o["overshoot_share"].as_f64().unwrap() > 0.1, "{o}");
    assert_eq!(f(&row("release-repress", 0)).0, "not_settled");
    assert_eq!(f(&row("release-repress", 1)).0, "no_baseline");
}

/// Run ids keep their type: 1 and "1" are two runs, in candidates and keys.
#[test]
fn run_ids_keep_their_type() {
    let r = run3("trace-typed-ids", &[]);
    let a = &r["events"].as_array().unwrap().iter().find(|e| e["class"] == "position_jump").unwrap()["association"];
    assert_eq!(a["status"], "ambiguous", "{a}");
    assert_eq!(a["candidates"], json!(["card.pulse#1", "card.pulse#\"1\""]), "{a}");
    let keys: Vec<&Value> = a["candidate_keys"].as_array().unwrap().iter().map(|k| &k["run"]).collect();
    assert_eq!(keys, [&json!(1), &json!("1")], "{a}");
}

/// Runs beyond the anchors' span are not placed: an event they may overlap gets no confident
/// answer.
#[test]
fn runs_beyond_the_anchors_are_not_placed() {
    let r = run3("trace-unplaced", &[]);
    let a = &r["events"].as_array().unwrap().iter().find(|e| e["class"] == "position_jump").unwrap()["association"];
    assert_eq!(a["status"], "uncertain", "{a}");
    assert_eq!(a["unplaced"], json!(["card.move#1"]), "{a}");
    assert_eq!(r["alignment"]["runs_unplaced"], 1, "{}", r["alignment"]);
}

/// Declared object boxes are compared with the pixels in display pixels: the same pictures with
/// boxes that agree, run the other way, or are partial, missing and conflicting; and declared
/// curves against the measured progress, with durations judged under any supported curve.
#[test]
fn declared_boxes_and_curves_are_checked_on_pixels() {
    let agree = run3("trace-boxes-agree", &[]);
    let contra = run3("trace-boxes-contradict", &[]);
    assert_eq!(agree["tracks"], contra["tracks"]);
    let pc = |r: &Value| r["claims"][0]["position_check"].clone();
    let (a, c) = (pc(&agree), pc(&contra));
    assert_eq!((a["status"].as_str(), c["status"].as_str()), (Some("consistent"), Some("contradicts")), "{a}\n{c}");
    assert_eq!(a["path"]["status"], "consistent");
    assert_eq!(c["path"]["status"], "differs");
    assert!(a["centre_error_px"]["median"].as_f64().unwrap() < 1.0, "{a}");
    let d = &agree["declared_positions"][0];
    assert_eq!((d["region"].as_str(), d["status"].as_str()), (Some("r1"), Some("consistent")), "{d}");
    assert_eq!(contra["declared_positions"][0]["status"], "contradicts");
    // Partial: one sample in three has no box, one in three says hidden while the region is seen.
    let p = &run3("trace-boxes-partial", &[])["declared_positions"][0];
    // The positions agree, but samples that declare the object hidden while it is seen
    // contradict the trace.
    assert_eq!(p["status"], "contradicts", "{p}");
    assert_eq!(
        (p["compared_frames"].as_u64(), p["skipped"]["no_bbox_px"].as_u64(), p["declared_hidden_but_visible_frames"].as_u64()),
        (Some(8), Some(8), Some(8)),
        "{p}"
    );
    assert!(p["centre_error_px"]["median"].as_f64().unwrap() < 1.0, "{p}");
    assert!(p["why"].as_str().unwrap().contains("hidden"), "{p}");
    // Curves.
    let cc = |name: &str| run3(name, &[])["claims"][0].clone();
    let x = cc("trace-curve-smooth-as-linear");
    assert_eq!(x["curve_check"]["status"], "differs", "{x}");
    assert_eq!(x["curve_check"]["best_fit"]["curve"], "smoothstep", "{x}");
    assert_eq!(x["duration_check"]["status"], "consistent", "{x}");
    let x = cc("trace-curve-smooth-declared");
    assert_eq!(x["curve_check"]["status"], "consistent", "{x}");
    let x = cc("trace-curve-unknown-ease");
    assert_eq!(x["curve_check"]["status"], "not_compared", "{x}");
    assert_eq!(x["curve_check"]["ease"], "spring", "{x}");
}

/// Declared paths are compared with the observed one frame by frame over time: a detour with
/// unchanged endpoints and a still declaration of an out-and-back motion contradict (in the claim
/// and over the whole trace), with the offending frames; one frame declared three times is not
/// enough; equal same-frame declarations collapse; different ones are a conflict, not an
/// agreement; one frame slightly off is noted, not taken as a defect; a closed path is not
/// still; a noisy picture with jittered whole-pixel declarations agrees. Declarations never
/// change the pixel tracks.
#[test]
fn declared_paths_are_compared_over_time() {
    let agree = run3("trace-boxes-agree", &[]);
    let pos = |r: &Value| (r["claims"][0]["position_check"].clone(), r["declared_positions"][0].clone());
    // A detour: interior frames 14 to 20, 60 px off; endpoints and median unchanged.
    let r = run3("trace-path-detour", &[]);
    assert_eq!(r["tracks"], agree["tracks"]);
    for p in [pos(&r).0, pos(&r).1] {
        assert_eq!(p["status"], "contradicts", "{p}");
        let d = &p["deviations"][0];
        assert_eq!((d["frames"].clone(), d["compared_frames"].as_u64(), d["proven"].as_bool()), (json!([14, 20]), Some(7), Some(true)), "{p}");
        assert!((d["worst"]["distance_px"].as_f64().unwrap() - 60.0).abs() < 1.0, "{p}");
        assert!(p["centre_error_px"]["median"].as_f64().unwrap() < 1.0, "{p}");
    }
    assert_eq!(pos(&r).0["coverage"]["compared_frames"], 19);
    // One frame declared three times: one distinct frame cannot establish anything.
    let r = run3("trace-path-one-frame-thrice", &[]);
    assert_eq!(r["tracks"], agree["tracks"]);
    for p in [pos(&r).0, pos(&r).1] {
        assert_eq!(p["status"], "insufficient", "{p}");
        assert_eq!((p["compared_frames"].as_u64(), p["same_frame_duplicates_collapsed"].as_u64()), (Some(1), Some(2)), "{p}");
        assert!(p["path"].is_null(), "{p}");
    }
    // Every frame twice, identically: collapsed, consistent.
    let (c, t) = pos(&run3("trace-path-each-frame-twice", &[]));
    assert_eq!(
        (c["status"].as_str(), c["compared_frames"].as_u64(), c["same_frame_duplicates_collapsed"].as_u64()),
        (Some("consistent"), Some(19), Some(19)),
        "{c}"
    );
    assert_eq!((t["status"].as_str(), t["compared_frames"].as_u64()), (Some("consistent"), Some(48)), "{t}");
    // Two different boxes for one frame: a conflict, never an agreement.
    let (c, t) = pos(&run3("trace-path-conflicting-frame", &[]));
    for p in [c, t] {
        assert_eq!((p["status"].as_str(), p["conflicting_frames"].as_u64()), (Some("conflicting_declarations"), Some(1)), "{p}");
        assert_eq!(p["conflicts"][0]["frame"], 16, "{p}");
    }
    // One frame a little beyond the tolerance (under twice it): noted, not a contradiction.
    let (c, _) = pos(&run3("trace-path-one-frame-slightly-off", &[]));
    assert_eq!(
        (c["status"].as_str(), c["deviations_total"].as_u64(), c["deviations"][0]["proven"].as_bool()),
        (Some("consistent"), Some(1), Some(false)),
        "{c}"
    );
    assert_eq!(c["deviations"][0]["frames"], json!([20, 20]), "{c}");
    // Out and back: a closed path, not still; declared the same, or still with the same endpoints.
    let closed = run3("trace-path-closed", &[]);
    let still = run3("trace-path-closed-declared-still", &[]);
    assert_eq!(closed["tracks"], still["tracks"]);
    let (c, _) = pos(&closed);
    assert_eq!(c["status"], "consistent", "{c}");
    assert_eq!((c["path"]["observed"]["shape"].as_str(), c["path"]["declared"]["shape"].as_str()), (Some("closed"), Some("closed")), "{c}");
    for p in [pos(&still).0, pos(&still).1] {
        assert_eq!(p["status"], "contradicts", "{p}");
        assert_eq!((p["path"]["observed"]["shape"].as_str(), p["path"]["declared"]["shape"].as_str()), (Some("closed"), Some("still")), "{p}");
        assert!(p["deviations"][0]["worst"]["distance_px"].as_f64().unwrap() > 40.0, "{p}");
    }
    // Pixel noise and whole-pixel, jittered declarations.
    let (c, t) = pos(&run3("trace-path-noisy", &[]));
    assert_eq!((c["status"].as_str(), t["status"].as_str()), (Some("consistent"), Some("consistent")), "{c}\n{t}");
    assert_eq!(c["deviations_total"].as_u64().unwrap_or(0), c["deviations"].as_array().unwrap().iter().filter(|d| d["proven"] == false).count() as u64, "{c}");
}

/// The stress controls for the scan allowance, generated once.
fn stress() -> &'static PathBuf {
    static SET: OnceLock<PathBuf> = OnceLock::new();
    SET.get_or_init(|| {
        let dir = tmp("motion_track", "stress");
        retina::motion::rm04::write_cases(&dir, 0, &retina::motion::rm04::stress_controls()).unwrap();
        dir
    })
}

fn classes(r: &Value, rid: &str) -> Vec<(String, String, u64)> {
    r["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["region"] == rid)
        .map(|e| (e["class"].as_str().unwrap_or("").to_string(), e["status"].as_str().unwrap().to_string(), e["frames"][0].as_u64().unwrap()))
        .collect()
}

/// A card that blinks one frame in four for 1,200 frames (300 gaps, past what a fixed number of
/// scans per run allowed): every gap is found at its frame, the track never stays lost, and the
/// scans stay within the region's allowance. A window gives the gaps inside it.
#[test]
fn a_long_blinking_control_keeps_every_gap() {
    let r = run3("blink-long", &[]);
    let c = classes(&r, "r1");
    let gaps: Vec<u64> = c.iter().filter(|x| x.0 == "transient_gap" && x.1 == "candidate").map(|x| x.2).collect();
    assert_eq!(gaps, (1..1200).step_by(4).collect::<Vec<u64>>());
    assert_eq!(c.len(), 300, "{c:?}");
    let t = &r["tracks"]["r1"];
    assert_eq!(t["states"], json!({"visible": 900, "hidden": 300}), "{}", t["states"]);
    assert_eq!(t["rival_scans"]["made"], 600, "{}", t["rival_scans"]);
    assert_eq!(t["rival_scans"]["not_made"]["scan_allowance_spent"], 0);
    assert_eq!((r["events_total"].as_u64(), r["events_listed"].as_u64()), (Some(300), Some(300)));
    let w = run3("blink-long", &["--frames", "602..1200"]);
    let gaps: Vec<u64> = classes(&w, "r1").iter().filter(|x| x.0 == "transient_gap" && x.1 == "candidate").map(|x| x.2).collect();
    assert_eq!(gaps, (605..1200).step_by(4).collect::<Vec<u64>>());
}

/// When a region's scans cost more than its allowance earns, a return that cannot be checked is
/// `identity_unverified` with that cause (never a disappearance, never "several matches"), the
/// region is taken up again once the allowance covers a scan, and its scan work stays within
/// the cap plus the per-frame allowance; another region keeps its own allowance whatever the
/// order of the targets.
#[test]
fn an_exhausted_scan_allowance_is_undetermined_bounded_and_per_region() {
    let input = stress().join("scan-allowance-720");
    let (code, a) = track(&input, &["--target", "r1", "--target", "r2"]);
    assert_eq!(code, 0, "{a}");
    let (code, b) = track(&input, &["--target", "r2", "--target", "r1"]);
    assert_eq!(code, 0, "{b}");
    for rid in ["r1", "r2"] {
        assert_eq!(a["tracks"][rid], b["tracks"][rid], "{rid} depends on the order of the targets");
        assert_eq!(classes(&a, rid), classes(&b, rid), "{rid}");
    }
    // r1: every return needs a scan its allowance cannot pay at once.
    let c = classes(&a, "r1");
    assert!(!c.iter().any(|x| x.0 == "disappearance" || x.0 == "occlusion"), "{c:?}");
    // The last frame analysed is a loss: neither a gap nor a disappearance can be claimed.
    let und: Vec<&Value> = a["undetermined"].as_array().unwrap().iter().filter(|e| e["region"] == "r1" && !e["class"].is_null()).collect();
    assert!(!und.is_empty());
    let last: Vec<&Value> = a["undetermined"].as_array().unwrap().iter().filter(|e| e["region"] == "r1" && e["class"].is_null()).collect();
    assert_eq!(last.len(), 1, "{last:?}");
    assert_eq!(last[0]["frames"], json!([119, 120]));
    for e in &und {
        assert_eq!(e["class"], "transient_gap", "{e}");
        let why = e["why"].as_str().unwrap();
        assert!(why.contains("allowance") && !why.contains("more than one") && !why.contains("looks like the region is in view"), "{e}");
        assert_eq!(e["evidence"]["return"]["cause"], "scan_allowance_spent", "{e}");
    }
    let t = &a["tracks"]["r1"];
    let obs = t["observations"].as_array().unwrap();
    let unv: Vec<&Value> = obs.iter().filter(|o| o["state"] == "identity_unverified").collect();
    assert!(!unv.is_empty());
    assert!(unv.iter().all(|o| o["redetection"]["cause"] == "scan_allowance_spent" && o["centre_px"].is_null()), "{:?}", unv[0]);
    assert!(t["pieces"].as_array().unwrap().iter().filter(|p| p["start"]["reason"] == "reacquired").count() >= 3, "{}", t["pieces"]);
    assert!(t["pieces"].as_array().unwrap().iter().any(|p| p["end"]["reason"] == "lost"));
    let th = &a["thresholds"]["rival_scan"];
    let bound = th["allowance_cap_samples"].as_f64().unwrap() + 120.0 * th["allowance_per_frame_samples"].as_f64().unwrap();
    assert!(t["rival_scans"]["work_samples"].as_f64().unwrap() <= bound, "{}", t["rival_scans"]);
    assert!(t["rival_scans"]["not_made"]["scan_allowance_spent"].as_u64().unwrap() > 0);
    // r2 (blinking every 8 frames, cheaper scans): every gap found, nothing unverified.
    let gaps: Vec<u64> = classes(&a, "r2").iter().filter(|x| x.0 == "transient_gap" && x.1 == "candidate").map(|x| x.2).collect();
    assert_eq!(gaps, (3..120).step_by(8).collect::<Vec<u64>>());
    assert_eq!(a["tracks"]["r2"]["rival_scans"]["not_made"]["scan_allowance_spent"], 0);
}

/// The other causes of a missing scan are named as such: a saturated scan (many look-alikes), and
/// a region too small for any scan level. Neither is reported as a disappearance.
#[test]
fn scans_that_prove_nothing_name_their_cause() {
    for (name, cause) in [("scan-saturated", "scan_saturated"), ("scan-no-template", "no_scan_template")] {
        let (code, r) = track(&stress().join(name), &["--target", "r1"]);
        assert_eq!(code, 0, "{r}");
        let c = classes(&r, "r1");
        assert!(!c.iter().any(|x| x.0 == "disappearance" || x.0 == "reappearance" && x.1 == "candidate"), "{name}: {c:?}");
        let u = r["undetermined"].as_array().unwrap().iter().find(|e| e["region"] == "r1").unwrap_or_else(|| panic!("{name}: {c:?}"));
        assert_eq!((u["class"].as_str(), u["frames"][0].as_u64()), (Some("transient_gap"), Some(20)), "{name}: {u}");
        assert_eq!(u["evidence"]["return"]["rival_scan"]["not_searched_at_loss"], cause, "{name}: {u}");
        assert!(!u["why"].as_str().unwrap().contains("more than one"), "{name}: {u}");
        assert!(r["tracks"]["r1"]["rival_scans"]["not_made"][cause].as_u64().unwrap() >= 1, "{name}");
    }
}

/// Gap events of a region: (class, status, [first, end)).
fn gap_events(r: &Value, rid: &str) -> Vec<(String, String, (u64, u64))> {
    r["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["region"] == rid)
        .map(|e| {
            (
                e["class"].as_str().unwrap_or("").to_string(),
                e["status"].as_str().unwrap().to_string(),
                (e["frames"][0].as_u64().unwrap(), e["frames"][1].as_u64().unwrap()),
            )
        })
        .collect()
}

/// An identical card in view makes every return of the region ambiguous, but the box shows the
/// appearance back: each missing interval ends there. Gaps of up to the gap limit are
/// undetermined transient gaps with the ambiguity as their reason; a longer one is a disappearance
/// up to the return plus an undetermined reappearance; the final removal is a disappearance to
/// the end. A unique card gives candidates and is taken up again. No identity is claimed.
#[test]
fn gaps_end_where_the_appearance_returns_to_the_box() {
    let (code, r) = track(&stress().join("gaps-with-twin"), &["--target", "r1", "--target", "r2"]);
    assert_eq!(code, 0, "{r}");
    let und = |a: u64, b: u64, c: &str| (c.to_string(), "undetermined".to_string(), (a, b));
    let cand = |a: u64, b: u64, c: &str| (c.to_string(), "candidate".to_string(), (a, b));
    assert_eq!(
        gap_events(&r, "r1"),
        [
            und(30, 32, "transient_gap"),
            und(50, 53, "transient_gap"),
            cand(70, 74, "disappearance"),
            und(74, 75, "reappearance"),
            cand(100, 120, "disappearance"),
            und(120, 121, "reappearance"),
            cand(140, 160, "disappearance"),
        ]
    );
    for e in r["undetermined"].as_array().unwrap().iter().filter(|e| e["region"] == "r1") {
        let why = e["why"].as_str().unwrap();
        assert!(why.contains("another object that looked like the region was in view") && !why.contains("allowance"), "{e}");
    }
    let t = &r["tracks"]["r1"];
    assert_eq!(t["pieces"].as_array().unwrap().len(), 1, "{}", t["pieces"]);
    assert!(t["observations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["pos"].as_u64().unwrap() >= 30)
        .all(|o| o["state"] != "visible" && o["velocity_px_s"].is_null()));
    assert_eq!(gap_events(&r, "r2"), [cand(40, 42, "transient_gap"), cand(100, 120, "disappearance"), cand(120, 121, "reappearance")]);
    // A window that opens inside an uncertain stretch reports only what it shows.
    let (code, w) = track(&stress().join("gaps-with-twin"), &["--target", "r1=40,30,40,40", "--frames", "40..90"]);
    assert_eq!(code, 0, "{w}");
    assert_eq!(gap_events(&w, "r1"), [und(50, 53, "transient_gap"), cand(70, 74, "disappearance"), und(74, 75, "reappearance")]);
}

/// While the scan allowance is spent, every loss is still reported once, at its frames: a
/// candidate where the return was verified, otherwise undetermined with the allowance as its
/// reason; none is skipped or reported twice, and the region recovers. The other region and
/// the order of the targets change nothing; a window keeps absolute frames and times.
#[test]
fn every_gap_is_reported_while_the_allowance_is_spent() {
    let input = stress().join("gaps-starved-720");
    let (code, a) = track(&input, &["--target", "r1", "--target", "r2"]);
    assert_eq!(code, 0, "{a}");
    let (code, b) = track(&input, &["--target", "r2", "--target", "r1"]);
    assert_eq!(code, 0, "{b}");
    let (code, alone) = track(&input, &["--target", "r2"]);
    assert_eq!(code, 0, "{alone}");
    let want: Vec<u64> = (21..120).step_by(2).chain((125..200).step_by(15)).collect();
    let ev = gap_events(&a, "r1");
    assert_eq!(ev.iter().map(|x| x.2).collect::<Vec<_>>(), want.iter().map(|&f| (f, f + 1)).collect::<Vec<_>>(), "{ev:?}");
    assert!(ev.iter().all(|x| x.0 == "transient_gap"), "{ev:?}");
    let undet = ev.iter().filter(|x| x.1 == "undetermined").count();
    assert!(undet > 0 && ev.len() - undet > 0, "{ev:?}");
    // Recovery: after each gap of the sparse phase the region is taken up again (identity checked)
    // before the next one, though the frame it came back on was not checked yet.
    let obs_at = |f: u64| a["tracks"]["r1"]["observations"].as_array().unwrap().iter().find(|o| o["pos"] == f).unwrap()["state"].clone();
    for f in (125..200).step_by(15) {
        assert!((f + 1..(f + 15).min(200)).any(|g| obs_at(g) == "visible"), "no recovery after {f}");
    }
    for e in a["undetermined"].as_array().unwrap().iter().filter(|e| e["region"] == "r1") {
        assert!(e["why"].as_str().unwrap().contains("allowance"), "{e}");
        assert_eq!(e["evidence"]["return"]["cause"], "scan_allowance_spent", "{e}");
    }
    let obs = a["tracks"]["r1"]["observations"].as_array().unwrap();
    for o in obs {
        let f = o["pos"].as_u64().unwrap();
        assert_eq!(o["state"] == "hidden", want.contains(&f), "{o}");
    }
    let r2: Vec<u64> = (5..200).step_by(10).collect();
    assert_eq!(gap_events(&a, "r2"), r2.iter().map(|&f| ("transient_gap".to_string(), "candidate".to_string(), (f, f + 1))).collect::<Vec<_>>());
    for rid in ["r1", "r2"] {
        assert_eq!(a["tracks"][rid], b["tracks"][rid], "{rid}");
        assert_eq!(gap_events(&a, rid), gap_events(&b, rid), "{rid}");
    }
    assert_eq!(a["tracks"]["r2"], alone["tracks"]["r2"]);
    // A window from 60: the gaps inside it, once each, with the same absolute frames and times.
    let (code, w) = track(&input, &["--target", "r1", "--target", "r2", "--frames", "60..200"]);
    assert_eq!(code, 0, "{w}");
    let ew: Vec<&Value> = w["events"].as_array().unwrap().iter().filter(|e| e["region"] == "r1").collect();
    assert_eq!(ew.iter().map(|e| e["frames"][0].as_u64().unwrap()).collect::<Vec<_>>(), want.iter().copied().filter(|&f| f > 60).collect::<Vec<_>>());
    let full: std::collections::HashMap<u64, Value> =
        a["events"].as_array().unwrap().iter().filter(|e| e["region"] == "r1").map(|e| (e["frames"][0].as_u64().unwrap(), e["pts_s"].clone())).collect();
    for e in ew {
        assert_eq!(e["pts_s"], full[&e["frames"][0].as_u64().unwrap()], "{e}");
    }
}

/// Gap events of a region with the global change that explains them, if any.
fn explained_events(r: &Value, rid: &str) -> Vec<(String, String, (u64, u64), Option<String>)> {
    r["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["region"] == rid)
        .map(|e| {
            (
                e["class"].as_str().unwrap_or("").to_string(),
                e["status"].as_str().unwrap().to_string(),
                (e["frames"][0].as_u64().unwrap(), e["frames"][1].as_u64().unwrap()),
                e["evidence"]["explained_by"].as_str().map(str::to_string),
            )
        })
        .collect()
}

/// A change of the whole picture explains only the interval it overlaps, on the first gap or a
/// later one, with or without a look-alike in view; the other intervals are reported as usual;
/// a cover between gaps is an occlusion that ends where the box shows the region fully again;
/// losses on the last frames and before a cut stay unclassed. Windows keep all of it.
#[test]
fn global_changes_and_covers_are_judged_per_interval() {
    let input = stress().join("flash-intervals");
    let (code, r) = track(&input, &["--target", "r1", "--target", "r2"]);
    assert_eq!(code, 0, "{r}");
    let flash = |a: u64, b: u64| (String::new(), "undetermined".to_string(), (a, b), Some("global_flash".to_string()));
    let ev = |c: &str, st: &str, a: u64, b: u64| (c.to_string(), st.to_string(), (a, b), None);
    let globals: Vec<(u64, u64)> = r["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["scope"] == "global" && e["class"] == "flash")
        .map(|e| (e["frames"][0].as_u64().unwrap(), e["frames"][1].as_u64().unwrap()))
        .collect();
    assert_eq!(globals, [(30, 31), (90, 92)]);
    // r2, unique: candidates where nothing global happened.
    assert_eq!(
        explained_events(&r, "r2"),
        [
            flash(30, 31),
            ev("transient_gap", "candidate", 60, 62),
            flash(90, 92),
            ev("disappearance", "candidate", 130, 134),
            ev("reappearance", "candidate", 134, 135),
            ev("transient_gap", "candidate", 190, 191),
            ev("", "undetermined", 218, 220),
        ]
    );
    // r1, a look-alike in view: the same intervals, undetermined where identity is, and the cover.
    let e1 = explained_events(&r, "r1");
    let occ: Vec<&(String, String, (u64, u64), Option<String>)> = e1.iter().filter(|x| x.0 == "occlusion").collect();
    assert_eq!(occ.len(), 1, "{e1:?}");
    let (oa, ob) = occ[0].2;
    assert_eq!(occ[0].1, "candidate");
    assert!((150..=160).contains(&oa) && ob > oa && ob <= 172, "{e1:?}");
    // The box shows the region fully on the frame the occlusion ends.
    let obs = |f: u64| r["tracks"]["r1"]["observations"].as_array().unwrap().iter().find(|o| o["pos"] == f).unwrap().clone();
    assert!(obs(ob)["appearance_match"].as_f64().unwrap() >= 0.75 && obs(ob - 1)["appearance_match"].as_f64().unwrap() < 0.75, "{}", obs(ob));
    let rest: Vec<_> = e1.iter().filter(|x| x.0 != "occlusion").cloned().collect();
    assert_eq!(
        rest,
        [
            flash(30, 31),
            ev("transient_gap", "undetermined", 60, 62),
            flash(90, 92),
            ev("disappearance", "candidate", 130, 134),
            ev("reappearance", "undetermined", 134, 135),
            ev("transient_gap", "undetermined", 190, 191),
            ev("", "undetermined", 218, 220),
        ]
    );
    // No identity, piece or motion for r1 after its first loss.
    let t = &r["tracks"]["r1"];
    assert_eq!(t["pieces"].as_array().unwrap().len(), 1, "{}", t["pieces"]);
    assert!(t["observations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["pos"].as_u64().unwrap() >= 30)
        .all(|o| o["state"] != "visible" && o["velocity_px_s"].is_null()));
    // A window from 80: what it shows, at the same frames.
    let (code, w) = track(&input, &["--target", "r1", "--target", "r2", "--frames", "80..220"]);
    assert_eq!(code, 0, "{w}");
    assert_eq!(explained_events(&w, "r2"), explained_events(&r, "r2")[2..].to_vec());
    let w1 = explained_events(&w, "r1");
    assert_eq!(w1.iter().filter(|x| x.3.is_some()).map(|x| x.2).collect::<Vec<_>>(), [(90, 92)]);
    assert_eq!(w1.iter().filter(|x| x.0 == "occlusion").count(), 1, "{w1:?}");
    // A flash on a gap, then a loss before a hard cut: neither runs past the cut.
    let (code, c) = track(&stress().join("flash-then-cut"), &["--target", "r1"]);
    assert_eq!(code, 0, "{c}");
    assert_eq!(explained_events(&c, "r1"), [flash(40, 41), ev("", "undetermined", 58, 60)]);
    assert!(c["events"].as_array().unwrap().iter().any(|e| e["class"] == "cut" && e["frames"][0] == 60));
}

/// Many runs, gestures and object samples: exact totals, bounded lists, a bounded report.
#[test]
fn large_traces_give_exact_totals_and_bounded_lists() {
    let dir = tmp("motion_track", "scaling");
    retina::motion::rm04::write_some_seed(&dir, 1, |c| c.name == "trace-overlap").unwrap();
    let case = dir.join("trace-overlap");
    let n_runs = 20_000u64;
    let n_presses = 5_000u64;
    let mut rows = String::new();
    let row = |v: Value| serde_json::to_string(&v).unwrap() + "\n";
    let t = |f: u64| (f as f64 / 30.0 * 1e6).round() / 1e6;
    // Runs on the card that all overlap the jump at frame 24, opened and closed in order.
    let mut lines: Vec<(u64, Value)> = vec![];
    for i in 0..n_runs {
        let f0 = 2 + 18 * i / n_runs;
        lines.push((
            f0,
            json!({"f": f0, "t": t(f0), "ev": "anim_start", "id": "card.pulse", "run": i + 1, "target": "card", "dur": 26.0 / 30.0, "ease": "linear"}),
        ));
        lines.push((f0 + 26, json!({"f": f0 + 26, "t": t(f0 + 26), "ev": "anim_end", "id": "card.pulse", "run": i + 1, "interrupted": false})));
    }
    for i in 0..n_presses {
        let f0 = 1 + 44 * i / n_presses;
        lines.push((f0, json!({"f": f0, "t": t(f0), "ev": "down", "pointer": i, "target": "card"})));
        lines.push((f0 + 1, json!({"f": f0 + 1, "t": t(f0 + 1), "ev": "up", "pointer": i})));
    }
    // 210,000 object samples of the card (past the reader's 200,000 cap): every listed claim
    // compares its own interval through the index, and says that samples were left out.
    let n_obj = 210_000u64;
    for i in 0..n_obj {
        let f0 = i * 48 / n_obj;
        lines.push((f0, json!({"f": f0, "t": t(f0), "ev": "obj", "obj": "card", "bbox_px": [100.0, 70.0, 40.0, 40.0], "vis": true})));
    }
    lines.sort_by_key(|a| a.0);
    for (_, v) in lines {
        rows.push_str(&row(v));
    }
    std::fs::write(case.join("events.jsonl"), rows).unwrap();
    let started = std::time::Instant::now();
    let o = run(&["motion", "track", s(&case), "--target", "r1", "--json"]);
    let secs = started.elapsed().as_secs_f64();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout[..o.stdout.len().min(2000)]));
    assert!(o.stdout.len() < 4_000_000, "{} bytes", o.stdout.len());
    let r: Value = serde_json::from_slice(&o.stdout).unwrap();
    let a = &r["events"].as_array().unwrap().iter().find(|e| e["class"] == "position_jump").unwrap()["association"];
    assert_eq!(a["status"], "ambiguous", "{a}");
    assert_eq!(a["candidates_total"], n_runs, "{a}");
    assert!(a["candidates"].as_array().unwrap().len() <= 16, "{a}");
    assert_eq!(r["claims_total"], n_runs);
    assert!(r["claims"].as_array().unwrap().len() <= 1000);
    assert_eq!(r["claims_by_status"].as_object().unwrap().values().map(|v| v.as_u64().unwrap()).sum::<u64>(), n_runs);
    let pc = &r["claims"][0]["position_check"];
    assert_eq!(pc["kept_samples_dropped_by_the_reader"], n_obj - 200_000, "{pc}");
    assert!(pc["skipped"]["over_the_sample_limit"].as_u64().unwrap() > 0, "{pc}");
    assert!(["partly_compared", "contradicts", "insufficient"].contains(&pc["status"].as_str().unwrap()), "{pc}");
    assert_eq!(r["declared_positions"][0]["kept_samples_dropped_by_the_reader"], n_obj - 200_000);
    assert_eq!(r["releases_total"], n_presses);
    assert!(r["releases"].as_array().unwrap().len() <= 1000);
    assert_eq!(r["releases_by_status"].as_object().unwrap().values().map(|v| v.as_u64().unwrap()).sum::<u64>(), n_presses);
    assert!(secs < 60.0, "{secs} s");
}

/// The review regression controls (seed 3) through the evaluation script: `cargo test -p retina
/// --test motion_track -- --ignored rm04_review_controls`. Development evidence, not an
/// acceptance gate of the README.
#[test]
#[ignore = "the RM-04 review regression controls; run explicitly"]
fn rm04_review_controls() {
    let work = tmp("motion_track", "review-controls");
    std::fs::remove_dir(&work).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/motion_rm04_eval.py");
    let o = std::process::Command::new("python3").arg(script).args(["--retina", BIN, "--work", s(&work), "--seed", "3", "--strict"]).output().expect("python3");
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{out}\n{}", String::from_utf8_lossy(&o.stderr));
    assert!(!out.contains("NOT MET"), "{out}");
}

/// The acceptance criteria of bench/motion/rm04/README.md on the development set, through the
/// evaluation script (python3) with this build: `cargo test -p retina --test motion_track --
/// --ignored rm04_acceptance`. Heavy (every scene twice).
#[test]
#[ignore = "the full RM-04 evaluation; run explicitly"]
fn rm04_acceptance_criteria() {
    let work = tmp("motion_track", "acceptance");
    std::fs::remove_dir(&work).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/motion_rm04_eval.py");
    let o = std::process::Command::new("python3").arg(script).args(["--retina", BIN, "--work", s(&work), "--strict"]).output().expect("python3");
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{out}\n{}", String::from_utf8_lossy(&o.stderr));
    assert!(!out.contains("NOT MET"), "{out}");
}
