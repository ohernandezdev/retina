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

/// A session directory with a manifest and a trace (no media).
fn session(dir: &Path, manifest: &Value, rows: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("session.json"), serde_json::to_vec(manifest).unwrap()).unwrap();
    std::fs::write(dir.join("events.jsonl"), rows).unwrap();
}

/// The text report (no --json).
fn validate_text(args: &[&str]) -> (i32, String, String) {
    let mut a = vec!["motion", "validate"];
    a.extend_from_slice(args);
    let o = run(&a);
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
}

/// Peak resident memory of the largest child process this test binary has waited for, bytes.
#[cfg(target_os = "linux")]
fn children_max_rss() -> u64 {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: getrusage writes the struct it is given.
    assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut u) }, 0);
    u.ru_maxrss as u64 * 1024
}

/// R1: 12,000 concurrently open runs of one animation. Each run keeps an exact overlap count and
/// at most four overlapped ids; the report lists the first runs and counts them all, so output
/// and memory stay linear in the trace (the earlier build needed more than 4 GiB here).
#[test]
fn many_concurrent_runs_stay_linear() {
    let dir = tmp("motion", "concurrent");
    let m = json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": 30, "events": "events.jsonl"});
    let n = 12_000;
    let rows: String = (0..n).map(|i| format!("{{\"f\":0,\"ev\":\"anim_start\",\"id\":\"a\",\"run\":{i}}}\n")).collect();
    session(&dir, &m, &rows);
    let t0 = std::time::Instant::now();
    let o = run(&["motion", "validate", s(&dir), "--json"]);
    let wall = t0.elapsed();
    assert_eq!(o.status.code(), Some(0));
    let r: Value = serde_json::from_slice(&o.stdout).unwrap();
    let a = &r["animations"];
    assert_eq!((a["runs_total"].clone(), a["runs_listed"].clone()), (json!(n), json!(10_000)));
    assert_eq!(a["status_counts"]["incomplete"], json!(n));
    let last = &a["runs"][9_999];
    assert_eq!(last["overlapped"], json!({"count": 9_999, "sample": [0, 1, 2, 3], "truncated": true}));
    // Bounded output: about 3 MB here (the earlier build printed 37 MB for 4,000 runs).
    assert!(o.stdout.len() < 8 << 20, "{} bytes", o.stdout.len());
    let text = validate_text(&[s(&dir)]).1;
    assert!(text.lines().count() < 300 && text.contains("... 11980 more"), "{}", text.len());
    #[cfg(target_os = "linux")]
    assert!(children_max_rss() < 1 << 30, "{} bytes", children_max_rss());
    assert!(wall.as_secs() < 60, "{wall:?}");
}

/// R5: catalog, run, region and channel lookups are hash lookups: large but valid inputs stay
/// fast (each was quadratic before).
#[test]
fn large_catalogs_runs_and_channels_stay_linear() {
    let dir = tmp("motion", "scaling");
    let names: Vec<String> = (0..40_000).map(|i| format!("anim.{i}")).collect();
    let channels: Vec<Value> = (0..4_000).map(|i| json!({"channel": format!("c{i}"), "unit": "ms"})).collect();
    let regions: Vec<Value> = (0..4_000).map(|i| json!({"id": format!("r{i}"), "bbox": [0, 0, 1, 1]})).collect();
    let m = json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": 30, "events": "events.jsonl",
        "animations": names, "telemetry": channels, "regions": regions});
    let mut rows = String::new();
    for i in 0..20_000 {
        rows.push_str(&format!("{{\"f\":{i},\"ev\":\"anim_start\",\"id\":\"anim.{i}\",\"run\":1}}\n{{\"f\":{i},\"ev\":\"anim_end\",\"id\":\"anim.{i}\",\"run\":1,\"interrupted\":false}}\n"));
        for c in 0..10 {
            rows.push_str(&format!("{{\"f\":{i},\"ev\":\"telemetry\",\"channel\":\"c{}\",\"value\":1}}\n", (i * 10 + c) % 4_000));
        }
    }
    session(&dir, &m, &rows);
    let t0 = std::time::Instant::now();
    let (code, r) = validate(&[s(&dir)]);
    let wall = t0.elapsed();
    assert_eq!(code, 0, "{}", r["errors"]);
    assert_eq!(r["animations"]["runs_total"], json!(20_000));
    assert_eq!(r["animations"]["not_observed"].as_array().unwrap().len(), 20_000);
    assert_eq!(r["telemetry"]["c0"]["values"], json!(50));
    assert!(wall.as_secs() < 60, "{wall:?}");
}

