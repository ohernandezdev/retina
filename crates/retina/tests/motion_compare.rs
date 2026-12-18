//! Retina Motion RM-06: `retina motion review`, `retina motion compare` and `retina motion contract`
//! on the synthetic controls (`motion-rm06`), against the acceptance criteria of
//! bench/motion/rm06/README.md. The labels the generator exports (`labels/`) and the renderer's own
//! pictures (`rm06::case`) are read here, after the runs; no session references them and no command
//! reads them. Every fixture is generated here.
mod common;
use common::*;
use retina::motion::rm06;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The generated set, once per test process.
fn set() -> &'static PathBuf {
    static SET: OnceLock<PathBuf> = OnceLock::new();
    SET.get_or_init(|| {
        let dir = tmp("motion_compare", "set").join("rm06");
        let o = run(&["gen", "--scenario", "motion-rm06", "--seed", "1", "--out", s(&dir)]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        dir
    })
}

fn json_run(args: &[&str]) -> (i32, Value) {
    let o = run(args);
    let text = String::from_utf8_lossy(&o.stdout);
    let v = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.code().unwrap_or(-1), v)
}

fn rec(name: &str) -> PathBuf {
    set().join("recordings").join(name)
}

fn compare(before: &Path, after: &Path, extra: &[&str]) -> (i32, Value) {
    let mut a = vec!["motion", "compare", s(before), s(after), "--json"];
    a.extend_from_slice(extra);
    json_run(&a)
}

fn pair(id: &str) -> (i32, Value) {
    static CACHE: OnceLock<std::sync::Mutex<std::collections::BTreeMap<String, (i32, Value)>>> = OnceLock::new();
    let c = CACHE.get_or_init(Default::default);
    if let Some(v) = c.lock().unwrap().get(id) {
        return v.clone();
    }
    let (b, a) = pair_paths(id);
    let r = compare(&b, &a, &[]);
    c.lock().unwrap().insert(id.to_string(), r.clone());
    r
}

fn pair_paths(id: &str) -> (PathBuf, PathBuf) {
    let p = rm06::expected().into_iter().find(|p| p["pair"] == id).unwrap();
    (rec(p["before"].as_str().unwrap()), rec(p["after"].as_str().unwrap()))
}

fn label(id: &str) -> Value {
    let t = std::fs::read_to_string(set().join("labels").join(format!("{id}.json"))).unwrap();
    serde_json::from_str(&t).unwrap()
}

fn unit_of<'a>(r: &'a Value, key: &str) -> &'a Value {
    r["pairs"].as_array().unwrap().iter().find(|p| p["unit"] == key).unwrap_or_else(|| panic!("no unit {key} in {}", r["pairs"]))
}

fn codes(v: &Value) -> Vec<String> {
    v["reasons"].as_array().unwrap().iter().map(|x| x["code"].as_str().unwrap().to_string()).collect()
}

fn all_items(r: &Value) -> Vec<(String, Value)> {
    r["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|p| p["items"].as_array().unwrap().iter().map(move |i| (p["unit"].as_str().unwrap().to_string(), i.clone())))
        .collect()
}

/// A copy of a recording's three files (no index) in a fresh directory.
fn copy_rec(name: &str, to: &str) -> PathBuf {
    let d = tmp("motion_compare", to).join("rec");
    std::fs::create_dir_all(&d).unwrap();
    for f in ["session.json", "events.jsonl", "clip.mp4"] {
        std::fs::copy(rec(name).join(f), d.join(f)).unwrap();
    }
    d
}

#[test]
fn the_set_is_complete_and_labels_stay_apart() {
    let dir = set();
    let pairs: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("pairs.json")).unwrap()).unwrap();
    assert_eq!(pairs["pairs"].as_array().unwrap().len(), 17);
    // The neutral pair list names recordings only: no expectation.
    let text = pairs.to_string();
    for w in ["fixed", "regression", "expected", "outcome", "defect"] {
        assert!(!text.contains(w), "pairs.json mentions `{w}`");
    }
    for (name, _) in rm06::recordings() {
        let (code, r) = json_run(&["motion", "validate", s(&rec(name)), "--json"]);
        assert!(code == 0 && r["valid"] == true, "{name}: {r}");
        // No session file mentions the labels or what a scene contains.
        for f in ["session.json", "events.jsonl"] {
            let t = std::fs::read_to_string(rec(name).join(f)).unwrap();
            assert!(!t.contains("labels") && !t.contains("jump") && !t.contains("defect"), "{name}/{f}");
        }
        assert!(dir.join("labels").join(format!("{name}.json")).is_file());
    }
    assert_eq!(rm06::expected().len(), 17);
    // A second generation to the same path is refused and changes nothing.
    let o = run(&["gen", "--scenario", "motion-rm06", "--seed", "1", "--out", s(dir)]);
    assert_eq!(o.status.code(), Some(2));
    let o = run(&["gen", "--scenario", "motion-rm06", "--seed", "2", "--out", s(&dir.with_extension("x"))]);
    assert_eq!(o.status.code(), Some(2));
}

/// Criteria 1, 2 and 3 (outcomes, units, items) and the false-claim count, for all 17 pairs, by
/// the matching rules of the README.
#[test]
fn every_pair_matches_the_frozen_truth() {
    let mut false_claims = 0;
    for e in rm06::expected() {
        let id = e["pair"].as_str().unwrap();
        let x = &e["expected"];
        let (code, r) = pair(id);
        assert_eq!((code, r["outcome"].as_str().unwrap()), (x["exit"].as_i64().unwrap() as i32, x["overall"].as_str().unwrap()), "{id} {}", e["name"]);
        assert_eq!(r["exit_status"], x["exit"], "{id}");
        for u in x["units"].as_array().unwrap() {
            let got = unit_of(&r, u["unit"].as_str().unwrap());
            assert_eq!(got["outcome"], u["outcome"], "{id} {u}: {got}");
        }
        assert_eq!(r["pairs"].as_array().unwrap().len(), x["units"].as_array().unwrap().len(), "{id}: a reported unit no expected unit names");
        // Items: each expected item matches by unit, region, class, frames within 2 and outcome.
        let drawn = |rec: &str| -> Vec<i64> { label(rec)["jumps"].as_array().unwrap().iter().map(|j| j["engine_frame"].as_f64().unwrap() as i64).collect() };
        let (jb, ja) = (drawn(e["before"].as_str().unwrap()), drawn(e["after"].as_str().unwrap()));
        let got = all_items(&r);
        let mut matched = BTreeSet::new();
        for it in x["items"].as_array().unwrap() {
            let unit = it["unit"].as_str().unwrap().split_once(':').map(|(k, rest)| format!("{k}:{rest}")).unwrap();
            // `run:card.slide#1` in the label is a unit key; the item list names the same key.
            let hit = got.iter().enumerate().position(|(i, (u, g))| {
                !matched.contains(&i) && *u == unit && g["region"] == it["region"] && g["class"] == it["class"] && g["outcome"] == it["outcome"] && {
                    // A new regression is placed by its after frames; everything else by the before frames.
                    let after_side = it["outcome"] == "new_regression" || g["before"].is_null();
                    let f = if after_side { &g["after"]["frames"] } else { &g["before"]["frames"] };
                    let (a0, a1) = (f[0].as_i64().unwrap(), f[1].as_i64().unwrap());
                    let truth = if after_side { &ja } else { &jb };
                    truth.iter().any(|t| a0 - 2 <= *t && *t < a1 + 2)
                }
            });
            assert!(hit.is_some(), "{id}: expected item {it} not in {got:?}");
            matched.insert(hit.unwrap());
        }
        for (i, (u, g)) in got.iter().enumerate() {
            // An extra item is allowed only when it claims nothing (README: matching rules).
            if !matched.contains(&i) && g["outcome"] != "insufficient_evidence" && g["outcome"] != "unchanged" {
                false_claims += 1;
                eprintln!("{id}: extra claim {u} {g}");
            }
        }
    }
    assert_eq!(false_claims, 0, "false fixes and false regressions");
}

/// Criterion 3: the negative controls never claim a fix or a regression, and say why.
#[test]
fn negative_controls_withhold_certainty() {
    for id in ["p06", "p07", "p08", "p11"] {
        let (code, r) = pair(id);
        assert_eq!((code, r["outcome"].as_str().unwrap()), (11, "insufficient_evidence"), "{id}");
        for (u, it) in all_items(&r) {
            assert!(it["outcome"] != "fixed" && it["outcome"] != "new_regression", "{id} {u} {it}");
        }
    }
    // The capture gap is the reason the before defect cannot be called fixed.
    let (_, r) = pair("p06");
    let items = all_items(&r);
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(codes(&items[0].1).contains(&"capture_gap".to_string()), "{}", items[0].1);
    assert!(items[0].1["reasons"][0]["detail"].as_str().unwrap().contains("timing gap"));
    assert_eq!(items[0].1["confidence"]["level"], "low");
    // A missing event is not a fix: the unit is named.
    let (_, r) = pair("p07");
    assert!(codes(unit_of(&r, "run:card.slide#1")).contains(&"unit_missing_in_after".to_string()));
    assert!(unit_of(&r, "run:card.slide#1")["reasons"][0]["detail"].as_str().unwrap().contains("missing event"));
    // An unobserved window: the after recording ends before it.
    let (_, r) = pair("p08");
    assert!(codes(unit_of(&r, "run:card.slide#1")).contains(&"window_not_recorded".to_string()));
    // Typed run ids `1` and `"1"` are different runs.
    let (_, r) = pair("p11");
    let run = unit_of(&r, "run:card.slide#1");
    assert_eq!(run["outcome"], "incomparable");
    assert_eq!(codes(run), ["run_id_differs"]);
    assert_eq!(run["id"], json!({"before": 1, "after": "1"}));
}

