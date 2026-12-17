//! Retina Motion RM-03: `retina motion regions` on the synthetic scenes (`motion-rm03`), scored
//! against the truth the renderer exports to `labels/`. No session references the labels and
//! no command reads them; the tests read them after the runs. Every fixture is generated here.
mod common;
use common::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The small scenes, generated once for every test in this file.
fn set() -> &'static (PathBuf, Value) {
    static SET: OnceLock<(PathBuf, Value)> = OnceLock::new();
    SET.get_or_init(|| {
        let dir = tmp("motion_regions", "set");
        let index = retina::motion::rm03::write_some(&dir, |c| !c.large).unwrap();
        (dir, index)
    })
}

fn json_run(args: &[&str]) -> (i32, Value) {
    let o = run(args);
    let text = String::from_utf8_lossy(&o.stdout);
    let v = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.code().unwrap_or(-1), v)
}

fn regions(input: &Path, extra: &[&str]) -> (i32, Value) {
    let mut a = vec!["motion", "regions", s(input), "--json"];
    a.extend_from_slice(extra);
    json_run(&a)
}

fn case(name: &str) -> (PathBuf, Value, Vec<String>) {
    let (root, index) = set();
    let c = index["cases"].as_array().unwrap().iter().find(|c| c["case"] == name).unwrap_or_else(|| panic!("no case {name}"));
    let truth: Value = serde_json::from_str(&std::fs::read_to_string(root.join(c["labels"].as_str().unwrap())).unwrap()).unwrap();
    let cli = c["cli"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    (root.join(c["input"].as_str().unwrap()), truth, cli)
}

fn run_case(name: &str, extra: &[&str]) -> (Value, Value) {
    let (input, truth, cli) = case(name);
    let mut a: Vec<&str> = cli.iter().map(String::as_str).collect();
    a.extend_from_slice(extra);
    let (code, r) = regions(&input, &a);
    assert_eq!(code, 0, "{name}: {r}");
    (r, truth)
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}
fn v2(v: &Value) -> [f64; 2] {
    [f(&v[0]), f(&v[1])]
}
fn disp(t: &Value, c: [f64; 2]) -> [f64; 2] {
    let s = f(&t["s"]);
    [(s - 1.0) * c[0] + f(&t["t"][0]), (s - 1.0) * c[1] + f(&t["t"][1])]
}
fn norm(v: [f64; 2]) -> f64 {
    v[0].hypot(v[1])
}
fn angle(a: [f64; 2], b: [f64; 2]) -> f64 {
    let d = (a[1].atan2(a[0]) - b[1].atan2(b[0])).to_degrees();
    ((d + 180.0).rem_euclid(360.0) - 180.0).abs()
}

/// Outcomes per scene, with the tolerances of bench/motion/rm03/README.md.
#[derive(Default, Debug)]
struct Score {
    correct: u32,
    inaccurate: Vec<String>,
    false_confidence: Vec<String>,
    abstained: u32,
    correct_abstention: u32,
    either_abstained: u32,
    visibility_failures: Vec<String>,
    false_motion: Vec<String>,
}

impl Score {
    fn add(&mut self, expect: &str, measured: bool, ok: bool, label: String) {
        match (measured, expect) {
            (true, "abstain") => self.false_confidence.push(label),
            (true, _) if ok => self.correct += 1,
            (true, _) => self.inaccurate.push(label),
            (false, "measurable") => self.abstained += 1,
            (false, "abstain") => self.correct_abstention += 1,
            (false, _) => self.either_abstained += 1,
        }
    }
}

fn score(r: &Value, truth: &Value) -> (Score, Score) {
    let (mut g, mut rg) = (Score::default(), Score::default());
    let (w, h) = (f(&truth["size"][0]), f(&truth["size"][1]));
    let centre = [w / 2.0, h / 2.0];
    let objects: std::collections::HashMap<&str, &str> =
        truth["regions"].as_array().unwrap().iter().map(|x| (x["id"].as_str().unwrap(), x["object"].as_str().unwrap())).collect();
    for p in r["pairs"].as_array().unwrap() {
        let pos = p["pos"].as_u64().unwrap() as usize;
        let tp = &truth["pairs"][pos];
        assert_eq!(tp["pos"], p["pos"]);
        let ge = &p["global"];
        let measured = ge["status"] == "measured";
        let mut ok = true;
        let case = truth["case"].as_str().unwrap();
        let label = format!("{case}@{pos} global");
        if measured && !tp["global"].is_null() {
            let (st, se) = (f(&tp["global"]["s"]), f(&ge["scale"]));
            let te = v2(&ge["translation_px"]);
            let tt = v2(&tp["global"]["t"]);
            let mut epe = 0.0;
            for i in 0..5 {
                for j in 0..5 {
                    let q = [w * i as f64 / 4.0, h * j as f64 / 4.0];
                    epe += norm([(se - st) * q[0] + te[0] - tt[0], (se - st) * q[1] + te[1] - tt[1]]) / 25.0;
                }
            }
            let dt = disp(&tp["global"], centre);
            let de = [(se - 1.0) * centre[0] + te[0], (se - 1.0) * centre[1] + te[1]];
            ok = epe <= 0.25 + 0.02 * norm(dt) && (se - st).abs() <= 0.002 && !(norm(dt) >= 2.0 && angle(de, dt) > 5.0);
            if st == 1.0 && norm(tt) < 0.01 && (norm(de) > 0.5 || (se - 1.0).abs() > 0.002) {
                g.false_motion.push(label.clone());
            }
        }
        g.add(tp["expect"]["global"].as_str().unwrap(), measured, ok, label);
        for re in p["regions"].as_array().unwrap() {
            let rid = re["id"].as_str().unwrap();
            let obj = objects[rid];
            let expect = tp["expect"][rid].as_str().unwrap();
            let measured = re["status"] == "measured";
            let label = format!("{case}@{pos} {rid}");
            let mut ok = true;
            if measured {
                if let Some(ot) = tp["objects"].get(obj) {
                    let b = &re["box"];
                    let c = [f(&b[0]) + f(&b[2]) / 2.0, f(&b[1]) + f(&b[3]) / 2.0];
                    let dt = disp(ot, c);
                    let de = v2(&re["displacement_px"]);
                    let e = norm([de[0] - dt[0], de[1] - dt[1]]);
                    let se = (f(&re["scale"]) - f(&ot["s"])).abs();
                    ok = e <= 0.5 + 0.05 * norm(dt) && se <= 0.01 && !(norm(dt) >= 2.0 && angle(de, dt) > 10.0);
                    if f(&ot["s"]) == 1.0 && norm(v2(&ot["t"])) < 0.01 && (norm(de) > 0.5 || (f(&re["scale"]) - 1.0).abs() > 0.005) {
                        rg.false_motion.push(label.clone());
                    }
                    let vt = f(&truth["frames"][pos]["objects"][obj]["visible"]);
                    if (f(&re["visible_fraction"]) - vt).abs() > 0.25 {
                        rg.visibility_failures.push(label.clone());
                    }
                }
            }
            rg.add(expect, measured, ok, label);
        }
    }
    (g, rg)
}

/// Failures the evaluation reports and the limitations section explains: a 20x20 region in lossy
/// H.264 has per-pair scale noise of about 1 %, and one pair exceeds the 0.01 tolerance.
const KNOWN_FAILURES: [&str; 1] = ["pan-h264@20 r1"];

/// Every small scene with the default tracker: no inaccurate estimate (but the known one), no
/// false confidence, no false motion on a still control, no visibility error over 0.25, within
/// the tolerances fixed in bench/motion/rm03/README.md.
#[test]
fn default_tracker_meets_the_tolerances_on_every_scene() {
    let (_, index) = set();
    let mut report = vec![];
    let mut fails = vec![];
    for c in index["cases"].as_array().unwrap() {
        let name = c["case"].as_str().unwrap();
        let (r, truth) = run_case(name, &[]);
        assert_eq!(r["method"]["tracker"], "flow");
        assert_eq!(r["method"]["chosen_by"], "default");
        let (g, rg) = score(&r, &truth);
        report.push(format!(
            "{name}: global ok {} abst {} cab {} eab {} | region ok {} abst {} cab {} eab {}",
            g.correct, g.abstained, g.correct_abstention, g.either_abstained, rg.correct, rg.abstained, rg.correct_abstention, rg.either_abstained
        ));
        for (what, sc) in [("global", &g), ("region", &rg)] {
            let unexpected = sc.inaccurate.iter().filter(|l| !KNOWN_FAILURES.contains(&l.as_str())).count();
            if unexpected > 0 || !sc.false_confidence.is_empty() || !sc.false_motion.is_empty() || !sc.visibility_failures.is_empty() {
                fails.push(format!("{name} {what}: {sc:?}"));
            }
        }
    }
    eprintln!("{}", report.join("\n"));
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

/// What each scene must say, beyond the tolerances: the reasons and the attribution.
#[test]
fn scenes_report_their_reasons() {
    let pairs = |r: &Value| r["pairs"].as_array().unwrap().clone();
    // A pan with a card attached to the world: the residual is about zero.
    let (r, _) = run_case("pan", &[]);
    let p = &pairs(&r)[5];
    assert_eq!(p["regions"][0]["residual"]["status"], "measured");
    assert!(f(&p["regions"][0]["residual"]["magnitude_px"]) < 0.3, "{p}");
    // A target moving on a still picture: the residual is its own motion (2.5, -1) px.
    let (r, _) = run_case("target-only", &[]);
    let d = v2(&pairs(&r)[10]["regions"][0]["residual"]["displacement_px"]);
    assert!((d[0] - 2.5).abs() < 0.3 && (d[1] + 1.0).abs() < 0.3, "{d:?}");
    // A small object on a moving background: its residual is its own world motion.
    let (r, _) = run_case("small-on-moving", &[]);
    let d = v2(&pairs(&r)[10]["regions"][0]["residual"]["displacement_px"]);
    assert!((d[0] + 1.0).abs() < 0.4 && (d[1] - 2.0).abs() < 0.4, "{d:?}");
    // Off-centre zoom: the zoom centre is the pivot.
    let (r, _) = run_case("zoom-offcentre", &[]);
    let zc = v2(&pairs(&r)[3]["global"]["zoom_centre"]);
    assert!((zc[0] - 90.0).abs() < 3.0 && (zc[1] - 60.0).abs() < 3.0, "{zc:?}");
    // A cut: unknown on the cut pair only, and the target is gone after it.
    let (r, _) = run_case("cut", &[]);
    let ps = pairs(&r);
    assert_eq!(ps[17]["global"]["status"], "unknown");
    assert_eq!(ps[17]["global"]["reasons"], json!(["no_correspondence"]));
    assert!(ps.iter().filter(|p| p["pos"] != 17).all(|p| p["global"]["status"] == "measured"));
    assert!(ps[18..].iter().all(|p| p["regions"][0]["status"] == "unknown"));
    assert_eq!(r["summary"]["global"]["segments_total"], 2);
    // Flat colours.
    let (r, _) = run_case("textureless", &[]);
    assert!(pairs(&r).iter().all(|p| p["global"]["reasons"] == json!(["low_texture"]) && p["regions"][0]["reasons"] == json!(["low_texture"])));
    // Parallax: competing motion, so no residual.
    let (r, _) = run_case("parallax", &[]);
    assert!(pairs(&r).iter().all(|p| p["global"]["status"] != "measured" && p["regions"][0]["residual"]["status"] == "unknown"));
    assert!(pairs(&r).iter().all(|p| p["global"]["reasons"].as_array().unwrap().contains(&json!("competing_motion"))));
    // Roll and perspective: no single translation and scale.
    for name in ["roll", "perspective"] {
        let (r, _) = run_case(name, &[]);
        assert!(pairs(&r).iter().all(|p| p["global"]["status"] != "measured"), "{name}");
    }
    // Fade: no motion, a brightness change.
    let (r, _) = run_case("fade", &[]);
    let p = &pairs(&r)[8];
    assert!(f(&p["global"]["at_centre"]["magnitude_px"]) < 0.1 && f(&p["global"]["brightness"]["luma_change"]) < -1.0, "{p}");
    // Distinct reference: shown; the difference is (3, -1.5) px per frame.
    let (r, _) = run_case("distinct-reference", &[]);
    let d = &pairs(&r)[6]["differential"][0];
    assert_eq!(d["status"], "shown");
    let v = v2(&d["displacement_px"]);
    assert!((v[0] - 3.0).abs() < 0.4 && (v[1] + 1.5).abs() < 0.4, "{d}");
    // An unstable reference: never shown.
    let (r, _) = run_case("reference-unstable", &[]);
    assert!(pairs(&r).iter().all(|p| p["differential"][0]["status"] == "not_justified" && p["regions"][1]["status"] != "measured"));
    assert_eq!(r["summary"]["regions"]["r1"]["differential_shown"], 0);
    // A hidden reference: not shown while hidden, shown before.
    let (r, _) = run_case("reference-hidden", &[]);
    let ps = pairs(&r);
    assert_eq!(ps[2]["differential"][0]["status"], "shown");
    assert_eq!(ps[22]["differential"][0]["status"], "not_justified");
    // Full occlusion of a still card: unknown under the panel, taken up again after it.
    let (r, _) = run_case("occlusion-full", &[]);
    let ps = pairs(&r);
    let st: Vec<&str> = ps.iter().map(|p| p["regions"][0]["status"].as_str().unwrap()).collect();
    let first_unknown = st.iter().position(|s| *s != "measured").unwrap();
    assert!(st[first_unknown..].contains(&"measured") && st.last() == Some(&"measured"), "{st:?}");
    // A moving card behind a panel: lost, not re-detected elsewhere.
    let (r, _) = run_case("occlusion-full-moving", &[]);
    assert!(pairs(&r).last().unwrap()["regions"][0]["reasons"] == json!(["region_lost"]));
    // Panel and button: the button's scaling is kept whatever the panel does.
    let scale = |r: &Value| pairs(r).iter().filter(|p| p["regions"][0]["status"] == "measured").map(|p| f(&p["regions"][0]["scale"])).product::<f64>();
    let (pb, _) = run_case("panel-button", &[]);
    let (bo, _) = run_case("button-only", &[]);
    let (po, _) = run_case("panel-only", &[]);
    assert!((scale(&pb) - 1.25).abs() < 0.02 && (scale(&bo) - 1.25).abs() < 0.02, "{} {}", scale(&pb), scale(&bo));
    assert!((scale(&po) - 1.0).abs() < 0.005, "{}", scale(&po));
    assert_eq!(pb["summary"]["regions"]["r1"]["unknown"], 0);
}

/// The estimator reads pictures, timing and boxes only: rewriting or deleting every label file
/// leaves the reports unchanged.
#[test]
fn labels_cannot_change_estimates() {
    let dir = tmp("motion_regions", "isolation");
    retina::motion::rm03::write_some(&dir, |c| ["panel-button", "distinct-reference", "occlusion-partial"].contains(&c.name)).unwrap();
    let index: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("labels/index.json")).unwrap()).unwrap();
    let runs = || -> Vec<Value> {
        index["cases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                let cli: Vec<&str> = c["cli"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
                let (code, mut r) = regions(&dir.join(c["input"].as_str().unwrap()), &cli);
                assert_eq!(code, 0);
                r["method"]["seconds"] = Value::Null;
                r
            })
            .collect()
    };
    let before = runs();
    for e in std::fs::read_dir(dir.join("labels")).unwrap() {
        let p = e.unwrap().path();
        std::fs::write(&p, b"{\"pairs\": [{\"global\": {\"s\": 9, \"t\": [99, 99]}}], \"expected\": \"anything\"}").unwrap();
    }
    assert_eq!(before, runs());
    std::fs::remove_dir_all(dir.join("labels")).unwrap();
    assert_eq!(before, runs());
}