/// R2: evaluation labels at any depth of the manifest and of a trace row are refused, and a
/// sentinel under them never reaches the report, valid or not, JSON or text.
#[test]
fn nested_labels_are_refused_and_never_echoed() {
    const SENTINEL: &str = "RM01-SENTINEL-7f3a";
    let dir = tmp("motion", "nested_labels");
    let m = json!({
        "schema": "motion/0.1", "mode": "fixed_offscreen", "clock": {"kind": "simulation", "expected": SENTINEL}, "step_num": 1, "step_den": 30,
        "events": "events.jsonl", "frames": 2,
        "build": {"name": "synthetic", "expected": SENTINEL, "meta": [{"ok": 1}, {"ground_truth": {"deep": SENTINEL}}]},
        "notes": {"labels": [SENTINEL]},
        "regions": [{"id": "r", "bbox": [0, 0, 1, 1], "label": SENTINEL, "colour": "blue"}],
        "anchors": [{"engine_s": 0.0, "media_pts_s": 0.0, "uncertainty_s": 0.01, "reference": "flash", "injected": SENTINEL, "extra": 1}],
        "telemetry": [{"channel": "c", "unit": "ms", "fault": SENTINEL, "rate": 60}],
        "capture": {"source": "offscreen_render", "ground_truth": SENTINEL},
        "custom": {"x": [{"faults": SENTINEL}]},
    });
    let rows = format!(
        "{{\"f\":0,\"obj\":\"p\",\"meta\":{{\"expected\":\"{SENTINEL}\"}}}}\n{{\"f\":1,\"obj\":\"p\",\"x\":[{{\"injected_faults\":[\"{SENTINEL}\"]}}]}}\n"
    );
    session(&dir, &m, &rows);
    let (code, r) = validate(&[s(&dir)]);
    assert_eq!(code, 3);
    let text = r.to_string();
    assert!(!text.contains(SENTINEL), "the sentinel leaked: {text}");
    let label_errors: Vec<&Value> = r["errors"].as_array().unwrap().iter().filter(|e| e["code"] == "label_in_runtime_input").collect();
    let fields: BTreeSet<&str> = label_errors.iter().filter_map(|e| e["field"].as_str()).collect();
    for f in [
        "clock.expected",
        "build.expected",
        "build.meta[1].ground_truth",
        "notes.labels",
        "regions[0].label",
        "anchors[0].injected",
        "telemetry[0].fault",
        "capture.ground_truth",
        "custom.x[0].faults",
        "meta.expected",
        "x[0].injected_faults",
    ] {
        assert!(fields.contains(f), "{f} not reported: {fields:?}");
    }
    // Free-form metadata is echoed without its labels; unknown keys in regions, anchors and
    // telemetry are warned about.
    assert_eq!(r["declared"]["build"], json!({"name": "synthetic", "meta": [{"ok": 1}, {}]}));
    let warned: BTreeSet<&str> =
        r["warnings"].as_array().unwrap().iter().filter(|w| w["code"] == "unknown_field").filter_map(|w| w["field"].as_str()).collect();
    for f in ["regions[0].colour", "anchors[0].extra", "telemetry[0].rate", "custom"] {
        assert!(warned.contains(f), "{f}: {warned:?}");
    }
    // Both rows were rejected, once each: nothing is inferred.
    assert_eq!(r["trace"]["bad_rows"], json!(2));
    let (code, out, err) = validate_text(&[s(&dir)]);
    assert_eq!(code, 3);
    assert!(!out.contains(SENTINEL) && !err.contains(SENTINEL));
}

