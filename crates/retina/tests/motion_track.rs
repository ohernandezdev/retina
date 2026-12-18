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
    assert_eq!(run(&["gen", "--scenario", "motion-rm04", "--seed", "3", "--out", s(&dir.join("x"))]).status.code(), Some(2));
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
