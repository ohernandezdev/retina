//! Retina Motion RM-01: motion/0.1 sessions read by `retina motion validate`, checked against the
//! synthetic set's labels (which the validator never reads). Every fixture is generated here.
mod common;
use common::*;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn set(name: &str) -> (PathBuf, Value) {
    let dir = tmp("motion", name);
    let labels = retina::motion::fixtures::write_set(&dir.join("set")).unwrap();
    (dir.join("set"), labels)
}

fn validate(args: &[&str]) -> (i32, Value) {
    let mut a = vec!["motion", "validate"];
    a.extend_from_slice(args);
    a.push("--json");
    let o = run(&a);
    let text = String::from_utf8_lossy(&o.stdout);
    let v: Value = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{a:?}: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.code().unwrap_or(-1), v)
}

fn codes(v: &Value, key: &str) -> BTreeSet<String> {
    v[key].as_array().unwrap().iter().map(|e| e["code"].as_str().unwrap().to_string()).collect()
}

fn close(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-6,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| close(p, q)),
        _ => a == b,
    }
}

/// Every labeled case: validity and error codes, the expected warnings, run statuses and their
/// engine frame and time ranges, coverage and the media's timing.
#[test]
fn synthetic_set_matches_its_labels() {
    let (root, labels) = set("labels");
    let mut checked = 0;
    for c in labels["cases"].as_array().unwrap() {
        if c["platform"] == "unix" && !cfg!(unix) {
            continue;
        }
        let name = c["case"].as_str().unwrap();
        let input = root.join(c["input"].as_str().unwrap());
        let (code, r) = validate(&[s(&input)]);
        let errors = codes(&r, "errors");
        let warnings = codes(&r, "warnings");
        if c["expect"] == "valid" {
            assert_eq!((code, r["valid"].clone()), (0, json!(true)), "{name}: {errors:?}");
            let want: BTreeSet<String> = c["warning_codes"].as_array().unwrap().iter().map(|w| w.as_str().unwrap().to_string()).collect();
            assert_eq!(warnings, want, "{name}");
        } else {
            assert_eq!((code, r["valid"].clone()), (3, json!(false)), "{name}");
            for e in c["error_codes"].as_array().unwrap() {
                assert!(errors.contains(e.as_str().unwrap()), "{name}: {errors:?}");
            }
            checked += 1;
            continue;
        }
        // Media timing.
        let m = &c["media"];
        assert_eq!(r["media"]["frames"], m["frames"], "{name}");
        assert!(close(&r["media"]["first_pts_s"], &m["first_pts_s"]), "{name}: {}", r["media"]);
        if !m["constant"].is_null() {
            assert_eq!(r["media"]["intervals"]["constant"], m["constant"], "{name}");
        }
        if !m["time_base"].is_null() {
            assert_eq!(r["media"]["time_base"], m["time_base"], "{name}");
        }
        if !m["missing_numbers"].is_null() {
            assert_eq!(r["media"]["missing_numbers"], m["missing_numbers"], "{name}");
        }
        // Coverage.
        assert_eq!(r["animations"]["coverage"], c["coverage"], "{name}");
        assert_eq!(r["animations"]["never_triggered"], c["never_triggered"], "{name}");
        if !c["not_observed"].is_null() {
            assert_eq!(r["animations"]["not_observed"], c["not_observed"], "{name}");
        }
        // Runs: the labeled ranges are the start and end rows of each run, in engine frames and
        // engine seconds.
        let runs = r["animations"]["runs"].as_array().cloned().unwrap_or_default();
        let want = c["expected_ranges"].as_array().cloned().unwrap_or_default();
        assert_eq!(runs.len(), want.len(), "{name}: {runs:?}");
        for (got, w) in runs.iter().zip(&want) {
            assert_eq!((&got["id"], &got["run"], &got["status"]), (&w["id"], &w["run"], &w["status"]), "{name}");
            if let Some([a, b]) = w["engine_frames"].as_array().map(|a| [a[0].clone(), a[1].clone()]) {
                assert_eq!((&got["start"]["f"], &got["end"]["f"]), (&a, &b), "{name}");
            }
            if let Some(es) = w["engine_s"].as_array() {
                assert!(close(&got["start"]["t"], &es[0]) && close(&got["end"]["t"], &es[1]), "{name}: {got}");
            }
        }
        if let Some(g) = c.get("trace_gaps") {
            let marked: Vec<Value> = r["trace"]["marked_gaps"].as_array().unwrap().iter().map(|x| x["frames"].clone()).collect();
            assert_eq!(json!(marked), g["marked"], "{name}");
            assert_eq!(r["trace"]["unmarked_gaps"], g["unmarked"], "{name}");
        }
        checked += 1;
    }
    assert!(checked >= 27, "{checked}");
}