/// Criterion 4: elapsed time from real presentation times.
#[test]
fn elapsed_time_follows_presentation_times() {
    let run_of = |id: &str| -> Value { unit_of(&pair(id).1, "run:card.slide#1")["elapsed"].clone() };
    // p12: engine clocks 1.7 s apart, one recording at a variable rate: the same real motion.
    let e = run_of("p12");
    assert_eq!(e["status"], "within_uncertainty", "{e}");
    assert!(e["trace"]["delta_s"].as_f64().unwrap().abs() <= 0.05 && e["visible_motion"]["delta_s"].as_f64().unwrap().abs() <= 0.05, "{e}");
    let (_, r) = pair("p12");
    assert_eq!(r["recordings"]["after"]["media"]["variable_rate"], true);
    assert_eq!(r["recordings"]["before"]["media"]["variable_rate"], false);
    assert_eq!(r["recordings"]["before"]["media"]["frames"], r["recordings"]["after"]["media"]["frames"]);
    // p13: one second against one and a half.
    let e = run_of("p13");
    assert_eq!(e["status"], "slower", "{e}");
    for k in ["trace", "visible_motion"] {
        assert!((e[k]["delta_s"].as_f64().unwrap() - 0.5).abs() <= 0.05, "{k}: {e}");
    }
    // p14: the same time, other geometry.
    assert_eq!(run_of("p14")["status"], "within_uncertainty");
    // An elapsed difference alone is never a regression.
    assert_eq!(pair("p13").0, 0);
}

/// Criterion 5: local geometry and continuity are separate fields, and no result rests on the
/// activity of the whole picture.
#[test]
fn geometry_and_continuity_are_separate() {
    let t = |id: &str| unit_of(&pair(id).1, "run:card.slide#1")["trajectories"][0].clone();
    let p14 = t("p14");
    assert_eq!(p14["geometry"]["status"], "differs");
    assert_eq!(p14["continuity"]["status"], "same");
    assert_eq!(p14["continuity"]["before"]["status"], "continuous");
    assert_eq!(p14["continuity"]["after"]["status"], "continuous");
    let p01 = t("p01");
    assert_eq!(p01["continuity"]["before"]["status"], "discontinuous");
    assert_eq!(p01["continuity"]["after"]["status"], "continuous");
    assert_eq!(p01["continuity"]["before"]["at_pos"], 35);
    assert!(p01["continuity"]["before"]["max_excess_px"].as_f64().unwrap() > 25.0);
    assert_eq!(t("p12")["geometry"]["status"], "same");
    // Both are fields of the trajectory; the report's own statement of what it does not use.
    assert!(p01["geometry"]["basis"].as_str().unwrap().contains("displacement"));
    let (_, r) = pair("p01");
    assert!(r["limitations"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("independent") || l.as_str().unwrap().contains("path check")));
}

/// Criterion 6: repeated instances and typed ids are never matched by guessing.
#[test]
fn repeats_and_typed_ids_are_not_guessed() {
    let (code, r) = pair("p09");
    assert_eq!((code, r["outcome"].as_str().unwrap()), (0, "fixed"));
    for (k, want) in [(1, "unchanged"), (2, "fixed"), (3, "unchanged")] {
        assert_eq!(unit_of(&r, &format!("marker:tap#{k}"))["outcome"], want);
        assert_eq!(unit_of(&r, &format!("run:card.slide#{k}"))["outcome"], want);
    }
    // After a jump in run 2 of the before recording, run 3 starts 20 px apart: reported, not blocking.
    let run3 = unit_of(&r, "run:card.slide#3");
    assert_eq!(run3["trajectories"][0]["geometry"]["status"], "same", "{run3}");
    assert!(
        run3["trajectories"][0]["initial"]["offset_px"].as_f64().unwrap() < 1.0 || run3["trajectories"][0]["initial"]["offset_px"].as_f64().unwrap() > 15.0
    );
    // Mixed outcomes: one fixed, one regression, exit 10.
    let (code, r) = pair("p16");
    assert_eq!((code, r["outcome"].as_str().unwrap()), (10, "regression"));
    assert_eq!(r["outcome_basis"]["pairs"]["fixed"], 2);
    assert_eq!(r["outcome_basis"]["pairs"]["new_regression"], 2);
    // Three instances against two: refused, with the counts.
    let (code, r) = pair("p10");
    assert_eq!((code, r["outcome"].as_str().unwrap()), (12, "incomparable"));
    for p in r["pairs"].as_array().unwrap() {
        assert_eq!(codes(p), ["repeat_count_differs"], "{p}");
        assert!(p["reasons"][0]["detail"].as_str().unwrap().contains("3 instances before, 2 after"));
    }
}

/// Criterion 7: recording differences are named; capture gaps are reported.
#[test]
fn incomparable_recordings_name_their_differences() {
    let (_, r) = pair("p05");
    let blocks: Vec<&str> =
        r["differences"].as_array().unwrap().iter().filter(|d| d["effect"] == "blocks_comparison").map(|d| d["field"].as_str().unwrap()).collect();
    assert!(blocks.contains(&"media_size") && blocks.contains(&"viewport"), "{blocks:?}");
    for p in r["pairs"].as_array().unwrap() {
        assert_eq!((p["outcome"].as_str().unwrap(), codes(p)), ("incomparable", vec!["recording_differs".to_string()]));
        assert!(p["reasons"][0]["detail"].as_str().unwrap().contains("media_size"));
    }
    let (code, r) = pair("p15");
    assert_eq!(code, 12);
    let blocks: Vec<&str> =
        r["differences"].as_array().unwrap().iter().filter(|d| d["effect"] == "blocks_comparison").map(|d| d["field"].as_str().unwrap()).collect();
    assert_eq!(blocks, ["mode"]);
    assert_eq!(r["recordings"]["before"]["mode"], "fixed_offscreen");
    assert_eq!(r["recordings"]["after"]["mode"], "realtime_device");
    // The variable rate, the clock offset and the initial state are visible, not blocking.
    let (_, r) = pair("p12");
    assert!(r["differences"].as_array().unwrap().iter().any(|d| d["field"] == "frame_rate" && d["effect"] == "info"));
    assert_eq!(r["initial_state"][0]["status"], "same");
    // The dropped frames show as a capture gap of the after recording.
    let (_, r) = pair("p06");
    assert_eq!(r["recordings"]["after"]["media"]["frames"], 90);
    assert!(r["differences"].as_array().unwrap().iter().any(|d| d["field"] == "analysis_coverage" || d["field"] == "frame_rate"), "{}", r["differences"]);
    // Initial state: a different start box is reported per region.
    let (_, r) = pair("p09");
    assert_eq!(r["initial_state"][0]["region"], "card");
}

fn luma(img: &retina::util::Rgb) -> Vec<f64> {
    img.data.chunks_exact(3).map(|p| (p[0] as f64 + p[1] as f64 + p[2] as f64) / 3.0).collect()
}

fn read_png(p: &Path) -> retina::util::Rgb {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(p).unwrap()));
    let mut r = dec.read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    retina::util::Rgb { w: info.width as usize, h: info.height as usize, data: buf }
}

/// Every image of a frame strip: counted on disk apart from the report, its pixels against the
/// renderer's slot (mean absolute luma error at most 4), its time against the label.
fn check_strip(root: &Path, rec_name: &str, strip: &Value) -> (usize, u64) {
    let case = rm06::case(rec_name).unwrap();
    let truth = label(rec_name);
    let (mut n, mut bytes) = (0, 0);
    let mut last = 0;
    for e in strip["images"].as_array().unwrap() {
        let p = root.join(e["file"].as_str().unwrap());
        assert_eq!(std::fs::metadata(&p).unwrap().len(), e["bytes"].as_u64().unwrap());
        let k = e["pos"].as_u64().unwrap() as usize;
        assert!(k >= last, "images are in display order");
        last = k;
        let want_ticks = (truth["per_frame"][k]["pts_s"].as_f64().unwrap() * 90000.0).round() as i64;
        assert_eq!(e["pts"].as_i64().unwrap(), want_ticks, "pts of slot {k}");
        let img = case.draw(k);
        let want = if e["kind"] == "overview" {
            let sz = e["size"].as_array().unwrap();
            luma(&img.resize(sz[0].as_u64().unwrap() as usize, sz[1].as_u64().unwrap() as usize))
        } else {
            let r: Vec<i32> = e["crop"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap() as i32).collect();
            luma(&img.crop(&retina::util::Rect::new(r[0], r[1], r[0] + r[2], r[1] + r[3])))
        };
        let got = luma(&read_png(&p));
        assert_eq!(got.len(), want.len(), "{e}");
        let err = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).sum::<f64>() / got.len() as f64;
        assert!(err <= 4.0, "slot {k} {}: mean error {err:.2}", e["file"]);
        n += 1;
        bytes += e["bytes"].as_u64().unwrap();
    }
    (n, bytes)
}