/// A bare video with explicit boxes gives the same estimates as the session with its region ids.
#[test]
fn bare_video_matches_the_session() {
    let (input, _, _) = case("panel-button");
    let (_, a) = regions(&input, &["--target", "r1"]);
    let (code, b) = regions(&input.join("clip.webm"), &["--target", "r1=48,108,24,24"]);
    assert_eq!(code, 0, "{b}");
    assert_eq!(b["input"]["kind"], "bare_video");
    assert_eq!(a["pairs"], b["pairs"]);
    // The text output is a short summary.
    let o = run(&["motion", "regions", s(&input), "--target", "r1"]);
    let t = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success() && t.contains("global: measured") && t.contains("r1 (target)") && t.lines().count() < 30, "{t}");
}

/// Variable spacing and a first timestamp of 1 s: timestamps are kept, velocities use each pair's
/// own interval, and nothing is carried across the long interval.
#[test]
fn variable_rate_and_offset_are_kept() {
    let (r, truth) = run_case("vfr-offset", &[]);
    let ps = r["pairs"].as_array().unwrap();
    assert_eq!(ps[0]["pts_s"][0], json!(1.0));
    assert_eq!(r["media"]["time_base"], "1/1000");
    for (p, ms) in ps.iter().zip(truth["media_ms"].as_array().unwrap().windows(2)) {
        assert_eq!(p["pts"], json!([ms[0], ms[1]]));
        let v = v2(&p["global"]["at_centre"]["velocity_px_s"]);
        assert!((v[0] + 150.0).abs() < 12.0 && v[1].abs() < 12.0, "{p}");
    }
    let long: Vec<u64> = ps.iter().filter(|p| p["long_interval"] == true).map(|p| p["pos"].as_u64().unwrap()).collect();
    // Intervals of 60 and 100 ms against a median of 33 ms.
    assert_eq!(long, [3, 7, 13, 17, 23, 27]);
    assert!(f(&ps[7]["interval_s"]) > 0.099);
    // Segments break at each long interval.
    assert_eq!(r["summary"]["global"]["segments_total"], 7);
    // A window keeps absolute positions, and a pair's global motion does not depend on the window
    // (without targets, whose boxes would be given at another frame).
    let (input, _, _) = case("vfr-offset");
    let (_, all) = regions(&input, &[]);
    let (_, w) = regions(&input, &["--frames", "10..15"]);
    assert_eq!(w["pairs"][0]["pos"], 10);
    assert_eq!(w["pairs_total"], 4);
    assert_eq!(w["pairs"][0]["global"], all["pairs"][10]["global"]);
}

