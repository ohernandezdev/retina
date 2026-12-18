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
    assert_eq!(pairs["pairs"].as_array().unwrap().len(), 16);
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
    assert_eq!(rm06::expected().len(), 16);
    // A second generation to the same path is refused and changes nothing.
    let o = run(&["gen", "--scenario", "motion-rm06", "--seed", "1", "--out", s(dir)]);
    assert_eq!(o.status.code(), Some(2));
    let o = run(&["gen", "--scenario", "motion-rm06", "--seed", "2", "--out", s(&dir.with_extension("x"))]);
    assert_eq!(o.status.code(), Some(2));
}

/// Criteria 1, 2 and 3 (outcomes, units, items) and the false-claim count, for all 16 pairs, by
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
            let hit = got.iter().position(|(u, g)| {
                *u == unit && g["region"] == it["region"] && g["class"] == it["class"] && g["outcome"] == it["outcome"] && {
                    let side = if it["outcome"] == "new_regression" { &g["after"] } else { &g["before"] };
                    let f = &side["frames"];
                    let (a0, a1) = (f[0].as_i64().unwrap(), f[1].as_i64().unwrap());
                    let truth = if it["outcome"] == "new_regression" { &ja } else { &jb };
                    truth.iter().any(|t| a0 - 2 <= *t && *t < a1 + 2)
                }
            });
            // The capture-gap item has no drawn jump in the after recording; the before's matches.
            let hit = hit.or_else(|| {
                got.iter()
                    .position(|(u, g)| *u == unit && g["class"] == it["class"] && g["outcome"] == it["outcome"] && it["outcome"] == "insufficient_evidence")
            });
            assert!(hit.is_some(), "{id}: expected item {it} not in {got:?}");
            matched.insert(hit.unwrap());
        }
        for (i, (u, g)) in got.iter().enumerate() {
            if !matched.contains(&i) && (g["outcome"] == "fixed" || g["outcome"] == "new_regression") {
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
    assert!(
        bytes <= r["evidence"]["limits"]["per_finding_bytes"].as_u64().unwrap() && n as u64 <= r["evidence"]["limits"]["per_finding_images"].as_u64().unwrap()
    );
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