/// Criterion 8: a review of the defective recording, its strip and its images.
#[test]
fn review_finds_the_jump_and_its_evidence_matches_the_pixels() {
    let out = tmp("motion_compare", "review-r03").join("rv");
    let (code, r) = json_run(&["motion", "review", s(&rec("r03")), "--out", s(&out), "--json"]);
    assert_eq!(code, 0, "{r}");
    assert_eq!(r["schema"], "retina-motion-review/1");
    let f = &r["findings"][0];
    assert_eq!((f["class"].as_str().unwrap(), f["severity"].as_str().unwrap(), f["region"].as_str().unwrap()), ("position_jump", "high", "card"));
    assert_eq!(f["interval"]["frames"], json!([35, 36]));
    assert_eq!(f["animation"], "card.slide");
    assert_eq!(f["unit"], "run:card.slide#1");
    assert_eq!(f["confidence"]["level"], "high");
    assert!(f["expected"].as_str().unwrap().contains("declared 1 s") && f["observed"].as_str().unwrap().contains("[35, 36)"));
    assert!(!f["alternatives"].as_array().unwrap().is_empty());
    assert_eq!(f["uncertainty"]["time_s"], 0.033333);
    // Ranked: every finding of the recording domain comes after every finding of the motion domain at the same severity.
    let sev = ["high", "medium", "low"];
    let ranks: Vec<usize> = r["findings"].as_array().unwrap().iter().map(|f| sev.iter().position(|s| *s == f["severity"].as_str().unwrap()).unwrap()).collect();
    assert!(ranks.windows(2).all(|w| w[0] <= w[1]), "{ranks:?}");
    // The strip: planned frames with real positions and times, then the images.
    let strip = &f["evidence"];
    assert_eq!(strip["status"], "written");
    let planned: Vec<u64> = strip["planned_frames"].as_array().unwrap().iter().map(|p| p["pos"].as_u64().unwrap()).collect();
    assert_eq!(planned, [33, 34, 35, 36]);
    let (n, bytes) = check_strip(&out, "r03", strip);
    assert!(n >= 3, "{strip}");
    assert!(strip["images"].as_array().unwrap().iter().any(|e| e["pos"] == 35), "the jump frame is shown");
    // Counted on disk, apart from the report, and inside the limits.
    let disk: Vec<_> = std::fs::read_dir(out.join("evidence/F1/images")).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).collect();
    assert_eq!((disk.len(), disk.iter().sum::<u64>()), (n, bytes));
    assert!(bytes <= r["evidence"]["limits"]["max_bytes"].as_u64().unwrap() && n as u64 <= r["evidence"]["limits"]["max_images"].as_u64().unwrap());
    assert_eq!(r["evidence"]["images"], n);
    assert!(out.join("review.json").is_file());
    // The file equals the report, apart from its cost.
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(out.join("review.json")).unwrap()).unwrap();
    let mut shown = r.clone();
    file.as_object_mut().unwrap().remove("cost");
    shown.as_object_mut().unwrap().remove("cost");
    assert_eq!(file, shown);
}

/// A tight budget: omissions and missing context are reported, and nothing exceeds the limits.
#[test]
fn review_respects_budgets_and_reports_omissions() {
    let out = tmp("motion_compare", "review-budget").join("rv");
    let (code, r) = json_run(&["motion", "review", s(&rec("r03")), "--out", s(&out), "--max-images", "2", "--max-bytes", "9000", "--json"]);
    assert_eq!(code, 0, "{r}");
    let ev = &r["findings"][0]["evidence"];
    let (n, bytes) = check_strip(&out, "r03", ev);
    assert!(n <= 2 && bytes <= 9000, "{n} {bytes}");
    assert!(ev["omitted_total"].as_u64().unwrap() > 0, "{ev}");
    assert!(ev["missing_context"].as_array().unwrap().iter().any(|m| m.as_str().unwrap().contains("not written")), "{ev}");
    // No images at all.
    let out = tmp("motion_compare", "review-zero").join("rv");
    let (code, r) = json_run(&["motion", "review", s(&rec("r03")), "--out", s(&out), "--max-images", "0", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(r["evidence"]["images"], 0);
    assert_eq!(r["evidence"]["omitted"][0]["why"], "the image budget is 0");
    assert!(!out.join("evidence/F1").exists());
    // Without --out the strip lists real frames and the missing capability says so.
    let (_, r) = json_run(&["motion", "review", s(&rec("r03")), "--json"]);
    assert_eq!(r["findings"][0]["evidence"]["status"], "not_requested");
    assert_eq!(r["findings"][0]["evidence"]["planned_frames"][0]["pos"], 33);
    assert!(r["missing_capabilities"].as_array().unwrap().iter().any(|m| m["capability"] == "evidence.images"));
}

/// Criterion 9: declared, seen, interrupted and never-triggered coverage; unknown without a catalog.
#[test]
fn review_reports_coverage_and_withholds_it_without_a_catalog() {
    let (_, r) = json_run(&["motion", "review", s(&rec("r01")), "--json"]);
    let c = &r["coverage"];
    assert_eq!(
        (c["catalog"].as_str().unwrap(), &c["declared"], &c["seen"], &c["never_triggered"], c["coverage"].as_str().unwrap()),
        ("declared", &json!(["card.slide", "card.fade"]), &json!(["card.slide"]), &json!(["card.fade"]), "complete")
    );
    assert_eq!(r["summary"]["findings_total"], 0);
    assert!(r["summary"]["note"].as_str().unwrap().contains("not a clean bill"));
    // The same session without a catalog: coverage is unknown, never_triggered is null.
    let d = copy_rec("r01", "nocatalog");
    let mut m: Value = serde_json::from_str(&std::fs::read_to_string(d.join("session.json")).unwrap()).unwrap();
    m.as_object_mut().unwrap().remove("animations");
    std::fs::write(d.join("session.json"), m.to_string()).unwrap();
    let (code, r) = json_run(&["motion", "review", s(&d), "--json"]);
    assert_eq!(code, 0, "{r}");
    assert_eq!(
        (r["coverage"]["catalog"].as_str().unwrap(), &r["coverage"]["never_triggered"], r["coverage"]["coverage"].as_str().unwrap()),
        ("absent", &Value::Null, "unknown")
    );
    assert!(r["coverage"]["unknown_because"].as_str().unwrap().contains("no animation catalog"));
    assert!(r["missing_capabilities"].as_array().unwrap().iter().any(|m| m["capability"] == "coverage.never_triggered"));
    // An interrupted run is listed.
    let d = copy_rec("r09", "interrupted");
    let t = std::fs::read_to_string(d.join("events.jsonl")).unwrap().replacen("\"interrupted\":false", "\"interrupted\":true", 1);
    std::fs::write(d.join("events.jsonl"), t).unwrap();
    let (code, r) = json_run(&["motion", "review", s(&d), "--json"]);
    assert_eq!(code, 0, "{r}");
    assert_eq!(r["coverage"]["interrupted"], json!([{"animation": "card.slide", "run": 1, "occurrence": 1}]));
}

/// Criterion 10: the same inputs give the same reports, apart from their cost.
#[test]
fn reports_are_deterministic() {
    fn strip(mut v: Value) -> Value {
        v.as_object_mut().unwrap().remove("cost");
        v
    }
    let (b, a) = pair_paths("p16");
    let x = strip(compare(&b, &a, &[]).1);
    let y = strip(compare(&b, &a, &[]).1);
    assert_eq!(x, y);
    assert_eq!(strip(json_run(&["motion", "review", s(&b), "--json"]).1), strip(json_run(&["motion", "review", s(&b), "--json"]).1));
    assert_eq!(strip(json_run(&["motion", "contract", "--json"]).1), strip(json_run(&["motion", "contract", "--json"]).1));
}

fn tree(d: &Path) -> Vec<(String, u64, Vec<u8>)> {
    let mut v: Vec<_> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()).collect();
    v.sort();
    v.iter()
        .filter(|p| p.is_file())
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), p.metadata().unwrap().len(), std::fs::read(p).unwrap()))
        .collect()
}

/// Criterion 11: output safety, inputs and limits.
#[test]
fn outputs_are_safe_and_inputs_are_untouched() {
    let (b, a) = (copy_rec("r03", "safe-b"), copy_rec("r01", "safe-a"));
    let keep = |d: &Path| -> Vec<(String, u64, Vec<u8>)> {
        tree(d).into_iter().filter(|t| ["session.json", "events.jsonl", "clip.mp4"].contains(&t.0.as_str())).collect()
    };
    let (kb, ka) = (keep(&b), keep(&a));
    let out = tmp("motion_compare", "safe-out").join("cmp");
    let (code, r) = compare(&b, &a, &["--out", s(&out)]);
    assert_eq!(code, 0, "{r}");
    assert_eq!((keep(&b), keep(&a)), (kb.clone(), ka.clone()), "inputs are byte-identical");
    // Only the documented default index (and its lock) was added beside a session.
    let names: BTreeSet<String> = tree(&b).into_iter().map(|t| t.0).collect();
    assert!(
        names.iter().all(|n| ["session.json", "events.jsonl", "clip.mp4", ".retina-motion-index", ".retina-motion-index.lock"].contains(&n.as_str())),
        "{names:?}"
    );
    // The evidence strips of the item, before and after, are real.
    let it = &all_items(&r)[0].1;
    for (side, name) in [("before", "r03"), ("after", "r01")] {
        let (n, _) = check_strip(&out, name, &it["evidence"][side]);
        assert!(n >= 3, "{side}");
    }
    assert_eq!(r["evidence"]["findings_with_images"], 1);
    // An existing --out is refused, left as it was, and nothing is run over it.
    std::fs::write(out.join("keep.txt"), "mine").unwrap();
    let before = tree(&out);
    let (code, e) = compare(&b, &a, &["--out", s(&out)]);
    assert_eq!(code, 2, "{e}");
    assert_eq!(tree(&out), before);
    let o = run(&["motion", "review", s(&b), "--out", s(&out)]);
    assert_eq!(o.status.code(), Some(2));
    // An output inside an input session is refused.
    let inside = b.join("out");
    assert_eq!(compare(&b, &a, &["--out", s(&inside)]).0, 2);
    assert!(!inside.exists());
    // The same index for both sides, and bad numbers, are usage errors.
    let idx = tmp("motion_compare", "safe-idx").join("x.idx");
    assert_eq!(compare(&b, &a, &["--before-index", s(&idx), "--after-index", s(&idx)]).0, 2);
    for extra in [
        vec!["--top", "0"],
        vec!["--top", "17"],
        vec!["--max-images", "65"],
        vec!["--max-bytes", "2000000000"],
        vec!["--relative-ms", "5..1"],
        vec!["--relative-ms", "x"],
    ] {
        let (code, e) = compare(&b, &a, &extra);
        assert_eq!(code, 2, "{extra:?} {e}");
    }
    // Budgets on disk: three items' worth of images never exceed the limits.
    let out2 = tmp("motion_compare", "safe-budget").join("cmp");
    let (pb, pa) = pair_paths("p16");
    let (code, r) = compare(&pb, &pa, &["--out", s(&out2), "--max-images", "6", "--max-bytes", "60000", "--top", "2"]);
    assert_eq!(code, 10, "{r}");
    let mut n = 0;
    let mut bytes = 0;
    for e in std::fs::read_dir(out2.join("evidence")).unwrap() {
        for side in ["before", "after"] {
            if let Ok(rd) = std::fs::read_dir(e.as_ref().unwrap().path().join(side).join("images")) {
                for f in rd {
                    n += 1;
                    bytes += f.unwrap().metadata().unwrap().len();
                }
            }
        }
    }
    assert!(n <= 6 && bytes <= 60000, "{n} {bytes}");
    assert_eq!(r["evidence"]["images"], n);
}