/// R4: a trace whose rows were rejected is never complete, and nothing is inferred from an
/// invalid session, in the JSON and in the text.
#[test]
fn rejected_rows_and_invalid_sessions_infer_nothing() {
    let root = tmp("motion", "rejected");
    let base = json!({"schema": "motion/0.1", "mode": "fixed_offscreen", "clock": "simulation", "step_num": 1, "step_den": 30, "events": "events.jsonl",
        "frames": 4, "animations": ["a", "b"], "inactive_policy": "omitted"});
    let samples: String = (0..4).map(|f| format!("{{\"f\":{f},\"obj\":\"p\",\"x\":0,\"y\":0}}\n")).collect();
    // `b` ran, but with a run id the format refuses.
    let bad = samples
        .replace("{\"f\":1,", "{\"f\":1,\"ev\":\"anim_start\",\"id\":\"b\",\"run\":1.5}\n{\"f\":1,")
        .replace("{\"f\":3,", "{\"f\":3,\"ev\":\"anim_end\",\"id\":\"b\",\"run\":1.5,\"interrupted\":false}\n{\"f\":3,");
    session(&root.join("rows"), &base, &bad);
    let (code, r) = validate(&[s(&root.join("rows"))]);
    assert_eq!(code, 3);
    assert_eq!((r["trace"]["complete"].clone(), r["trace"]["bad_rows"].clone()), (json!(false), json!(2)));
    assert_eq!((r["animations"]["coverage"].clone(), r["animations"]["never_triggered"].clone()), (json!("unknown"), Value::Null));
    assert_eq!(r["objects"]["silence_means"], json!("unknown"));
    assert_eq!(r["claims"]["event_coverage"], json!("unknown: the trace is incomplete"));
    let (_, text, _) = validate_text(&[s(&root.join("rows"))]);
    assert!(text.contains("coverage: unknown") && !text.contains("never triggered"), "{text}");
    // A complete trace in a session that is invalid for another reason infers nothing either.
    let mut m = base.clone();
    m["coordinates"] = json!({"origin": "middle"});
    session(&root.join("manifest"), &m, &samples);
    let (code, r) = validate(&[s(&root.join("manifest"))]);
    assert_eq!(code, 3);
    assert_eq!(r["trace"]["complete"], json!(true));
    assert_eq!(r["animations"]["never_triggered"], Value::Null);
    assert!(r["animations"]["coverage_unknown_because"].as_str().unwrap().contains("invalid"));
    assert_eq!(r["objects"]["silence_means"], json!("unknown"));
    assert_eq!(r["claims"]["event_coverage"], json!("unknown: the session is invalid"));
    let (_, text, _) = validate_text(&[s(&root.join("manifest"))]);
    assert!(text.contains("coverage: unknown") && text.contains("object silence: unknown"), "{text}");
    // The same rows in a valid session: complete, both animations never triggered, inactive.
    session(&root.join("valid"), &base, &samples);
    let (code, r) = validate(&[s(&root.join("valid"))]);
    assert_eq!(code, 0);
    assert_eq!(r["animations"]["never_triggered"], json!(["a", "b"]));
    assert_eq!(r["objects"]["silence_means"], json!("inactive"));
}