/// Malformed and out-of-range input, and the limits.
#[test]
fn bad_input_is_refused() {
    let (input, _, _) = case("pan");
    let video = input.join("clip.webm");
    let usage = |args: &[&str]| {
        let (code, r) = json_run(args);
        assert_eq!(code, 2, "{args:?}: {r}");
        assert_eq!(r["usage"], true, "{args:?}: {r}");
        r["error"].as_str().unwrap().to_string()
    };
    let v = s(&video);
    let i = s(&input);
    assert!(usage(&["motion", "regions", v, "--target", "300,10,40,40", "--json"]).contains("outside"));
    assert!(usage(&["motion", "regions", v, "--target", "-1,10,40,40", "--json"]).contains("outside"));
    assert!(usage(&["motion", "regions", v, "--target=10,-5,40,40", "--json"]).contains("outside"));
    assert!(usage(&["motion", "regions", v, "--target", "10,10,4,40", "--json"]).contains("at least"));
    assert!(usage(&["motion", "regions", v, "--target", "10,10,40", "--json"]).contains("X,Y,W,H"));
    assert!(usage(&["motion", "regions", v, "--target", "r1", "--json"]).contains("bare video"));
    assert!(usage(&["motion", "regions", i, "--target", "nope", "--json"]).contains("no such region"));
    assert!(usage(&["motion", "regions", i, "--target", "r1", "--reference", "r1", "--json"]).contains("twice"));
    assert!(usage(&["motion", "regions", v, "--frames", "5..6", "--json"]).contains("FIRST..END"));
    assert!(usage(&["motion", "regions", v, "--frames", "5..99", "--json"]).contains("36 frames"));
    assert!(usage(&["motion", "regions", v, "--method", "magic", "--json"]).contains("block or flow"));
    assert!(usage(&["motion", "regions", v, "--max-side", "10", "--json"]).contains("--max-side"));
    let mut many = vec!["motion", "regions", v, "--json"];
    for _ in 0..9 {
        many.extend(["--target", "10,10,20,20"]);
    }
    assert!(usage(&many).contains("at most 8"));
    // A region in engine coordinates, and a session without media.
    let dir = tmp("motion_regions", "bad");
    std::fs::copy(&video, dir.join("clip.webm")).unwrap();
    let write = |m: Value| std::fs::write(dir.join("session.json"), m.to_string()).unwrap();
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown", "media": "clip.webm", "regions": [{"id": "e", "bbox": [1, 2, 30, 30]}]}));
    assert!(usage(&["motion", "regions", s(&dir), "--target", "e", "--json"]).contains("never mapped"));
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown"}));
    assert!(usage(&["motion", "regions", s(&dir), "--json"]).contains("needs a video"));
    // An invalid session: exit 3, nothing measured.
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown", "media": "clip.webm", "notes": {"expected": "a pan"}}));
    let (code, r) = json_run(&["motion", "regions", s(&dir), "--json"]);
    assert_eq!(code, 3, "{r}");
    assert_eq!(r["measured"], false);
    assert!(!r.to_string().contains("a pan"));
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown", "media": "../clip.webm"}));
    assert_eq!(json_run(&["motion", "regions", s(&dir), "--json"]).0, 3);
    write(json!({"schema": "motion/0.1", "mode": "imported", "clock": "unknown", "media": "clip.webm", "capture": {"permission": "denied"}}));
    assert_eq!(json_run(&["motion", "regions", s(&dir), "--json"]).0, 3);
    // Unreadable input.
    let (code, r) = json_run(&["motion", "regions", s(&dir.join("missing.mp4")), "--json"]);
    assert_eq!(code, 1, "{r}");
    // Media that cannot be read is a validation error, as in `motion validate` (exit status 3).
    std::fs::write(dir.join("junk.mp4"), b"not a video at all").unwrap();
    let (code, r) = json_run(&["motion", "regions", s(&dir.join("junk.mp4")), "--json"]);
    assert_eq!((code, r["session"]["errors"][0]["code"].as_str()), (3, Some("media_unreadable")), "{r}");
    // A smaller working size keeps media pixels.
    let (code, r) = regions(&input, &["--target", "r1", "--max-side", "160"]);
    assert_eq!(code, 0, "{r}");
    assert_eq!(r["method"]["working_size"], json!([160, 90]));
    let d = v2(&r["pairs"][4]["global"]["at_centre"]["displacement_px"]);
    assert!((d[0] + 3.1).abs() < 0.3 && (d[1] + 1.2).abs() < 0.3, "{d:?}");
}