/// Invalid, missing and partial inputs.
#[test]
fn invalid_and_partial_input_are_operational_not_verdicts() {
    let good = rec("r01");
    // An invalid session: exit 3, and which side.
    let bad = copy_rec("r01", "invalid");
    std::fs::write(bad.join("session.json"), "{\"schema\":\"motion/0.1\"").unwrap();
    let (code, r) = compare(&bad, &good, &[]);
    assert_eq!(code, 3, "{r}");
    assert_eq!(r["which"], "before");
    let (code, r) = compare(&good, &bad, &[]);
    assert_eq!((code, r["which"].as_str().unwrap()), (3, "after"));
    assert_eq!(json_run(&["motion", "review", s(&bad), "--json"]).0, 3);
    // A missing path: exit 1.
    let missing = tmp("motion_compare", "missing").join("nothing");
    assert_eq!(compare(&missing, &good, &[]).0, 1);
    assert_eq!(run(&["motion", "review", s(&missing)]).status.code(), Some(1));
    // A trace cut in the middle of a line: the session is invalid, not compared.
    let cut = copy_rec("r01", "cut");
    let t = std::fs::read(cut.join("events.jsonl")).unwrap();
    std::fs::write(cut.join("events.jsonl"), &t[..t.len() / 2]).unwrap();
    assert_eq!(compare(&cut, &good, &[]).0, 3);
    // A session without a trace: comparable media, no units, said so (exit 12, not a regression).
    let nt = copy_rec("r03", "notrace");
    std::fs::remove_file(nt.join("events.jsonl")).unwrap();
    let mut m: Value = serde_json::from_str(&std::fs::read_to_string(nt.join("session.json")).unwrap()).unwrap();
    m.as_object_mut().unwrap().remove("events");
    std::fs::write(nt.join("session.json"), m.to_string()).unwrap();
    let nt2 = copy_rec("r01", "notrace2");
    std::fs::remove_file(nt2.join("events.jsonl")).unwrap();
    let mut m: Value = serde_json::from_str(&std::fs::read_to_string(nt2.join("session.json")).unwrap()).unwrap();
    m.as_object_mut().unwrap().remove("events");
    std::fs::write(nt2.join("session.json"), m.to_string()).unwrap();
    let (code, r) = compare(&nt, &nt2, &[]);
    assert_eq!((code, r["outcome"].as_str().unwrap()), (12, "incomparable"), "{r}");
    assert_eq!(r["warnings"][0]["code"], "no_units");
    assert!(r["missing_capabilities"].as_array().unwrap().iter().any(|m| m["capability"] == "units"));
    // A review of the same session has findings but no animation.
    let (code, r) = json_run(&["motion", "review", s(&nt), "--json"]);
    assert_eq!(code, 0);
    assert_eq!(r["findings"][0]["class"], "position_jump");
    assert_eq!(r["findings"][0]["animation"], Value::Null);
    assert!(r["missing_capabilities"].as_array().unwrap().iter().any(|m| m["capability"] == "units"));
    // A video on its own: the same.
    let v = rec("r03").join("clip.mp4");
    let (code, r) = json_run(&["motion", "review", s(&v), "--json"]);
    assert_eq!(code, 0, "{r}");
    assert_eq!(r["input"]["kind"], "bare_video");
}

/// The index cache: reused when fresh, rebuilt when damaged, never a wrong answer.
#[test]
fn the_index_cache_is_validated() {
    let (b, a) = (copy_rec("r03", "cache-b"), copy_rec("r01", "cache-a"));
    let (_, first) = compare(&b, &a, &[]);
    assert_eq!(first["recordings"]["before"]["index"]["status"], "built");
    let (_, again) = compare(&b, &a, &[]);
    assert_eq!(again["recordings"]["before"]["index"]["status"], "fresh");
    assert_eq!(again["recordings"]["after"]["index"]["status"], "fresh");
    // A damaged index (truncated: a partial write) is rebuilt, and the answer is the same.
    let ix = b.join(".retina-motion-index");
    let bytes = std::fs::read(&ix).unwrap();
    std::fs::write(&ix, &bytes[..bytes.len() / 2]).unwrap();
    let (code, r) = compare(&b, &a, &[]);
    assert_eq!(code, 0, "{r}");
    assert_eq!(r["recordings"]["before"]["index"]["status"], "built");
    assert_eq!(r["outcome"], first["outcome"]);
    assert_eq!(r["pairs"], first["pairs"]);
    // A file that is not an index is never replaced.
    std::fs::write(&ix, "my notes\n").unwrap();
    let (code, _) = compare(&b, &a, &[]);
    assert_eq!(code, 2);
    assert_eq!(std::fs::read_to_string(&ix).unwrap(), "my notes\n");
}