/// The two clean controls are byte-identical replays: their reports differ only by path.
#[test]
fn clean_controls_replay_identically() {
    let (root, _) = set("controls");
    let strip = |mut v: Value| {
        v["input"]["session"] = Value::Null;
        v
    };
    let (_, a) = validate(&[s(&root.join("clean-a"))]);
    let (_, b) = validate(&[s(&root.join("clean-b"))]);
    assert_eq!(strip(a.clone()), strip(b));
    // Engine frame ids and video positions stay apart; the frame counts are compared, not mapped.
    assert_eq!(a["checks"]["engine_frames_vs_media_frames"]["equal"], json!(true));
    assert_eq!(a["alignment"]["status"], json!("not_performed"));
    assert!(a["claims"]["interactive_performance"].as_str().unwrap().starts_with("not_supported"));
    assert!(a["claims"]["causality"].as_str().unwrap().starts_with("not_established"));
    // Inputs: press, release and consumption, each on its own frame.
    let i = &a["inputs"][0];
    assert_eq!(
        (i["press"]["f"].clone(), i["release"]["f"].clone(), i["release_kind"].clone(), i["consumed"]["f"].clone()),
        (json!(2), json!(3), json!("tap"), json!(3))
    );
    // Silence means inactive: declared omitted and the trace is complete.
    let badge = a["objects"]["tracks"].as_array().unwrap().iter().find(|t| t["obj"] == "badge").unwrap();
    assert_eq!((badge["silent_frames"].clone(), badge["silent_frames_mean"].clone()), (json!(22), json!("inactive")));
    // A missing telemetry value is counted as missing, not as zero.
    assert_eq!(a["telemetry"]["frame_cpu_ms"], json!({"values": 29, "missing": 1, "status": "recorded"}));
    // Several rows per frame are kept.
    assert!(a["trace"]["engine_frames"]["max_rows_per_frame"].as_u64().unwrap() >= 4);
}

/// The generator writes the same bytes every time.
#[test]
fn fixtures_are_reproducible() {
    let a = tmp("motion", "repro_a");
    let b = tmp("motion", "repro_b");
    retina::motion::fixtures::write_set(&a).unwrap();
    retina::motion::fixtures::write_set(&b).unwrap();
    fn files(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let meta = std::fs::symlink_metadata(&p).unwrap();
            if meta.is_dir() {
                files(root, &p, out);
            } else if meta.is_file() {
                out.push((p.strip_prefix(root).unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap()));
            }
        }
    }
    let (mut x, mut y) = (vec![], vec![]);
    files(&a, &a, &mut x);
    files(&b, &b, &mut y);
    x.sort();
    y.sort();
    assert!(x.len() > 50);
    assert_eq!(x, y);
}