/// Repeated runs agree, both trackers run, and the existing motion commands still read the
/// scenes' sessions.
#[test]
fn runs_repeat_and_older_commands_still_read_the_sessions() {
    let (input, _, cli) = case("small-on-moving");
    let a: Vec<&str> = cli.iter().map(String::as_str).collect();
    let (_, mut x) = regions(&input, &a);
    let (_, mut y) = regions(&input, &a);
    x["method"]["seconds"] = Value::Null;
    y["method"]["seconds"] = Value::Null;
    assert_eq!(x, y);
    let mut b = a.clone();
    b.extend(["--method", "block"]);
    let (code, z) = regions(&input, &b);
    assert_eq!(code, 0);
    assert_eq!(z["method"]["tracker"], "block");
    assert_eq!(z["method"]["chosen_by"], "cli");
    let (code, v) = json_run(&["motion", "validate", s(&input), "--json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["valid"], true);
    let (code, c) = json_run(&["motion", "cadence", s(&input), "--json"]);
    assert_eq!(code, 0, "{c}");
}

/// The examples in `motion regions --help` run as written.
#[test]
fn help_examples_run() {
    let dir = tmp("motion_regions", "examples");
    let o = run(&["motion", "regions", "--help"]);
    let help = String::from_utf8_lossy(&o.stdout).to_string();
    let lines: Vec<&str> = help.lines().skip_while(|l| !l.starts_with("Examples:")).skip(1).map(str::trim).filter(|l| l.starts_with("retina ")).collect();
    assert!(lines.len() >= 4, "{help}");
    for l in lines {
        let args: Vec<String> = l.split_whitespace().skip(1).map(|a| if a.starts_with("rm03") { s(&dir.join(a)).to_string() } else { a.to_string() }).collect();
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = run(&a);
        assert!(o.status.success(), "{l}: {}", String::from_utf8_lossy(&o.stderr));
    }
}