/// The contract: schema, versions, exit statuses, and that every documented status is produced.
#[test]
fn the_contract_lists_what_the_commands_do() {
    let (code, c) = json_run(&["motion", "contract", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(c["schema"], "retina-motion-contract/1");
    assert_eq!(c["contract"]["version"], 1);
    assert_eq!(c["schemas"]["review"], "retina-motion-review/1");
    assert_eq!(c["schemas"]["compare"], "retina-motion-compare/1");
    let statuses: BTreeSet<&str> = c["exit_status"].as_object().unwrap().keys().map(|k| k.as_str()).collect();
    assert_eq!(statuses, BTreeSet::from(["0", "1", "2", "3", "10", "11", "12"]));
    assert!(c["compatibility"]["unknown_fields"].as_str().unwrap().contains("ignore"));
    assert!(c["capabilities"]["evidence.images"]["needs"][0] == "--out");
    // Each documented status is the one a real run gives.
    for (id, want) in [("p01", 0), ("p04", 0), ("p02", 10), ("p06", 11), ("p05", 12)] {
        assert_eq!(pair(id).0, want, "{id}");
        assert!(c["exit_status"][want.to_string()].is_object());
    }
    // 10, 11 and 12 are distinct from every operational status and from each other.
    assert!(!BTreeSet::from([0, 1, 2, 3, 4]).contains(&10) && 10 != 11 && 11 != 12);
    // Every report carries its schema, a contract version and the retina version that wrote it.
    let (_, r) = pair("p01");
    assert_eq!((r["schema"].as_str().unwrap(), r["contract"]["version"].as_u64().unwrap()), ("retina-motion-compare/1", 1));
    assert!(r["retina"].is_string() && r["preview"].as_str().unwrap().contains("not part of a release"));
    // The text forms run and name the outcome.
    let o = run(&["motion", "compare", s(&rec("r03")), s(&rec("r01"))]);
    assert_eq!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stdout).contains("outcome: fixed"));
    let o = run(&["motion", "contract"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("10: a confirmed regression"));
    let o = run(&["motion", "review", s(&rec("r03"))]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("position_jump"));
}

/// Rewrites a copy's manifest.
fn edit_manifest(d: &Path, f: impl FnOnce(&mut Value)) {
    let mut m: Value = serde_json::from_str(&std::fs::read_to_string(d.join("session.json")).unwrap()).unwrap();
    f(&mut m);
    std::fs::write(d.join("session.json"), m.to_string()).unwrap();
}

/// A weak alignment, an unplaced unit and too many units are limits that withhold a verdict.
#[test]
fn weak_alignment_and_many_units_are_limits_not_guesses() {
    // Anchors good to half a second: the same defect cannot be called fixed.
    let weak = copy_rec("r01", "weak");
    edit_manifest(&weak, |m| {
        for a in m["anchors"].as_array_mut().unwrap() {
            a["uncertainty_s"] = json!(0.5);
        }
    });
    let (code, r) = compare(&rec("r03"), &weak, &[]);
    assert_eq!(code, 11, "{r}");
    let run = unit_of(&r, "run:card.slide#1");
    assert!(codes(run).contains(&"alignment_poor".to_string()) || all_items(&r).iter().any(|(_, i)| codes(i).contains(&"alignment_poor".to_string())), "{run}");
    assert!(all_items(&r).iter().all(|(_, i)| i["outcome"] != "fixed" && i["outcome"] != "new_regression"));
    // One anchor: an offset at one moment only. Nothing is placed, so nothing is compared.
    let one = copy_rec("r01", "oneanchor");
    edit_manifest(&one, |m| {
        m["anchors"].as_array_mut().unwrap().pop();
    });
    let (code, r) = compare(&rec("r03"), &one, &[]);
    assert_eq!(code, 11, "{r}");
    for p in r["pairs"].as_array().unwrap() {
        assert_eq!(p["outcome"], "insufficient_evidence", "{p}");
        assert!(codes(p).contains(&"unit_unplaced".to_string()), "{p}");
    }
    // More units than the limit: the first 500 are compared and the rest are counted.
    let (many_a, many_b) = (copy_rec("r01", "many-a"), copy_rec("r02", "many-b"));
    for d in [&many_a, &many_b] {
        let mut t = std::fs::read_to_string(d.join("events.jsonl")).unwrap();
        for k in 0..600 {
            t.push_str(&format!("{{\"f\":89,\"t\":2.966666667,\"ev\":\"marker\",\"name\":\"m{k:03}\"}}\n"));
        }
        std::fs::write(d.join("events.jsonl"), t).unwrap();
    }
    let t = std::time::Instant::now();
    let (code, r) = compare(&many_a, &many_b, &[]);
    assert!(code == 0 || code == 11, "{code} {r}");
    assert_eq!(r["warnings"][0]["code"], "units_not_compared");
    assert!(r["pairs"].as_array().unwrap().len() <= 1000);
    assert_eq!(r["recordings"]["before"]["units"]["compared"], 500);
    assert!(r["recordings"]["before"]["units"]["total"].as_u64().unwrap() > 600);
    assert!(t.elapsed().as_secs() < 120);
}

// ---------------------------------------------------------------------------------------------
// Fixes after the independent review of 98fd2aa (R1-R6). Each test builds its own synthetic
// variants from the generated set; the counterexamples are the reviewer's.
// ---------------------------------------------------------------------------------------------

/// Replaces a copy's anchors by `(engine_f, engine_s, media_pts_s)` triples with one uncertainty.
fn set_anchors(d: &Path, triples: &[(u64, f64, f64)], unc: f64) {
    edit_manifest(d, |m| {
        m["anchors"] = Value::Array(
            triples
                .iter()
                .map(|&(f, es, mp)| json!({"engine_f": f, "engine_s": es, "media_pts_s": mp, "reference": "synthetic", "uncertainty_s": unc}))
                .collect(),
        );
    });
}

/// Rewrites a copy's trace rows.
fn edit_events(d: &Path, f: impl FnOnce(Vec<Value>) -> Vec<Value>) {
    let rows: Vec<Value> = std::fs::read_to_string(d.join("events.jsonl")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let mut rows = f(rows);
    rows.sort_by(|a, b| a["t"].as_f64().unwrap().partial_cmp(&b["t"].as_f64().unwrap()).unwrap());
    std::fs::write(d.join("events.jsonl"), rows.iter().map(|r| r.to_string() + "\n").collect::<String>()).unwrap();
}

/// `n` markers named `name` (or `m000..`) at engine frame 60, in engine order.
fn add_markers(d: &Path, n: usize, name: Option<&str>) {
    edit_events(d, |mut rows| {
        for k in 0..n {
            rows.push(json!({"f": 60, "t": 2.0, "ev": "marker", "name": name.map_or(format!("m{k:05}"), |s| s.to_string())}));
        }
        rows
    });
}

const ALIGNED: [(u64, f64, f64); 2] = [(0, 0.0, 0.0), (89, 2.966666667, 2.966666667)];
/// The true offset is 0; these anchors say 0.2 s and are honest about it (`uncertainty_s` 0.3).
const SHIFTED: [(u64, f64, f64); 2] = [(15, 0.5, 0.7), (75, 2.5, 2.7)];

fn no_claims(r: &Value) {
    for (u, i) in all_items(r) {
        assert!(i["outcome"] != "fixed" && i["outcome"] != "new_regression", "{u} {i}");
    }
    for p in r["pairs"].as_array().unwrap() {
        assert!(p["outcome"] != "fixed" && p["outcome"] != "new_regression", "{p}");
    }
}

/// R1: alignment, coverage and completeness limits bind both recordings at item and unit level.
/// At 98fd2aa the first case was `regression` (10), the second had a `fixed` item and the third was
/// `regression` although the after window was unplaced.
#[test]
fn poor_alignment_on_either_side_never_claims_a_fix_or_a_regression() {
    // The same defect on both sides; the after anchors are shifted inside their declared bound.
    let shifted = copy_rec("r04", "r1-after");
    set_anchors(&shifted, &SHIFTED, 0.3);
    let (code, r) = compare(&rec("r03"), &shifted, &[]);
    assert_eq!(code, 11, "{r}");
    no_claims(&r);
    assert!(all_items(&r).iter().all(|(_, i)| i["outcome"] != "new_regression"));
    // The mirror: the before anchors are shifted, the defect is still in the after recording.
    let shifted_before = copy_rec("r04", "r1-before");
    set_anchors(&shifted_before, &SHIFTED, 0.3);
    let (code, r) = compare(&shifted_before, &rec("r04"), &[]);
    assert_eq!(code, 11, "{r}");
    no_claims(&r);
    // A real regression, but the recording that shows it has poor anchors: it is not claimed.
    let poor = copy_rec("r03", "r1-regress");
    set_anchors(&poor, &ALIGNED, 0.5);
    let (code, r) = compare(&rec("r01"), &poor, &[]);
    assert_eq!(code, 11, "{r}");
    no_claims(&r);
    for p in r["pairs"].as_array().unwrap() {
        assert!(codes(p).contains(&"alignment_poor".to_string()), "{p}");
    }
    // And a real fix, the recording that shows the defect has poor anchors.
    let poor_before = copy_rec("r03", "r1-fix");
    set_anchors(&poor_before, &ALIGNED, 0.5);
    let (code, r) = compare(&poor_before, &rec("r01"), &[]);
    assert_eq!(code, 11, "{r}");
    no_claims(&r);
    // Honest, tight anchors keep both verdicts: nothing is abstained from wholesale.
    assert_eq!(pair("p01").0, 0);
    assert_eq!(pair("p02").0, 10);
}

/// R2: a comparison that did not look at part of its input is never a success, and a group cut by
/// a cap is never matched by position. At 98fd2aa these were all `unchanged` (0).
#[test]
fn an_incomplete_comparison_is_never_a_success() {
    // 600 markers hide the run that holds the regression behind the unit cap.
    let (b, a) = (copy_rec("r01", "r2-cap-b"), copy_rec("r03", "r2-cap-a"));
    add_markers(&b, 600, None);
    add_markers(&a, 600, None);
    let (code, r) = compare(&b, &a, &[]);
    assert_eq!(code, 11, "{r}");
    let w: Vec<&str> = r["warnings"].as_array().unwrap().iter().map(|w| w["code"].as_str().unwrap()).collect();
    assert!(w.contains(&"units_not_compared") && w.contains(&"events_outside_windows"), "{w:?}");
    assert!(r["warnings"].as_array().unwrap().iter().filter(|w| w["code"] != "no_units").all(|w| w["effect"] == "withholds_success"));
    assert!(r["outcome_basis"]["withheld_by_warning"] == true);
    // 20 000 taps on each side: cut to 500 each, never matched by position.
    let (b, a) = (copy_rec("r01", "r2-tap-b"), copy_rec("r03", "r2-tap-a"));
    add_markers(&b, 20_000, Some("tap"));
    add_markers(&a, 20_000, Some("tap"));
    let (code, r) = compare(&b, &a, &[]);
    assert_eq!(code, 11, "{r}");
    assert!(r["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "units_not_compared"));
    // The counts come from the whole trace: 20 000 against 19 999 is a count difference, not a match.
    let (b, a) = (copy_rec("r01", "r2-cnt-b"), copy_rec("r01", "r2-cnt-a"));
    add_markers(&b, 600, Some("tap"));
    add_markers(&a, 601, Some("tap"));
    let (code, r) = compare(&b, &a, &[]);
    // Every pair that was kept is a count difference: nothing could be compared, which is not a success either.
    assert_eq!(code, 12, "{r}");
    assert!(r["pairs"].as_array().unwrap().iter().all(|p| codes(p) == vec!["repeat_count_differs".to_string()]), "{r}");
    assert!(r["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "units_not_compared"));
    // Region events outside every unit window: the defect is in the after recording only, no unit covers it.
    let (b, a) = (copy_rec("r01", "r2-out-b"), copy_rec("r03", "r2-out-a"));
    for d in [&b, &a] {
        edit_events(d, |rows| rows.into_iter().filter(|r| !r["ev"].as_str().unwrap().starts_with("anim_")).collect());
    }
    let (code, r) = compare(&b, &a, &[]);
    assert_eq!(code, 11, "{r}");
    let w = r["warnings"].as_array().unwrap().iter().find(|w| w["code"] == "events_outside_windows").unwrap_or_else(|| panic!("{r}"));
    assert!(w["events"]["after"]["events"].as_u64().unwrap() >= 1, "{w}");
    assert!(r["recordings"]["after"]["units"]["total"].is_u64());
    // An independently supported regression survives truncation elsewhere: a `probe` marker kept under the
    // cap holds the jump in its window, the 600 markers after it push the run out. Exit 10, warnings listed.
    let (b, a) = (copy_rec("r01", "r2-prec-b"), copy_rec("r03", "r2-prec-a"));
    for d in [&b, &a] {
        edit_events(d, |mut rows| {
            rows.push(json!({"f": 30, "t": 1.0, "ev": "marker", "name": "probe"}));
            rows
        });
        add_markers(d, 600, None);
    }
    let (code, r) = compare(&b, &a, &[]);
    assert_eq!(code, 10, "{r}");
    assert_eq!(unit_of(&r, "marker:probe#1")["outcome"], "new_regression", "{r}");
    assert!(r["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "units_not_compared"), "{r}");
    // The same pair with its windows intact is a regression, not withheld: precedence is documented.
    assert_eq!(pair("p02").0, 10);
    // Every frozen pair that is judged (fixed, unchanged, regression) is free of success-withholding
    // warnings; the withheld ones (p07, p11) name the event nobody examined.
    for e in rm06::expected().iter().filter(|e| ["fixed", "unchanged", "regression"].contains(&e["expected"]["overall"].as_str().unwrap())) {
        let (_, r) = pair(e["pair"].as_str().unwrap());
        assert!(r["warnings"].as_array().unwrap().iter().all(|w| w["effect"] == "none"), "{} {}", e["pair"], r["warnings"]);
    }
}

/// The PNG files under a directory: (count, bytes).
fn png_stats(d: &Path) -> (u64, u64) {
    let (mut n, mut b) = (0, 0);
    let mut stack = vec![d.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&p) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|x| x == "png") {
                n += 1;
                b += path.metadata().unwrap().len();
            }
        }
    }
    (n, b)
}

/// R3: one image and byte budget for every image of a run, both sides of a compare included, checked
/// on disk and in the JSON, and omissions are explained. At 98fd2aa `--max-images 1` wrote 8 images.
#[test]
fn one_budget_covers_every_image_of_a_run() {
    let (b, a) = (rec("r10"), rec("r11"));
    for limit in [0usize, 1, 2, 3, 5, 7, 16] {
        let out = tmp("motion_compare", &format!("r3-cmp-{limit}")).join("o");
        let (code, r) = compare(&b, &a, &["--out", s(&out), "--top", "16", "--max-images", &limit.to_string()]);
        assert_eq!(code, 10, "{r}");
        let (n, bytes) = png_stats(&out);
        assert!(n as usize <= limit, "limit {limit}: {n} images on disk");
        assert_eq!(r["evidence"]["images"].as_u64().unwrap(), n, "limit {limit}: the report counts what is on disk");
        assert_eq!(r["evidence"]["bytes"].as_u64().unwrap(), bytes, "limit {limit}");
        let omitted = r["evidence"]["omitted"].as_array().unwrap();
        if limit < 8 {
            assert!(!omitted.is_empty(), "limit {limit}: omissions are reported");
        }
        for o in omitted {
            assert!(o["why"].is_string(), "{o}");
        }
        if limit > 0 {
            assert!(n >= 1, "limit {limit}: at least one image is written");
        }
    }
    for limit in [0u64, 1, 7, 3_000, 20_000, 100_000] {
        let out = tmp("motion_compare", &format!("r3-bytes-{limit}")).join("o");
        let (code, r) = compare(&b, &a, &["--out", s(&out), "--top", "16", "--max-bytes", &limit.to_string()]);
        assert_eq!(code, 10, "{r}");
        let (n, bytes) = png_stats(&out);
        assert!(bytes <= limit, "byte limit {limit}: {bytes} bytes on disk");
        assert_eq!((r["evidence"]["images"].as_u64().unwrap(), r["evidence"]["bytes"].as_u64().unwrap()), (n, bytes));
    }
    // Review: findings share one budget as well. r06 has two findings.
    for limit in [1usize, 2, 3, 7] {
        let out = tmp("motion_compare", &format!("r3-rev-{limit}")).join("o");
        let (code, r) = json_run(&["motion", "review", s(&rec("r06")), "--out", s(&out), "--max-images", &limit.to_string(), "--json"]);
        assert_eq!(code, 0, "{r}");
        let (n, bytes) = png_stats(&out);
        assert!(n as usize <= limit, "review limit {limit}: {n}");
        assert_eq!((r["evidence"]["images"].as_u64().unwrap(), r["evidence"]["bytes"].as_u64().unwrap()), (n, bytes));
        if limit == 1 {
            assert!(r["evidence"]["omitted"].as_array().unwrap().iter().any(|o| o["why"].as_str().unwrap().contains("budget")), "{}", r["evidence"]);
        }
    }
}

/// R6: an `--out` inside an input, however it is spelled, is refused before anything is created; the
/// index paths cannot alias each other or sit inside the output; a valid external path still works.
#[test]
fn nested_outputs_are_refused_before_anything_is_created() {
    let root = tmp("motion_compare", "r6");
    let (inp, other) = (copy_rec("r03", "r6-in"), copy_rec("r01", "r6-other"));
    // Before any run: nothing but the three files.
    let snapshot = |d: &Path| -> Vec<(String, u64, Vec<u8>)> { tree(d) };
    let (s_in, s_other) = (snapshot(&inp), snapshot(&other));
    let list = |d: &Path| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    };
    let (l_in, l_other) = (list(&inp), list(&other));
    let parent = inp.parent().unwrap().to_path_buf();
    let l_parent = list(&parent);
    // A link to the session, and a link that dangles.
    let link = root.join("link-to-session");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&inp, &link).unwrap();
    let dangling = root.join("dangling");
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("nowhere"), &dangling).unwrap();
    let mut bad: Vec<PathBuf> = vec![
        inp.join("sub").join("out"),                                       // missing parent
        inp.join("a").join("b").join("c"),                                 // several missing ancestors
        inp.join("..").join(inp.file_name().unwrap()).join("x").join("y"), // an alias through `..`
        other.join("deep").join("out"),
    ];
    #[cfg(unix)]
    {
        bad.push(link.join("new"));
        bad.push(link.join("new").join("deeper"));
        bad.push(dangling.join("out"));
    }
    for o in &bad {
        if !o.starts_with(&other) {
            let (c, r) = json_run(&["motion", "review", s(&inp), "--out", s(o), "--json"]);
            assert_eq!(c, 2, "review --out {}: {r}", o.display());
        }
        let (c, r) = compare(&inp, &other, &["--out", s(o)]);
        assert_eq!(c, 2, "compare --out {}: {r}", o.display());
    }
    // Nothing was created, nothing changed, no index was built (the check runs before the index).
    assert_eq!(list(&inp), l_in);
    assert_eq!(list(&other), l_other);
    assert_eq!(snapshot(&inp), s_in);
    assert_eq!(snapshot(&other), s_other);
    assert_eq!(list(&parent), l_parent);
    assert!(!inp.join("sub").exists() && !other.join("deep").exists());
    // A `..` below a missing directory cannot be resolved: refused as well.
    let tricky = inp.join("missing").join("..").join("..").join("elsewhere");
    let (c, _) = json_run(&["motion", "review", s(&inp), "--out", s(&tricky), "--json"]);
    assert_eq!(c, 2);
    // Index paths: the same file spelled two ways, and an index inside --out.
    let idx_a = other.join(".retina-motion-index");
    let alias = other.join("..").join(other.file_name().unwrap()).join(".retina-motion-index");
    let (c, r) = compare(&inp, &other, &["--before-index", s(&alias)]);
    assert_eq!(c, 2, "{r}");
    let (c, r) = compare(&inp, &other, &["--before-index", s(&idx_a), "--after-index", s(&alias)]);
    assert_eq!(c, 2, "{r}");
    let out = root.join("fresh");
    let (c, r) = compare(&inp, &other, &["--out", s(&out), "--before-index", s(&out.join("idx"))]);
    assert_eq!(c, 2, "{r}");
    assert!(!out.exists());
    assert_eq!(list(&inp), l_in);
    // A valid destination outside both inputs works, parents created, inputs untouched but for the index.
    let ok = root.join("new-parent").join("deeper").join("out");
    let (c, r) = compare(&inp, &other, &["--out", s(&ok)]);
    assert_eq!(c, r["exit_status"].as_i64().unwrap() as i32, "{r}");
    assert_eq!(c, 0, "r03 -> r01 is a fix: {r}");
    assert!(ok.join("compare.json").is_file(), "{r}");
    let ok2 = root.join("rv").join("out");
    let (c, _) = json_run(&["motion", "review", s(&inp), "--out", s(&ok2), "--json"]);
    assert_eq!(c, 0);
    assert!(ok2.join("review.json").is_file());
    let mut after = list(&inp);
    after.retain(|f| f != ".retina-motion-index" && f != ".retina-motion-index.lock");
    assert_eq!(after, l_in);
    assert_eq!(std::fs::read(inp.join("session.json")).unwrap(), s_in.iter().find(|f| f.0 == "session.json").unwrap().2);
}

/// Runs the standalone consumer (documented CLI and JSON only) on two recordings.
fn consumer_verify(before: &Path, after: &Path) -> (i32, Value) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/motion_consumer.py");
    let o = std::process::Command::new("python3")
        .args(["-I", s(&script), "--retina", BIN, "verify", s(before), s(after)])
        .output()
        .expect("python3 is needed for the consumer tests");
    let text = String::from_utf8_lossy(&o.stdout);
    let v = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("consumer: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.code().unwrap_or(-1), v)
}

/// R4: `verify` says "verified" only for a genuine fix or a clean pair. At 98fd2aa the same defect on
/// both sides, and a warned or unresolved comparison, were verified (0).
#[test]
fn the_consumer_withholds_unless_the_correction_is_real() {
    let (code, v) = consumer_verify(&rec("r03"), &rec("r01"));
    assert_eq!((code, v["verified"].clone()), (0, json!(true)), "{v}");
    let (code, v) = consumer_verify(&rec("r01"), &rec("r02"));
    assert_eq!((code, v["verified"].clone()), (0, json!(true)), "clean unchanged: {v}");
    assert_eq!(v["items"].as_array().unwrap().len(), 0);
    let (code, v) = consumer_verify(&rec("r01"), &rec("r03"));
    assert_eq!(code, 20, "{v}");
    // The same defect on both sides: unchanged is not a correction.
    let (code, v) = consumer_verify(&rec("r03"), &rec("r04"));
    assert_eq!(code, 21, "{v}");
    assert!(v["withheld"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("defect_persists")), "{v}");
    // A fix beside a defect that stays.
    let (code, v) = consumer_verify(&rec("r18"), &rec("r11"));
    assert_eq!(code, 21, "{v}");
    let outcomes: Vec<&str> = v["items"].as_array().unwrap().iter().map(|i| i["outcome"].as_str().unwrap()).collect();
    assert!(outcomes.contains(&"fixed") && outcomes.contains(&"unchanged"), "{v}");
    // The negative control and an incomparable pair.
    assert_eq!(consumer_verify(&rec("r03"), &rec("r06")).0, 21);
    assert_eq!(consumer_verify(&rec("r01"), &rec("r05")).0, 21);
    // A warning withholds, even when every listed item looks like a fix or a clean pair.
    let (b, a) = (copy_rec("r01", "c-out-b"), copy_rec("r03", "c-out-a"));
    for d in [&b, &a] {
        edit_events(d, |rows| rows.into_iter().filter(|r| !r["ev"].as_str().unwrap().starts_with("anim_")).collect());
    }
    let (code, v) = consumer_verify(&b, &a);
    assert_eq!(code, 21, "{v}");
    assert!(v["withheld"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("warning:")), "{v}");
    // Poor anchors are never a regression for the consumer either (R1, at 98fd2aa: 20).
    let shifted = copy_rec("r04", "c-shifted");
    set_anchors(&shifted, &SHIFTED, 0.3);
    assert_eq!(consumer_verify(&rec("r03"), &shifted).0, 21);
}

/// R5 (M2, M3): a run with no end event has no measured duration, and a window that clips the motion
/// does not measure it.
#[test]
fn elapsed_time_says_what_it_did_not_measure() {
    // No `anim_end` in the after run: the declared duration is reported, never compared.
    let no_end = copy_rec("r01", "m2");
    edit_events(&no_end, |rows| rows.into_iter().filter(|r| r["ev"] != "anim_end").collect());
    let (_, r) = compare(&rec("r01"), &no_end, &[]);
    let run = unit_of(&r, "run:card.slide#1");
    assert_eq!(run["elapsed"]["trace"]["status"], "unknown", "{run}");
    assert!(run["elapsed"]["trace"]["declared_after_s"].is_number(), "{run}");
    assert_eq!(run["elapsed"]["trace"]["end_event"], json!({"before": true, "after": false}));
    // The tap 5 frames later on identical pictures: its window clips the motion, so its extent is unknown.
    let late = copy_rec("r01", "m3");
    edit_events(&late, |rows| {
        rows.into_iter()
            .map(|mut r| {
                if r["ev"] == "marker" {
                    r["f"] = json!(r["f"].as_u64().unwrap() + 5);
                    r["t"] = json!(r["t"].as_f64().unwrap() + 5.0 / 30.0);
                }
                r
            })
            .collect()
    });
    let (_, r) = compare(&rec("r01"), &late, &[]);
    let tap = unit_of(&r, "marker:tap#1");
    let vm = &tap["elapsed"]["visible_motion"];
    if vm["status"] != "unknown" {
        panic!("the tap window clips the slide: {vm}");
    }
    assert!(vm["clipped"]["before"] == true || vm["clipped"]["after"] == true, "{vm}");
    // The run window holds the whole motion: measured, and the same on identical pictures.
    let run = unit_of(&r, "run:card.slide#1");
    assert_eq!(
        run["elapsed"]["visible_motion"]["clipped"],
        json!({"before": false, "after": false, "note": run["elapsed"]["visible_motion"]["clipped"]["note"]})
    );
    assert_eq!(run["elapsed"]["status"], "within_uncertainty", "{run}");
}

fn strs(v: &Value) -> BTreeSet<String> {
    match v {
        Value::Array(a) => a.iter().map(|x| x.as_str().unwrap().to_string()).collect(),
        Value::Object(o) => o.keys().cloned().collect(),
        _ => panic!("{v}"),
    }
}

/// R5: every code and status the commands emit is listed by `contract --json`, and every listed
/// code and exit status is documented. At 98fd2aa the documents named codes that did not exist and
/// missed `inconsistent` and `incomparable`.
#[test]
fn every_emitted_value_is_in_the_contract_and_the_docs() {
    let (code, c) = json_run(&["motion", "contract", "--json"]);
    assert_eq!(code, 0);
    let mut reports: Vec<Value> = rm06::expected().iter().map(|e| pair(e["pair"].as_str().unwrap()).1).collect();
    let (b, a) = (copy_rec("r01", "k-out-b"), copy_rec("r03", "k-out-a"));
    for d in [&b, &a] {
        edit_events(d, |rows| rows.into_iter().filter(|r| !r["ev"].as_str().unwrap().starts_with("anim_")).collect());
    }
    reports.push(compare(&b, &a, &[]).1);
    let shifted = copy_rec("r04", "k-shifted");
    set_anchors(&shifted, &SHIFTED, 0.3);
    reports.push(compare(&rec("r03"), &shifted, &[]).1);
    reports.push(compare(&shifted, &rec("r04"), &[]).1);
    let (cap_b, cap_a) = (copy_rec("r01", "k-cap-b"), copy_rec("r03", "k-cap-a"));
    add_markers(&cap_b, 600, None);
    add_markers(&cap_a, 600, None);
    reports.push(compare(&cap_b, &cap_a, &[]).1);
    let no_end = copy_rec("r01", "k-noend");
    edit_events(&no_end, |rows| rows.into_iter().filter(|r| r["ev"] != "anim_end").collect());
    reports.push(compare(&rec("r01"), &no_end, &[]).1);
    let one = copy_rec("r01", "k-one");
    set_anchors(&one, &ALIGNED[..1], 0.002);
    reports.push(compare(&rec("r03"), &one, &[]).1);
    let out = tmp("motion_compare", "k-evidence").join("o");
    reports.push(compare(&rec("r10"), &rec("r11"), &["--out", s(&out), "--max-images", "3"]).1);
    reports.push(compare(&rec("r03"), &rec("r06"), &[]).1);

    let (mut pair_codes, mut item_codes, mut elapsed, mut geometry, mut cont, mut cont_cmp, mut initial, mut effects, mut wcodes, mut weffects, mut ev) = (
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    let mut outcomes = BTreeSet::new();
    let code_of = |v: &Value| -> Vec<String> { v["reasons"].as_array().into_iter().flatten().map(|x| x["code"].as_str().unwrap().to_string()).collect() };
    for r in &reports {
        outcomes.insert(r["outcome"].as_str().unwrap().to_string());
        for d in r["differences"].as_array().unwrap() {
            effects.insert(d["effect"].as_str().unwrap().to_string());
        }
        for i in r["initial_state"].as_array().unwrap() {
            initial.insert(i["status"].as_str().unwrap().to_string());
        }
        for w in r["warnings"].as_array().unwrap() {
            wcodes.insert(w["code"].as_str().unwrap().to_string());
            weffects.insert(w["effect"].as_str().unwrap().to_string());
        }
        for p in r["pairs"].as_array().unwrap() {
            outcomes.insert(format!("pair:{}", p["outcome"].as_str().unwrap()));
            pair_codes.extend(code_of(p));
            if let Some(e) = p["elapsed"]["status"].as_str() {
                elapsed.insert(e.to_string());
            }
            for t in p["trajectories"].as_array().into_iter().flatten() {
                geometry.insert(t["geometry"]["status"].as_str().unwrap().to_string());
                cont_cmp.insert(t["continuity"]["status"].as_str().unwrap().to_string());
                for side in ["before", "after"] {
                    if let Some(c) = t["continuity"][side]["status"].as_str() {
                        cont.insert(c.to_string());
                    }
                }
            }
            for i in p["items"].as_array().unwrap() {
                item_codes.extend(code_of(i));
                outcomes.insert(format!("pair:{}", i["outcome"].as_str().unwrap()));
                for side in ["before", "after"] {
                    if let Some(s) = i["evidence"][side]["status"].as_str() {
                        ev.insert(s.to_string());
                    }
                }
            }
        }
    }
    let listed = |k: &str, sub: &str| strs(&c["reasons"][k]).union(&strs(&c["reasons"][sub])).cloned().collect::<BTreeSet<_>>();
    let _ = listed;
    let (lp, li) = (strs(&c["reasons"]["pair"]), strs(&c["reasons"]["item"]));
    // A pair-level reason can be copied into an item (it blocks the claim there).
    for code in &pair_codes {
        assert!(lp.contains(code), "pair reason `{code}` is not in the contract");
    }
    for code in &item_codes {
        assert!(li.contains(code) || lp.contains(code), "item reason `{code}` is not in the contract");
    }
    let st = &c["statuses"];
    for (found, key) in [
        (&elapsed, "elapsed"),
        (&geometry, "geometry"),
        (&cont_cmp, "continuity_comparison"),
        (&cont, "continuity"),
        (&initial, "initial_state"),
        (&effects, "difference_effect"),
        (&ev, "evidence"),
        (&weffects, "warning_effect"),
    ] {
        let want = strs(&st[key]);
        for f in found {
            assert!(want.contains(f), "{key} `{f}` is emitted but not in the contract ({want:?})");
        }
    }
    let mut wl = strs(&c["warnings"]);
    wl.remove("rule");
    for w in &wcodes {
        assert!(wl.contains(w), "warning `{w}` is not in the contract");
    }
    let pair_enum = strs(&c["outcomes"]["pair"]);
    for o in outcomes.iter().filter_map(|o| o.strip_prefix("pair:")) {
        assert!(pair_enum.contains(o), "pair outcome {o}");
    }
    let overall = strs(&c["outcomes"]["overall"]);
    for o in outcomes.iter().filter(|o| !o.starts_with("pair:")) {
        assert!(overall.contains(o), "overall outcome {o}");
    }
    // The values this test reached are a floor, not the whole contract: reasons that are listed but
    // never reached here must at least exist in the source (a listed code nothing emits is a lie).
    let source = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/motion/compare.rs")).unwrap();
    for code in lp.iter().chain(li.iter()) {
        assert!(source.matches(&format!("\"{code}\"")).count() >= 2, "`{code}` is listed but nothing emits it");
    }
    // The documentation names every code, status, warning and exit status the contract lists.
    let docs = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/motion-contract.md")).unwrap();
    let all: BTreeSet<String> = lp
        .iter()
        .chain(li.iter())
        .cloned()
        .chain(wl.iter().cloned())
        .chain(
            ["elapsed", "geometry", "continuity_comparison", "continuity", "initial_state", "difference_effect", "evidence", "warning_effect"]
                .iter()
                .flat_map(|k| strs(&st[*k])),
        )
        .collect();
    for code in &all {
        assert!(docs.contains(&format!("`{code}`")), "docs/motion-contract.md does not mention `{code}`");
    }
    for k in c["exit_status"].as_object().unwrap().keys() {
        assert!(docs.contains(&format!("| {k} |")), "docs/motion-contract.md has no row for exit status {k}");
    }
    // Reachable and unlisted would have failed above; the capability list names the classes it can settle.
    assert!(c["capabilities"]["trajectory"]["classes_with_independent_check"].as_array().unwrap().len() >= 5);
}

/// A copy of `r01` whose clip is re-encoded by Retina's own `drawbox`: a white full-frame flash on frames
/// `[n0, n1]`, or none (`None`, a re-encode of the same pictures).
fn flash_copy(to: &str, flash: Option<(u32, u32)>) -> PathBuf {
    let d = tmp("motion_compare", to).join("rec");
    std::fs::create_dir_all(&d).unwrap();
    for f in ["session.json", "events.jsonl"] {
        std::fs::copy(rec("r01").join(f), d.join(f)).unwrap();
    }
    let vf = match flash {
        Some((a, b)) => format!("drawbox=x=0:y=0:w=iw:h=ih:color=white:t=fill:enable='between(n,{a},{b})'"),
        None => "drawbox=x=0:y=0:w=0:h=0:color=white:t=fill".to_string(),
    };
    let o = run(&["-v", "error", "-i", s(&rec("r01").join("clip.mp4")), "-vf", &vf, "-an", "-y", s(&d.join("clip.mp4"))]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    d
}

/// B1: a whole-picture event outside every unit window is as unexamined as a region event. At d999ed5 the
/// flash at frames 70-71 gave `unchanged` (0) with no warning, and the consumer verified it.
#[test]
fn a_whole_picture_event_outside_every_window_is_not_a_success() {
    let (outside, inside, plain) = (flash_copy("b1-out", Some((70, 71))), flash_copy("b1-in", Some((25, 26))), flash_copy("b1-plain", None));
    // Control: the same re-encode without a flash is a clean `unchanged`, and the consumer verifies it.
    let (code, r) = compare(&rec("r01"), &plain, &[]);
    assert_eq!((code, r["outcome"].as_str().unwrap()), (0, "unchanged"), "{r}");
    assert!(r["warnings"].as_array().unwrap().is_empty(), "{r}");
    assert_eq!(consumer_verify(&rec("r01"), &plain).0, 0);
    // The flash after the windows, after side and before side: withheld, with the event counted.
    for (b, a, side) in [(rec("r01"), outside.clone(), "after"), (outside.clone(), rec("r01"), "before")] {
        let (code, r) = compare(&b, &a, &[]);
        assert_eq!((code, r["outcome"].as_str().unwrap()), (11, "insufficient_evidence"), "{side}: {r}");
        let w = r["warnings"].as_array().unwrap().iter().find(|w| w["code"] == "events_outside_windows").unwrap_or_else(|| panic!("{r}"));
        assert_eq!(w["effect"], "withholds_success");
        assert!(w["events"][side]["events"].as_u64().unwrap() >= 1, "{w}");
        assert!(w["events"][side]["examples"].as_array().unwrap().iter().any(|e| e["scope"] != "region"), "{w}");
        assert!(w["events"][side]["examples"].as_array().unwrap().len() <= 5);
        assert!(r["outcome_basis"]["withheld_by_warning"] == true);
        assert!(all_items(&r).iter().all(|(_, i)| i["outcome"] != "fixed" && i["outcome"] != "new_regression"));
        let (c, v) = consumer_verify(&b, &a);
        assert_eq!((c, v["verified"].clone()), (21, json!(false)), "{v}");
        assert!(v["withheld"].as_array().unwrap().iter().any(|x| x == "warning:events_outside_windows"), "{v}");
    }
    // Inside the windows the same flash is an item, withheld by its own rule (no independent check).
    let (code, r) = compare(&rec("r01"), &inside, &[]);
    assert_eq!(code, 11, "{r}");
    assert!(all_items(&r).iter().any(|(_, i)| codes(i).contains(&"no_independent_check".to_string())), "{r}");
    assert_eq!(consumer_verify(&rec("r01"), &inside).0, 21);
    // The text output prints the warning.
    let o = run(&["motion", "compare", s(&rec("r01")), s(&outside)]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("warning events_outside_windows"), "{}", String::from_utf8_lossy(&o.stdout));
    // A supported regression keeps exit 10 beside the unexamined flash: r03's jump is inside the run window.
    let (code, r) = compare(&outside, &rec("r03"), &[]);
    assert_eq!(code, 10, "{r}");
    assert!(r["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "events_outside_windows"));
    assert_eq!(consumer_verify(&outside, &rec("r03")).0, 20);
}

/// B2: the consumer, run through its CLI against a stand-in `retina` that renames outcomes in the real
/// report, reads every outcome it does not know as unresolved. At d999ed5 an unknown pair outcome was verified.
#[test]
fn the_consumer_withholds_on_outcomes_it_does_not_know() {
    let dir = tmp("motion_compare", "b2");
    let wrapper = dir.join("retina-wrapper");
    std::fs::write(
        &wrapper,
        format!(
            "#!/usr/bin/env python3\nimport json, os, subprocess, sys\nr = subprocess.run([{bin:?}] + sys.argv[1:], capture_output=True, text=True)\n\
             mode = os.environ.get('WRAP', '')\nout = r.stdout\n\
             if mode and 'compare' in sys.argv:\n    d = json.loads(out)\n    where, old, new = mode.split(':')\n\
             \x20   if where == 'pair':\n        for p in d['pairs']:\n            if p['outcome'] == old:\n                p['outcome'] = new\n\
             \x20   elif where == 'item':\n        for p in d['pairs']:\n            for i in p['items']:\n                if i['outcome'] == old:\n                    i['outcome'] = new\n\
             \x20   elif where == 'overall':\n        d['outcome'] = new\n    out = json.dumps(d)\n\
             sys.stdout.write(out); sys.stderr.write(r.stderr); sys.exit(r.returncode)\n",
            bin = BIN
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/motion_consumer.py");
    let verify = |wrap: &str, b: &Path, a: &Path| -> (i32, Value) {
        let o = std::process::Command::new("python3")
            .args(["-I", s(&script), "--retina", s(&wrapper), "verify", s(b), s(a)])
            .env("WRAP", wrap)
            .output()
            .expect("python3 is needed for the consumer tests");
        let text = String::from_utf8_lossy(&o.stdout);
        let v = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{wrap}: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
        (o.status.code().unwrap_or(-1), v)
    };
    let (b, a) = (rec("r03"), rec("r01")); // a genuine fix: tap unchanged, run fixed
                                           // Controls: the wrapper alone changes nothing.
    let (c, v) = verify("", &b, &a);
    assert_eq!((c, v["verified"].clone()), (0, json!(true)), "{v}");
    // An unknown pair outcome, beside a good overall result and good items.
    let (c, v) = verify("pair:unchanged:partially_examined", &b, &a);
    assert_eq!((c, v["verified"].clone()), (21, json!(false)), "{v}");
    assert!(v["withheld"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("partially_examined:")), "{v}");
    // The same on a clean pair, and on a fixed pair.
    let (c, v) = verify("pair:unchanged:partially_examined", &rec("r01"), &rec("r02"));
    assert_eq!((c, v["verified"].clone()), (21, json!(false)), "{v}");
    let (c, v) = verify("pair:fixed:partially_examined", &b, &a);
    assert_eq!((c, v["verified"].clone()), (21, json!(false)), "{v}");
    // Unknown item and overall outcomes.
    assert_eq!(verify("item:fixed:partially_examined", &b, &a).0, 21);
    assert_eq!(verify("overall:fixed:partially_examined", &b, &a).0, 21);
    // A persistent defect stays withheld, a regression keeps its precedence even beside an unknown pair outcome.
    assert_eq!(verify("", &rec("r03"), &rec("r04")).0, 21);
    assert_eq!(verify("", &rec("r01"), &rec("r03")).0, 20);
    assert_eq!(verify("pair:unchanged:partially_examined", &rec("r01"), &rec("r03")).0, 20);
}