/// Variable spacing and a nonzero start keep their own timestamps; positions are presentation
/// order; the same stream read by `retina probe` has the same packet times.
#[test]
fn vfr_offset_timeline_keeps_the_stored_timestamps() {
    let (root, labels) = set("vfr");
    let clip = root.join("vfr-offset/clip.mp4");
    // As a bare video: no clock, no trace, coverage unknown.
    let (code, r) = validate(&[s(&clip), "--timeline"]);
    assert_eq!(code, 0);
    assert_eq!(r["input"]["kind"], json!("bare_video"));
    assert_eq!(r["animations"]["coverage"], json!("unknown"));
    assert_eq!(r["claims"]["event_coverage"], json!("unknown: no event trace"));
    let tl = r["media"]["timeline"].as_array().unwrap();
    let ticks = retina::motion::fixtures::VFR_TICKS;
    let mut pts = (retina::motion::fixtures::VFR_DELAY_S * 90_000.0).round() as i64;
    for (i, f) in tl.iter().enumerate() {
        assert_eq!(f["pos"], json!(i));
        assert_eq!(f["pts"], json!(pts), "{f}");
        assert_eq!(f["dur"], json!(ticks[i]));
        pts += ticks[i] as i64;
    }
    assert_eq!(r["media"]["time_base"], json!("1/90000"));
    // The labeled recorder gap is the interval between the two positions it names.
    let gap = &labels["cases"].as_array().unwrap().iter().find(|c| c["case"] == "vfr-offset").unwrap()["recorder_gap"];
    let (a, b) = (gap["positions"][0].as_u64().unwrap() as usize, gap["positions"][1].as_u64().unwrap() as usize);
    assert!(close(&gap["media_s"], &json!([tl[a]["pts_s"], tl[b]["pts_s"]])), "{gap}");
    assert_eq!(tl[b]["pts"].as_i64().unwrap() - tl[a]["pts"].as_i64().unwrap(), 9000);
    assert_eq!(r["media"]["intervals"]["max_s"], json!(0.1));
    assert_eq!(r["media"]["intervals"]["constant"], json!(false));
    // The ffprobe-compatible reader agrees on every packet time.
    let o = run(&["probe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts", "-of", "csv=p=0", s(&clip)]);
    let probed: Vec<i64> = String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().parse().unwrap()).collect();
    let ours: Vec<i64> = tl.iter().map(|f| f["pts"].as_i64().unwrap()).collect();
    assert_eq!(probed, ours);
    // In its session: engine frames start at 5000 and are not video positions.
    let (_, r) = validate(&[s(&root.join("vfr-offset"))]);
    assert_eq!(r["trace"]["engine_frames"]["first"], json!(5000));
    assert_eq!(r["alignment"]["anchors_allow"], json!("an offset estimate only (one anchor cannot show drift)"));
    assert_eq!(r["telemetry"]["present_ms"]["missing"], json!(1));
}

/// A manifest without media is paired with a video on the command line; nothing is written.
#[test]
fn media_is_paired_without_editing_the_session() {
    let (root, _) = set("pair");
    let dir = root.join("clean-a");
    let manifest = dir.join("session.json");
    let mut m: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    m.as_object_mut().unwrap().remove("media");
    std::fs::write(&manifest, serde_json::to_vec_pretty(&m).unwrap()).unwrap();
    let before: Vec<(PathBuf, Vec<u8>)> =
        ["session.json", "events.jsonl", "clip.mp4"].iter().map(|f| (dir.join(f), std::fs::read(dir.join(f)).unwrap())).collect();
    let (code, r) = validate(&[s(&dir)]);
    assert_eq!(code, 0);
    assert!(codes(&r, "warnings").contains("media_absent"));
    assert!(r["media"].is_null());
    let (code, r) = validate(&[s(&dir), "--media", s(&dir.join("clip.mp4"))]);
    assert_eq!(code, 0, "{r}");
    assert_eq!(r["media"]["origin"], json!("cli"));
    assert_eq!(r["media"]["frames"], json!(30));
    assert!(!codes(&r, "warnings").contains("media_absent"));
    for (p, b) in before {
        assert_eq!(std::fs::read(&p).unwrap(), b, "{} changed", p.display());
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, "a file was added");
    // A manifest that names media refuses a second one (exit 2), and so does a bare video.
    let (code, r) = validate(&[s(&root.join("clean-b")), "--media", s(&dir.join("clip.mp4"))]);
    assert_eq!((code, r["usage"].clone()), (2, json!(true)));
    let (code, _) = validate(&[s(&root.join("bare/clip.mp4")), "--media", s(&dir.join("clip.mp4"))]);
    assert_eq!(code, 2);
    let (code, r) = validate(&[s(&root.join("no-such-session"))]);
    assert_eq!(code, 1);
    assert!(r["error"].is_string());
}

