//! Retina Motion RM-02: `retina motion cadence` and `retina motion overhead` on the synthetic
//! labelled controls (`motion-rm02`). The labels are written beside the sessions by the
//! generator; no session references them and no command reads them. Every fixture is
//! generated here.
mod common;
use common::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn set(name: &str) -> (PathBuf, Value) {
    let dir = tmp("motion_cadence", name);
    let labels = retina::motion::rm02::write_set(&dir.join("set")).unwrap();
    (dir.join("set"), labels)
}

fn json_run(args: &[&str]) -> (i32, Value) {
    let o = run(args);
    let text = String::from_utf8_lossy(&o.stdout);
    let v = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.code().unwrap_or(-1), v)
}

fn cadence(p: &Path, extra: &[&str]) -> (i32, Value) {
    let mut a = vec!["motion", "cadence", s(p), "--json"];
    a.extend_from_slice(extra);
    json_run(&a)
}

/// Every labelled case: causes, alignment, drift, sync, gaps and expected period.
#[test]
fn labelled_controls_match() {
    let (root, labels) = set("labels");
    let mut failures = vec![];
    for c in labels["cases"].as_array().unwrap() {
        let name = c["case"].as_str().unwrap();
        let (code, r) = cadence(&root.join(c["input"].as_str().unwrap()), &[]);
        assert_eq!(code, 0, "{name}: {r}");
        let mut bad = |what: String| failures.push(format!("{name}: {what}"));
        if let Some(a) = c.get("alignment") {
            if &r["alignment"]["status"] != a {
                bad(format!("alignment {} != {a}", r["alignment"]["status"]));
            }
        }
        let tg = &r["observations"]["timing_gaps"];
        for k in ["gaps_total", "possible_total"] {
            if let Some(x) = c.get(k) {
                if &tg[k] != x {
                    bad(format!("{k} {} != {x}", tg[k]));
                }
            }
        }
        if let Some(x) = c.get("ambiguous_total") {
            if &tg["ambiguous_against_container"]["total"] != x {
                bad(format!("ambiguous {}", tg["ambiguous_against_container"]));
            }
        }
        if let Some(x) = c.get("missing_frames") {
            if json!([tg["missing_frames_min"], tg["missing_frames_max"]]) != *x {
                bad(format!("missing {} {}", tg["missing_frames_min"], tg["missing_frames_max"]));
            }
        }
        let t = &r["observations"]["timing"];
        if let Some(x) = c.get("constant_rate") {
            if &t["constant_rate"]["status"] != x {
                bad(format!("constant rate {}", t["constant_rate"]));
            }
        }
        if let Some(x) = c.get("admits_fps") {
            if !t["constant_rate"]["standard_rates_admitted"].as_array().unwrap().contains(x) {
                bad(format!("rates {}", t["constant_rate"]));
            }
        }
        if let Some(x) = c.get("expected") {
            let used = &t["expected_period"]["used"];
            let src = if used.is_null() { Value::Null } else { used["source"].clone() };
            if &src != x {
                bad(format!("expected {src} != {x}"));
            }
        }
        if let Some(x) = c.get("within_one_tick") {
            if &t["intervals"]["within_one_tick"] != x {
                bad("within one tick".into());
            }
        }
        for a in c["attribution"].as_array().into_iter().flatten() {
            let ev: Vec<&Value> =
                r["attribution"]["events"].as_array().unwrap().iter().filter(|e| e["observation"] == a["observation"] && e["frames"] == a["frames"]).collect();
            match ev.first() {
                None => bad(format!("no {} {} event", a["observation"], a["frames"])),
                Some(e) if e["cause"] != a["cause"] => bad(format!("cause {} != {} ({})", e["cause"], a["cause"], e["why"])),
                _ => {}
            }
        }
        if let Some(x) = c.get("drift_status") {
            if &r["alignment"]["drift"]["status"] != x {
                bad(format!("drift {}", r["alignment"]["drift"]));
            }
        }
        if let Some(x) = c.get("drift_ppm") {
            let d = &r["alignment"]["drift"];
            let (lo, hi) = (d["ppm_low"].as_f64().unwrap(), d["ppm_high"].as_f64().unwrap());
            if !(lo <= x.as_f64().unwrap() && x.as_f64().unwrap() <= hi) {
                bad(format!("drift bounds {d}"));
            }
        }
        if let Some(x) = c.get("loss_of_sync") {
            if &r["clock_quality"]["loss_of_sync"]["status"] != x {
                bad(format!("sync {}", r["clock_quality"]["loss_of_sync"]));
            }
        }
        if let Some(x) = c.get("offset_s") {
            if (r["alignment"]["offset_s"]["value"].as_f64().unwrap_or(f64::NAN) - x.as_f64().unwrap()).abs() > 0.005 {
                bad(format!("offset {}", r["alignment"]["offset_s"]));
            }
        }
        if let Some(x) = c.get("anchors_rejected") {
            let got: Vec<Value> = r["alignment"]["anchors_rejected"].as_array().unwrap().iter().map(|a| a["anchor"].clone()).collect();
            if json!(got) != *x {
                bad(format!("rejected {got:?}"));
            }
        }
        if let Some(x) = c.get("pauses_total") {
            if &r["observations"]["holds"]["pauses_total"] != x {
                bad("pauses".into());
            }
        }
        if c.get("no_events") == Some(&json!(true)) && !r["attribution"]["events"].as_array().unwrap().is_empty() {
            bad(format!("events {}", r["attribution"]["events"]));
        }
        if let Some(x) = c.get("covered_min") {
            let cf = &r["capture_coverage"]["covered_fraction"];
            if !cf[0].as_f64().is_some_and(|v| v >= x.as_f64().unwrap()) {
                bad(format!("coverage {}", r["capture_coverage"]));
            }
        }
        if let Some(x) = c.get("render_media_multiple") {
            if &r["observations"]["timing"]["render_cadence"]["whole_multiple"] != x {
                bad(format!("render cadence {}", r["observations"]["timing"]["render_cadence"]));
            }
        }
        if c.get("missing_unknown") == Some(&json!(true)) {
            let cc = &r["capture_coverage"];
            if !cc["missing_inside_media_s"].is_null() || !cc["covered_fraction"].is_null() || cc["status"] != "partial" {
                bad(format!("coverage {cc}"));
            }
        }
        if let Some(x) = c.get("offset_within") {
            let o = &r["alignment"]["offset_s"];
            let (v, b) = (o["value"].as_f64().unwrap_or(f64::NAN), o["bound_s"].as_f64().unwrap_or(f64::NAN));
            if !(v - b >= x[0].as_f64().unwrap() - 1e-9 && v + b <= x[1].as_f64().unwrap() + 1e-9) {
                bad(format!("offset interval {o}"));
            }
        }
        if let Some(x) = c.get("anchors_used") {
            if &r["alignment"]["anchors_used"] != x {
                bad(format!("anchors used {}", r["alignment"]["anchors_used"]));
            }
        }
        if let Some(x) = c.get("interactive_performance") {
            if !r["claims"]["interactive_performance"].as_str().unwrap().starts_with(x.as_str().unwrap()) {
                bad(format!("claims {}", r["claims"]));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    // The sessions never reference the labels.
    for e in std::fs::read_dir(&root).unwrap() {
        let m = e.unwrap().path().join("session.json");
        if m.is_file() {
            assert!(!std::fs::read_to_string(&m).unwrap().contains("labels"), "{}", m.display());
        }
    }
}

#[test]
fn overhead_pairs_match_their_labels() {
    let (root, labels) = set("overhead");
    for c in labels["overhead"].as_array().unwrap() {
        let mut a = vec!["motion", "overhead", "--json"];
        let mut paths: Vec<(String, PathBuf)> = vec![];
        for k in ["without", "with"] {
            for x in c[k].as_array().unwrap() {
                paths.push((format!("--{k}"), root.join(x.as_str().unwrap())));
            }
        }
        for (k, p) in &paths {
            a.push(k);
            a.push(s(p));
        }
        let (code, r) = json_run(&a);
        assert_eq!(code, 0, "{r}");
        assert_eq!(r["status"], c["status"], "{r}");
        if let Some(b) = c.get("frame_work_ms") {
            let m = r["overhead"]["render_value_median"]["median"].as_f64().unwrap();
            assert!(b[0].as_f64().unwrap() <= m && m <= b[1].as_f64().unwrap(), "{r}");
        }
    }
    let o = run(&["motion", "overhead", "--without", s(&root.join("overhead-without"))]);
    assert_eq!(o.status.code(), Some(2));
}

/// The 30-ticks-a-second case: RM-01's `intervals.constant` is true for a 2-tick interval among
/// 1-tick ones and for 24 fps rounded to the tick; cadence tells them apart from the raw ticks,
/// the quantization and the expected period, and counts no dropped frame from rounding alone.
#[test]
fn coarse_ticks_are_not_read_as_constant_or_as_drops() {
    let (root, _) = set("coarse");
    for case in ["coarse-ticks-drop", "coarse-ticks-24"] {
        let (_, v) = json_run(&["motion", "validate", s(&root.join(case).join("clip.mp4")), "--json"]);
        assert_eq!(v["media"]["intervals"]["constant"], json!(true), "{case}");
    }
    let (_, r) = cadence(&root.join("coarse-ticks-drop/clip.mp4"), &["--timing-only"]);
    let t = &r["observations"]["timing"];
    assert_eq!(t["tick_s"].as_f64().unwrap(), 1.0 / 30.0);
    assert_eq!(t["constant_rate"]["standard_rates_admitted"], json!([29.97002997]));
    let c = &t["expected_period"]["candidates"][0];
    assert_eq!((c["source"].clone(), c["consistent_with_timestamps"].clone()), (json!("mp4_sample_duration"), json!(false)));
    let g = &r["observations"]["timing_gaps"];
    assert_eq!((g["gaps_total"].clone(), g["possible_total"].clone()), (json!(0), json!(0)));
    let amb = &g["ambiguous_against_container"]["listed"][0];
    assert_eq!((amb["frames"].clone(), amb["pts"].clone(), amb["missing_frames"].clone()), (json!([29, 30]), json!([29, 31]), json!([1, 1])));
    assert_eq!(r["repeat_details"]["status"], json!("not_measured"));
    let (_, r) = cadence(&root.join("coarse-ticks-24/clip.mp4"), &["--timing-only"]);
    let t = &r["observations"]["timing"];
    assert!(t["constant_rate"]["standard_rates_admitted"].as_array().unwrap().contains(&json!(24.0)));
    assert_eq!(t["expected_period"]["used"]["source"], json!("mp4_sample_duration"));
    assert_eq!(r["observations"]["timing_gaps"]["gaps_total"], json!(0));
}

/// Recorded vs not recorded on this machine: a real, bounded paired run of the synthetic
/// workload. Only the shape is checked; the numbers are this machine's.
#[test]
fn a_real_paired_workload_run_is_compared() {
    let dir = tmp("motion_cadence", "workload");
    let (a, b) = (dir.join("without"), dir.join("with"));
    for (p, rec) in [(&a, false), (&b, true)] {
        let mut args = vec!["motion", "workload", "--out", s(p), "--seconds", "2", "--fps", "30", "--size", "160x96", "--json"];
        if rec {
            args.push("--record");
        }
        let (code, v) = json_run(&args);
        assert_eq!(code, 0, "{v}");
    }
    let (code, r) = json_run(&["motion", "overhead", "--without", s(&a), "--with", s(&b), "--json"]);
    assert_eq!(code, 0);
    assert!(["measured", "mismatch"].contains(&r["status"].as_str().unwrap()), "{r}");
    assert_eq!(r["without"][0]["render_rows"], json!(60));
    let (code, c) = cadence(&b, &[]);
    assert_eq!(code, 0, "{c}");
    assert_eq!(c["alignment"]["status"], json!("aligned"));
    assert_eq!(c["observations"]["timing"]["frames"], json!(60));
    assert_eq!(c["telemetry"]["render_frame"]["rows"], json!(60));
}

#[test]
fn invalid_sessions_and_usage() {
    let (root, _) = set("usage");
    let o = run(&["motion", "cadence", s(&root.join("missing")), "--json"]);
    assert_eq!(o.status.code(), Some(1));
    // An invalid session is reported (exit 3) and nothing is attributed.
    let bad = root.join("app-stall-labelled");
    std::fs::create_dir_all(&bad).unwrap();
    for f in ["clip.webm", "events.jsonl"] {
        std::fs::copy(root.join("app-stall").join(f), bad.join(f)).unwrap();
    }
    let mut m: Value = serde_json::from_str(&std::fs::read_to_string(root.join("app-stall/session.json")).unwrap()).unwrap();
    m["notes"] = json!({"expected": "SENTINEL"});
    std::fs::write(bad.join("session.json"), m.to_string()).unwrap();
    let (code, r) = cadence(&bad, &[]);
    assert_eq!(code, 3);
    assert_eq!(r["session_valid"], json!(false));
    assert!(!r.to_string().contains("SENTINEL"));
    assert!(r["attribution"]["events"].as_array().unwrap().iter().all(|e| e["cause"] == "unknown"));
    let o = run(&["motion", "cadence", s(&root.join("app-stall")), "--timing-only", "--repeat-search-window", "4"]);
    assert_eq!(o.status.code(), Some(2));
    let o = run(&["motion", "cadence", s(&root.join("app-stall"))]);
    let t = String::from_utf8_lossy(&o.stdout);
    assert!(t.contains("hold frames 30..60") && t.contains("app_stall"), "{t}");
}

/// The cadence report reuses the repeat evidence of `qa --repeat-details`.
#[test]
fn cadence_reuses_the_shared_repeat_evidence() {
    let (root, _) = set("shared");
    let clip = root.join("app-stall/clip.webm");
    let (_, c) = cadence(&root.join("app-stall"), &[]);
    let (_, q) = json_run(&["qa", s(&clip), "--json", "--brief", "--no-audio", "--repeat-details"]);
    for k in ["exact_adjacent", "near_identical", "inferred_stutter", "adjacent_coverage"] {
        let (a, b) = (&c["repeat_details"][k], &q["repeat_details"][k]);
        assert_eq!(a["runs_total"], b["runs_total"], "{k}");
        assert_eq!(a["eligible_pairs"], b["eligible_pairs"], "{k}");
    }
    assert_eq!(c["repeat_details"]["exact_adjacent"]["runs"][0]["frame_range"], json!([30, 60]));
}

/// The RM-01 set read by cadence: the same validity and exit status as `motion validate`, and
/// the image sequence's missing number is a gap of exactly one frame at the declared step.
#[test]
fn rm01_sessions_read_the_same() {
    let dir = tmp("motion_cadence", "rm01");
    let labels = retina::motion::fixtures::write_set(&dir.join("set")).unwrap();
    for c in labels["cases"].as_array().unwrap() {
        if c["platform"] == "unix" && !cfg!(unix) {
            continue;
        }
        let input = dir.join("set").join(c["input"].as_str().unwrap());
        let (vcode, v) = json_run(&["motion", "validate", s(&input), "--json"]);
        let (ccode, r) = cadence(&input, &["--timing-only"]);
        assert_eq!(vcode, ccode, "{}", c["case"]);
        assert_eq!(v["valid"], r["session_valid"], "{}", c["case"]);
        assert_eq!(v["errors"], r["errors"], "{}", c["case"]);
    }
    let (_, r) = cadence(&dir.join("set/gaps"), &[]);
    let t = &r["observations"]["timing_gaps"];
    assert_eq!(r["observations"]["timing"]["expected_period"]["used"]["source"], json!("manifest_step"));
    assert_eq!((t["gaps_total"].clone(), t["missing_frames_min"].clone(), t["missing_frames_max"].clone()), (json!(1), json!(1), json!(1)), "{t}");
    assert_eq!(r["repeat_details"]["status"], json!("unknown"));
}

/// R3: past the anchor cap, the manifest order does not change the answer.
#[test]
fn anchor_order_does_not_change_the_answer() {
    let (root, _) = set("anchor_order");
    let base: Value = serde_json::from_str(&std::fs::read_to_string(root.join("offset/session.json")).unwrap()).unwrap();
    let anchors: Vec<Value> = (0..1200)
        .map(|i| {
            let m = i as f64 * 0.002 + if i >= 1000 { 0.3 } else { 0.0 };
            json!({"engine_s": 100.0 + i as f64 * 0.002, "media_pts_s": m, "uncertainty_s": 0.002, "reference": format!("a{i}")})
        })
        .collect();
    let mut answers = vec![];
    for (name, rev) in [("in-order", false), ("reversed", true)] {
        let d = root.join(name);
        std::fs::create_dir_all(&d).unwrap();
        for f in ["clip.webm", "events.jsonl"] {
            std::fs::copy(root.join("offset").join(f), d.join(f)).unwrap();
        }
        let mut m = base.clone();
        let mut a = anchors.clone();
        if rev {
            a.reverse();
        }
        m["anchors"] = Value::Array(a);
        std::fs::write(d.join("session.json"), m.to_string()).unwrap();
        let (code, r) = cadence(&d, &["--timing-only"]);
        assert_eq!(code, 0, "{r}");
        answers.push((r["alignment"]["status"].clone(), r["alignment"]["confidence"].clone(), r["clock_quality"]["loss_of_sync"]["status"].clone()));
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0].0, json!("contradictory"));
    assert_eq!(answers[0].2, json!("detected"));
}

/// R5: runs aimed at different frame rates are not overhead.
#[test]
fn workload_target_rates_must_match() {
    let dir = tmp("motion_cadence", "targets");
    let (a, b) = (dir.join("w60"), dir.join("r30"));
    for (p, fps, rec) in [(&a, "60", false), (&b, "30", true)] {
        let mut args = vec!["motion", "workload", "--out", s(p), "--seconds", "2", "--fps", fps, "--size", "96x64", "--json"];
        if rec {
            args.push("--record");
        }
        let (code, v) = json_run(&args);
        assert_eq!(code, 0, "{v}");
    }
    let (code, r) = json_run(&["motion", "overhead", "--without", s(&a), "--with", s(&b), "--json"]);
    assert_eq!(code, 0);
    assert_eq!(r["status"], json!("mismatch"), "{r}");
    assert!(r["checks"]["mismatch"].to_string().contains("target rate differs"), "{r}");
}