/// Matroska with H.264 written by Retina's own muxer, block times in ticks of `scale` ns.
fn mkv(path: &Path, ticks: &[i64], scale: u64) {
    use retina::media::encode::{EncodeOpts, H264Writer};
    use retina::media::mkvmux::{self, Block, VCodec, VTrack};
    use retina::util::Rgb;
    let mut enc = H264Writer::new(64, 48, 30.0, &EncodeOpts { qp: 30, keyint: 30, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(64, 48);
    for i in 0..ticks.len() {
        fill(&mut img, 0, 0, 64, 48, [(i * 7) as u8, 60, 90]);
        enc.push_rgb(&img).unwrap();
    }
    let (sps, pps, samples) = enc.into_parts().unwrap();
    let blocks = samples
        .into_iter()
        .zip(ticks)
        .map(|(sm, &t)| Block {
            track: 1,
            ms: t,
            key: sm.sync,
            data: match sm.src {
                retina::media::mux::Src::Mem(d) => d,
                _ => unreachable!(),
            },
            discard_ns: 0,
            additional: None,
        })
        .collect();
    let v = VTrack {
        codec: VCodec::H264(mkvmux::avcc(&sps, &pps)),
        width: 64,
        height: 48,
        display: None,
        color: None,
        default_ns: None,
        alpha: false,
        prim_trc: (None, None),
        tags: Default::default(),
    };
    mkvmux::write(path, false, Some(&v), None, blocks, &[]).unwrap();
    if scale != 1_000_000 {
        // The muxer writes TimestampScale 1,000,000 as a 3-byte unsigned integer; the block and
        // cluster times are already the ticks wanted, so only the scale changes.
        assert!(scale < 1 << 24);
        let mut b = std::fs::read(path).unwrap();
        let from = [0x2A, 0xD7, 0xB1, 0x83, 0x0F, 0x42, 0x40];
        let at = b.windows(7).position(|w| w == from).expect("TimestampScale element");
        b[at + 4..at + 7].copy_from_slice(&(scale as u32).to_be_bytes()[1..]);
        std::fs::write(path, b).unwrap();
    }
}

fn timeline_pts(r: &Value) -> Vec<i64> {
    r["media"]["timeline"].as_array().unwrap().iter().map(|f| f["pts"].as_i64().unwrap()).collect()
}

fn probe_pts(path: &Path) -> Vec<i64> {
    let o = run(&["probe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts", "-of", "csv=p=0", s(path)]);
    String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().parse().unwrap()).collect()
}

/// R3: Matroska timing in the file's own TimestampScale ticks: 30 fps at 1 ms ticks is constant
/// (33 and 34 ms), true variable spacing and a nonzero start stay, a non-default scale keeps its
/// own ticks.
#[test]
fn matroska_keeps_its_own_timestamps() {
    let dir = tmp("motion", "matroska");
    // 30 fps CFR at the default 1 ms scale: what FFmpeg and browsers write.
    let cfr: Vec<i64> = (0..30).map(|i| (i as f64 * 1000.0 / 30.0).round() as i64).collect();
    mkv(&dir.join("cfr30.mkv"), &cfr, 1_000_000);
    let (code, r) = validate(&[s(&dir.join("cfr30.mkv")), "--timeline"]);
    assert_eq!(code, 0, "{}", r["errors"]);
    let md = &r["media"];
    assert_eq!((md["time_base"].clone(), md["timestamp_scale_ns"].clone()), (json!("1/1000"), json!(1_000_000)));
    assert_eq!(md["intervals"]["constant"], json!(true), "{md}");
    assert_eq!((md["intervals"]["min_ticks"].clone(), md["intervals"]["max_ticks"].clone()), (json!(33), json!(34)));
    assert_eq!(timeline_pts(&r), cfr);
    assert_eq!(probe_pts(&dir.join("cfr30.mkv")), cfr, "retina probe prints the same packet times");
    // True variable spacing and a 0.25 s start.
    let vfr = [250, 267, 283, 317, 333, 433, 450, 467];
    mkv(&dir.join("vfr.mkv"), &vfr, 1_000_000);
    let (_, r) = validate(&[s(&dir.join("vfr.mkv")), "--timeline"]);
    let md = &r["media"];
    assert_eq!(md["intervals"]["constant"], json!(false));
    assert_eq!((md["first_pts"].clone(), md["first_pts_s"].clone(), md["intervals"]["max_s"].clone()), (json!(250), json!(0.25), json!(0.1)));
    assert_eq!(timeline_pts(&r), vfr);
    assert_eq!(probe_pts(&dir.join("vfr.mkv")), vfr);
    // A non-default TimestampScale (0.1 ms): 30 fps from 0.25 s, in 1/10000 ticks.
    let fine: Vec<i64> = (0..30).map(|i| 2_500 + (i as f64 * 10_000.0 / 30.0).round() as i64).collect();
    mkv(&dir.join("scale100us.mkv"), &fine, 100_000);
    let (_, r) = validate(&[s(&dir.join("scale100us.mkv")), "--timeline"]);
    let md = &r["media"];
    assert_eq!((md["time_base"].clone(), md["timestamp_scale_ns"].clone()), (json!("1/10000"), json!(100_000)));
    assert_eq!((md["first_pts"].clone(), md["first_pts_s"].clone()), (json!(2_500), json!(0.25)));
    assert_eq!(md["intervals"]["constant"], json!(true));
    assert_eq!(timeline_pts(&r), fine);
    let last = &md["timeline"][29];
    assert!(close(&last["pts_s"], &json!(1.2167)), "{last}");
    // A scale that is not a whole fraction of a second's unit keeps its exact ratio.
    mkv(&dir.join("odd.mkv"), &[0, 100, 200], 333_333);
    let (_, r) = validate(&[s(&dir.join("odd.mkv"))]);
    assert_eq!(r["media"]["time_base"], json!("333333/1000000000"));
    assert_eq!(r["media"]["last_pts_s"], json!(0.0666666));
}

/// R3: a constant-rate WebM written by Retina's VP9 encoder (as FFmpeg would) is constant.
#[cfg(not(windows))]
#[test]
fn webm_constant_rate_is_constant() {
    let dir = tmp("motion", "webm");
    let out = dir.join("cfr30.webm");
    let o = run(&["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=64x48:r=30:d=1", "-c:v", "libvpx-vp9", s(&out)]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let (code, r) = validate(&[s(&out), "--timeline"]);
    assert_eq!(code, 0);
    assert_eq!(r["media"]["time_base"], json!("1/1000"));
    assert_eq!(r["media"]["intervals"]["constant"], json!(true));
    assert_eq!(r["media"]["frames"], json!(30));
    assert_eq!(timeline_pts(&r), probe_pts(&out));
}