/// Labels stay out of runtime input: an unreferenced labels file next to a session changes
/// nothing; a label inside the manifest or the trace is refused.
#[test]
fn labels_are_separate_from_runtime_input() {
    let (root, _) = set("labels_apart");
    let (_, before) = validate(&[s(&root.join("interrupt"))]);
    std::fs::copy(root.join("labels/labels.json"), root.join("interrupt/labels.json")).unwrap();
    let (_, after) = validate(&[s(&root.join("interrupt"))]);
    assert_eq!(before, after);
    // The report carries no label vocabulary.
    let text = after.to_string();
    for k in ["expected_ranges", "clean_control", "error_codes", "ground_truth"] {
        assert!(!text.contains(k), "{k}");
    }
    for case in ["invalid-label-trace", "invalid-label-manifest"] {
        let (code, r) = validate(&[s(&root.join(case))]);
        assert_eq!(code, 3);
        assert!(codes(&r, "errors").contains("label_in_runtime_input"));
    }
}

/// Inputs that must not hang or grow: a FIFO named as media, an endless line.
#[test]
fn hostile_references_and_lines_are_bounded() {
    let dir = tmp("motion", "hostile");
    let m = json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": 30, "events": "events.jsonl"});
    std::fs::write(dir.join("session.json"), m.to_string()).unwrap();
    let mut long = String::from("{\"f\":0,\"obj\":\"p\",\"pad\":\"");
    long.push_str(&"x".repeat(retina::motion::trace::MAX_LINE_BYTES + 10));
    long.push_str("\"}\n");
    std::fs::write(dir.join("events.jsonl"), long).unwrap();
    let (code, r) = validate(&[s(&dir)]);
    assert_eq!(code, 3);
    assert!(codes(&r, "errors").contains("line_too_long"));
    #[cfg(unix)]
    {
        let fifo = dir.join("pipe.mp4");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let m = json!({"schema": "motion/0.1", "mode": "imported", "clock": "wall", "media": "pipe.mp4"});
        std::fs::write(dir.join("session.json"), m.to_string()).unwrap();
        let (code, r) = validate(&[s(&dir)]);
        assert_eq!(code, 3);
        assert!(codes(&r, "errors").contains("path_not_file"));
    }
}

/// The new command does not change the existing ones.
#[test]
fn existing_commands_are_unchanged() {
    let o = run(&["--help"]);
    let help = String::from_utf8_lossy(&o.stdout);
    for c in ["analyze", "audio", "qa", "trim", "concat", "mux", "convert", "burn", "inspect", "sheet", "info", "motion"] {
        assert!(help.contains(&format!("  {c}")), "{c} missing from --help");
    }
    let o = run(&["motion", "validate", "--help"]);
    let h = String::from_utf8_lossy(&o.stdout);
    assert!(h.contains("Exit status: 0 valid") && h.contains("--media"), "{h}");
    let o = run(&["motion", "--help"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("Not part of a release"));
    // `gen g1` is still accepted beside the motion set.
    let d = tmp("motion", "gen_choice");
    let o = run(&["gen", "--scenario", "motion-rm01", "--seed", "2", "--out", s(&d.join("x"))]);
    assert_eq!(o.status.code(), Some(1));
}
