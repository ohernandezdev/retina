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

/// The expanded scenes (seed 3) without the 1080p one, generated once.
fn set3() -> &'static (PathBuf, Value) {
    static SET: OnceLock<(PathBuf, Value)> = OnceLock::new();
    SET.get_or_init(|| {
        let dir = tmp("motion_regions", "set3");
        let index = retina::motion::rm03::write_some_seed(&dir, 3, |c| !c.large).unwrap();
        (dir, index)
    })
}

fn run3(name: &str, extra: &[&str]) -> (Value, Value) {
    let (root, index) = set3();
    let c = index["cases"].as_array().unwrap().iter().find(|c| c["case"] == name).unwrap_or_else(|| panic!("no case {name}"));
    let truth: Value = serde_json::from_str(&std::fs::read_to_string(root.join(c["labels"].as_str().unwrap())).unwrap()).unwrap();
    let mut a: Vec<String> = c["cli"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    a.extend(extra.iter().map(|x| x.to_string()));
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    let (code, r) = regions(&root.join(c["input"].as_str().unwrap()), &a);
    assert_eq!(code, 0, "{name}: {r}");
    (r, truth)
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
/// Where a truth transform (`s`, `t`, optional 2x2 `a`) takes `c`, minus `c`.
fn disp(t: &Value, c: [f64; 2]) -> [f64; 2] {
    let q = match t.get("a").filter(|a| !a.is_null()) {
        Some(a) => [f(&a[0][0]) * c[0] + f(&a[0][1]) * c[1] + f(&t["t"][0]), f(&a[1][0]) * c[0] + f(&a[1][1]) * c[1] + f(&t["t"][1])],
        None => [f(&t["s"]) * c[0] + f(&t["t"][0]), f(&t["s"]) * c[1] + f(&t["t"][1])],
    };
    [q[0] - c[0], q[1] - c[1]]
}
/// The truth's uniform scale, or None for a rotation or shear.
fn tscale(t: &Value) -> Option<f64> {
    match t.get("a").filter(|a| !a.is_null()) {
        Some(a) => ((f(&a[0][1])).abs() < 1e-9 && (f(&a[1][0])).abs() < 1e-9 && (f(&a[0][0]) - f(&a[1][1])).abs() < 1e-9).then(|| f(&a[0][0])),
        None => Some(f(&t["s"])),
    }
}
fn norm(v: [f64; 2]) -> f64 {
    v[0].hypot(v[1])
}
fn angle(a: [f64; 2], b: [f64; 2]) -> f64 {
    let d = (a[1].atan2(a[0]) - b[1].atan2(b[0])).to_degrees();
    ((d + 180.0).rem_euclid(360.0) - 180.0).abs()
}

/// Outcomes of one kind of estimate (global, regions, residual, differential), with the
/// tolerances of bench/motion/rm03/README.md. The same aggregation as scripts/rm03_score.py:
/// denominators come from the truth; a scale left unknown neither passes nor fails.
#[derive(Default, Debug)]
struct Score {
    scored: u32,
    correct: u32,
    measurable: u32,
    abstained: u32,
    correct_abstention: u32,
    either_abstained: u32,
    displacement_failures: Vec<String>,
    scale_failures: Vec<String>,
    measured_when_abstain: Vec<String>,
    visibility_failures: Vec<String>,
    false_motion: Vec<String>,
    scale_unknown: u32,
    scale_scored: u32,
}

impl Score {
    fn add(&mut self, label: String, expect: &str, measured: bool, disp_ok: bool, scale_ok: Option<bool>) {
        assert!(["measurable", "either", "abstain"].contains(&expect), "{label}: expectation {expect}");
        self.scored += 1;
        self.measurable += (expect == "measurable") as u32;
        match (measured, expect) {
            (true, "abstain") => self.measured_when_abstain.push(label),
            (true, _) => {
                if !disp_ok {
                    self.displacement_failures.push(label.clone());
                }
                if scale_ok == Some(false) {
                    self.scale_failures.push(label);
                }
                self.correct += (disp_ok && scale_ok != Some(false)) as u32;
            }
            (false, "measurable") => self.abstained += 1,
            (false, "abstain") => self.correct_abstention += 1,
            (false, _) => self.either_abstained += 1,
        }
    }
    fn failures(&self) -> usize {
        self.displacement_failures.len() + self.scale_failures.len() + self.measured_when_abstain.len()
    }
}

/// The four kinds scored for one report.
#[derive(Default, Debug)]
struct Scores {
    global: Score,
    regions: Score,
    residual: Score,
    differential: Score,
}

/// Checks that the report covers exactly the truth's pairs, regions, residuals and
/// differentials (nothing missing, repeated, added or cut), then scores every truth row.
fn score(r: &Value, truth: &Value) -> Result<Scores, String> {
    let case = truth["case"].as_str().unwrap_or("?");
    let tpairs = truth["pairs"].as_array().filter(|a| !a.is_empty()).ok_or(format!("{case}: no truth pairs"))?;
    let pairs = r["pairs"].as_array().filter(|a| !a.is_empty()).ok_or(format!("{case}: no pairs"))?;
    let n = tpairs.len() as u64;
    if r["pairs_total"].as_u64() != Some(n) || r["pairs_listed"].as_u64() != Some(n) || pairs.len() as u64 != n {
        return Err(format!("{case}: {} pairs listed, total {}, listed {}; truth {n}", pairs.len(), r["pairs_total"], r["pairs_listed"]));
    }
    let mut by_pos = std::collections::BTreeMap::new();
    for p in pairs {
        let pos = p["pos"].as_u64().ok_or(format!("{case}: a pair without pos"))?;
        if by_pos.insert(pos, p).is_some() {
            return Err(format!("{case}@{pos}: repeated"));
        }
        if p["next"].as_u64() != Some(pos + 1) {
            return Err(format!("{case}@{pos}: next {}", p["next"]));
        }
    }
    let regions: Vec<(&str, &str, &str)> =
        truth["regions"].as_array().unwrap().iter().map(|x| (x["id"].as_str().unwrap(), x["object"].as_str().unwrap(), x["role"].as_str().unwrap())).collect();
    let reference = regions.iter().find(|x| x.2 == "reference").map(|x| x.0);
    let (w, h) = (f(&truth["size"][0]), f(&truth["size"][1]));
    let centre = [w / 2.0, h / 2.0];
    let mut sc = Scores::default();
    for tp in tpairs {
        let pos = tp["pos"].as_u64().unwrap();
        let p = by_pos.get(&pos).ok_or(format!("{case}@{pos}: missing"))?;
        let label = format!("{case}@{pos}");
        let gt = &tp["global"];
        let ge = &p["global"];
        let gexp = tp["expect"]["global"].as_str().unwrap();
        let gstatus = ge["status"].as_str().filter(|s| ["measured", "ambiguous", "unknown"].contains(s)).ok_or(format!("{label}: no global row"))?;
        let measured = gstatus == "measured";
        let (mut dok, mut sok) = (true, None);
        if measured && !gt.is_null() {
            let te = v2(&ge["translation_px"]);
            let se = ge["scale"].as_f64();
            let s_used = se.unwrap_or(1.0);
            let mut epe = 0.0;
            for i in 0..5 {
                for j in 0..5 {
                    let q = [w * i as f64 / 4.0, h * j as f64 / 4.0];
                    let d = disp(gt, q);
                    epe += norm([(s_used - 1.0) * q[0] + te[0] - d[0], (s_used - 1.0) * q[1] + te[1] - d[1]]) / 25.0;
                }
            }
            let dt = disp(gt, centre);
            let de = [(s_used - 1.0) * centre[0] + te[0], (s_used - 1.0) * centre[1] + te[1]];
            dok = epe <= 0.25 + 0.02 * norm(dt) && !(norm(dt) >= 2.0 && angle(de, dt) > 5.0);
            match (se, tscale(gt)) {
                (None, _) => sc.global.scale_unknown += 1,
                (Some(se), Some(st)) => {
                    sc.global.scale_scored += 1;
                    sok = Some((se - st).abs() <= 0.002);
                }
                _ => {}
            }
            if tscale(gt) == Some(1.0) && norm(v2(&gt["t"])) < 0.01 && (norm(de) > 0.5 || se.is_some_and(|s| (s - 1.0).abs() > 0.002)) {
                sc.global.false_motion.push(label.clone());
            }
        }
        sc.global.add(format!("{label} global"), gexp, measured, dok, sok);

        let rows = p["regions"].as_array().ok_or(format!("{label}: no region rows"))?;
        let mut by_id = std::collections::BTreeMap::new();
        for row in rows {
            if by_id.insert(row["id"].as_str().unwrap_or(""), row).is_some() {
                return Err(format!("{label}: region {} repeated", row["id"]));
            }
        }
        if by_id.len() != regions.len() || regions.iter().any(|x| !by_id.contains_key(x.0)) {
            return Err(format!("{label}: region rows {:?}", by_id.keys().collect::<Vec<_>>()));
        }
        let mut centres = std::collections::BTreeMap::new();
        for &(rid, obj, _) in &regions {
            let row = by_id[rid];
            let rexp = tp["expect"][rid].as_str().unwrap();
            let status = row["status"].as_str().filter(|s| ["measured", "ambiguous", "unknown"].contains(s)).ok_or(format!("{label} {rid}: no status"))?;
            let measured = status == "measured";
            let ot = tp["objects"].get(obj);
            let (mut dok, mut sok) = (true, None);
            let mut c = None;
            if measured {
                let b = row["box"].as_array().ok_or(format!("{label} {rid}: no box"))?;
                c = Some([f(&b[0]) + f(&b[2]) / 2.0, f(&b[1]) + f(&b[3]) / 2.0]);
                centres.insert(rid, c.unwrap());
            }
            if let (true, Some(ot), Some(c)) = (measured, ot, c) {
                if row["displacement_px"].is_null() {
                    return Err(format!("{label} {rid}: measured without a displacement"));
                }
                let dt = disp(ot, c);
                let de = v2(&row["displacement_px"]);
                dok = norm([de[0] - dt[0], de[1] - dt[1]]) <= 0.5 + 0.05 * norm(dt) && !(norm(dt) >= 2.0 && angle(de, dt) > 10.0);
                let se = row["scale"].as_f64();
                match (se, tscale(ot)) {
                    (None, _) => sc.regions.scale_unknown += 1,
                    (Some(se), Some(st)) => {
                        sc.regions.scale_scored += 1;
                        sok = Some((se - st).abs() <= 0.01);
                    }
                    _ => {}
                }
                if tscale(ot) == Some(1.0) && norm(v2(&ot["t"])) < 0.01 && (norm(de) > 0.5 || se.is_some_and(|s| (s - 1.0).abs() > 0.005)) {
                    sc.regions.false_motion.push(format!("{label} {rid}"));
                }
                let vt = f(&truth["frames"][pos as usize]["objects"][obj]["visible"]);
                let seen = if row["appearance_match"].is_null() { &row["visible_fraction"] } else { &row["appearance_match"] };
                if (f(seen) - vt).abs() > 0.25 {
                    sc.regions.visibility_failures.push(format!("{label} {rid}"));
                }
            }
            sc.regions.add(format!("{label} {rid}"), rexp, measured, dok, sok);
            // Residual: one per region and pair.
            let res = &row["residual"];
            let rmeas = match res["status"].as_str() {
                Some("measured") => true,
                Some("unknown") => false,
                _ => return Err(format!("{label} {rid}: no residual row")),
            };
            let xexp = if gt.is_null() || ot.is_none() || gexp == "abstain" || rexp == "abstain" {
                "abstain"
            } else if gexp == "measurable" && rexp == "measurable" {
                "measurable"
            } else {
                "either"
            };
            let mut xok = true;
            if rmeas {
                let c = c.ok_or(format!("{label} {rid}: a residual for a region that is not measured"))?;
                if let Some(ot) = ot.filter(|_| !gt.is_null()) {
                    let (a, b) = (disp(ot, c), disp(gt, c));
                    let rt = [a[0] - b[0], a[1] - b[1]];
                    let rd = v2(&res["displacement_px"]);
                    xok = norm([rd[0] - rt[0], rd[1] - rt[1]]) <= 0.6 + 0.05 * norm(rt);
                }
            }
            sc.residual.add(format!("{label} {rid} residual"), xexp, rmeas, xok, None);
        }
        // Differential: one per target and pair when there is a reference.
        let diffs = p["differential"].as_array().cloned().unwrap_or_default();
        match reference {
            None if !diffs.is_empty() => return Err(format!("{label}: differential rows without a reference")),
            None => {}
            Some(rf) => {
                let targets: Vec<&str> = regions.iter().filter(|x| x.2 == "target").map(|x| x.0).collect();
                if diffs.len() != targets.len() || targets.iter().any(|t| diffs.iter().filter(|d| d["target"] == *t).count() != 1) {
                    return Err(format!("{label}: differential rows do not match the targets"));
                }
                let obj = |id: &str| regions.iter().find(|x| x.0 == id).unwrap().1;
                for t in targets {
                    let d = diffs.iter().find(|d| d["target"] == t).unwrap();
                    let (ea, er) = (tp["expect"][t].as_str().unwrap(), tp["expect"][rf].as_str().unwrap());
                    let (oa, orf) = (tp["objects"].get(obj(t)), tp["objects"].get(obj(rf)));
                    let xexp = if ea == "abstain" || er == "abstain" || oa.is_none() || orf.is_none() {
                        "abstain"
                    } else if ea == "measurable" && er == "measurable" {
                        "measurable"
                    } else {
                        "either"
                    };
                    let shown = d["status"] == "shown";
                    let (mut dok, mut sok) = (true, None);
                    if let (true, Some(oa), Some(orf)) = (shown, oa, orf) {
                        let (ca, cr) = (
                            *centres.get(t).ok_or(format!("{label} {t}: shown for a target not measured"))?,
                            *centres.get(rf).ok_or(format!("{label} {t}: shown for a reference not measured"))?,
                        );
                        if d["displacement_px"].is_null() && d["scale_ratio"].is_null() {
                            return Err(format!("{label} {t}: shown with neither quantity"));
                        }
                        if !d["displacement_px"].is_null() {
                            let (a, b) = (disp(oa, ca), disp(orf, cr));
                            let want = [a[0] - b[0], a[1] - b[1]];
                            let dd = v2(&d["displacement_px"]);
                            dok = norm([dd[0] - want[0], dd[1] - want[1]]) <= 0.75 + 0.05 * norm(want);
                        }
                        match (d["scale_ratio"].as_f64(), tscale(oa), tscale(orf)) {
                            (None, ..) => sc.differential.scale_unknown += 1,
                            (Some(sr), Some(sa), Some(sb)) => sok = Some((sr - sa / sb).abs() <= 0.015),
                            _ => {}
                        }
                    }
                    sc.differential.add(format!("{label} {t} differential"), xexp, shown, dok, sok);
                }
            }
        }
    }
    Ok(sc)
}

/// Every small scene with the default tracker, scored on the truth: no displacement or scale
/// outside the tolerances fixed in bench/motion/rm03/README.md, no estimate where abstention was
/// required, no false motion on a still control, no visibility error over 0.25, for the global
/// motion, the regions, the residuals and the differentials.
#[test]
fn default_tracker_meets_the_tolerances_on_every_scene() {
    let (_, index) = set();
    let mut lines = vec![];
    let mut fails = vec![];
    for c in index["cases"].as_array().unwrap() {
        let name = c["case"].as_str().unwrap();
        let (r, truth) = run_case(name, &[]);
        assert_eq!(r["method"]["chosen_by"], "default");
        let sc = score(&r, &truth).unwrap_or_else(|e| panic!("{e}"));
        lines.push(format!(
            "{name}: global ok {}/{} | regions ok {}/{} abst {} scale unknown {} | residual ok {}/{} | differential ok {}/{}",
            sc.global.correct,
            sc.global.scored,
            sc.regions.correct,
            sc.regions.scored,
            sc.regions.abstained,
            sc.regions.scale_unknown,
            sc.residual.correct,
            sc.residual.scored,
            sc.differential.correct,
            sc.differential.scored
        ));
        for (what, k) in [("global", &sc.global), ("regions", &sc.regions), ("residual", &sc.residual), ("differential", &sc.differential)] {
            if k.failures() > 0 || !k.false_motion.is_empty() || !k.visibility_failures.is_empty() {
                fails.push(format!("{name} {what}: {k:?}"));
            }
        }
    }
    eprintln!("{}", lines.join("\n"));
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

/// The scoring itself: a report that drops, repeats, adds or cuts rows is refused, so a missing
/// row can never improve a score; an honest abstention keeps the denominators.
#[test]
fn scoring_refuses_incomplete_reports() {
    let (r, truth) = run_case("distinct-reference", &[]);
    let base = score(&r, &truth).unwrap();
    let mutate = |f: &dyn Fn(&mut Value)| {
        let mut x = r.clone();
        f(&mut x);
        score(&x, &truth)
    };
    let pairs = |x: &mut Value| x["pairs"].as_array_mut().unwrap().len();
    let cases: Vec<(&str, Box<dyn Fn(&mut Value)>)> = vec![
        ("pair 20 deleted", Box::new(|x: &mut Value| drop(x["pairs"].as_array_mut().unwrap().remove(20)))),
        (
            "pair 20 deleted, totals adjusted",
            Box::new(|x: &mut Value| {
                x["pairs"].as_array_mut().unwrap().remove(20);
                let n = pairs(x);
                x["pairs_total"] = json!(n);
                x["pairs_listed"] = json!(n);
            }),
        ),
        ("region row of pair 20 deleted", Box::new(|x: &mut Value| drop(x["pairs"][20]["regions"].as_array_mut().unwrap().remove(0)))),
        ("first 5 pairs only", Box::new(|x: &mut Value| x["pairs"].as_array_mut().unwrap().truncate(5))),
        ("pair repeated", Box::new(|x: &mut Value| x["pairs"][3] = x["pairs"][2].clone())),
        (
            "unexpected region",
            Box::new(|x: &mut Value| {
                let mut extra = x["pairs"][4]["regions"][0].clone();
                extra["id"] = json!("zz");
                x["pairs"][4]["regions"].as_array_mut().unwrap().push(extra);
            }),
        ),
        ("residual missing", Box::new(|x: &mut Value| drop(x["pairs"][6]["regions"][0].as_object_mut().unwrap().remove("residual")))),
        ("differential missing", Box::new(|x: &mut Value| drop(x["pairs"][7].as_object_mut().unwrap().remove("differential")))),
        ("empty", Box::new(|x: &mut Value| x["pairs"] = json!([]))),
    ];
    for (name, m) in &cases {
        assert!(mutate(m.as_ref()).is_err(), "{name} was accepted");
    }
    // An honest abstention: the same denominators, one more abstention.
    let a = mutate(&|x: &mut Value| {
        let row = &mut x["pairs"][20]["regions"][0];
        row["status"] = json!("unknown");
        row["residual"] = json!({"status": "unknown", "why": ["region unknown"]});
        x["pairs"][20]["differential"][0] = json!({"target": "r1", "reference": "r2", "status": "not_justified", "why": ["target not measured"]});
    })
    .unwrap();
    assert_eq!((a.regions.scored, a.residual.scored, a.differential.scored), (base.regions.scored, base.residual.scored, base.differential.scored));
    assert_eq!(
        (a.regions.abstained, a.residual.abstained, a.differential.abstained),
        (base.regions.abstained + 1, base.residual.abstained + 1, base.differential.abstained + 1)
    );
    // A wrong displacement fails; an unknown scale does not pass.
    let w = mutate(&|x: &mut Value| x["pairs"][20]["regions"][0]["displacement_px"] = json!([9.0, 9.0])).unwrap();
    assert_eq!(w.regions.displacement_failures.len(), 1);
    let u = mutate(&|x: &mut Value| x["pairs"][20]["regions"][0]["scale"] = Value::Null).unwrap();
    assert_eq!(u.regions.scale_unknown, base.regions.scale_unknown + 1);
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
    // (Pairs with an unknown scale are left out; most pairs must have one.)
    let scale = |r: &Value| {
        let known: Vec<f64> = pairs(r).iter().filter(|p| p["regions"][0]["status"] == "measured").filter_map(|p| p["regions"][0]["scale"].as_f64()).collect();
        assert!(known.len() >= 30, "{} pairs with a scale", known.len());
        known.iter().product::<f64>()
    };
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

/// Every expanded scene (seed 3, without the 1080p one) with both trackers, scored on the truth:
/// no estimate where abstention was required, and the displacement tolerances of
/// bench/motion/rm03/README.md wherever an estimate is made; for the default tracker also the
/// scale tolerances and no false motion on a still control. Scenes beyond a tracker's reach may
/// abstain; they must not be wrong.
#[test]
fn expanded_scenes_are_measured_or_abstain_honestly() {
    let (_, index) = set3();
    let mut fails = vec![];
    for method in ["flow", "block"] {
        for c in index["cases"].as_array().unwrap() {
            let name = c["case"].as_str().unwrap();
            let (r, truth) = run3(name, &["--method", method]);
            let sc = score(&r, &truth).unwrap_or_else(|e| panic!("{e}"));
            for (what, k) in [("global", &sc.global), ("regions", &sc.regions), ("residual", &sc.residual), ("differential", &sc.differential)] {
                // Block matching's region scale is biased by its parabolic sub-pixel step on
                // boxes of 24 to 32 px (bench/motion/rm03/README.md): its scale failures, and
                // still regions reading a scale off by more than 0.005, are reported, not hidden.
                let scale_only = method == "block" && what == "regions";
                let bad = !k.displacement_failures.is_empty()
                    || !k.measured_when_abstain.is_empty()
                    || (!scale_only && (!k.scale_failures.is_empty() || !k.false_motion.is_empty()));
                if bad {
                    fails.push(format!("{method} {name} {what}: {k:?}"));
                } else if scale_only && (!k.scale_failures.is_empty() || !k.false_motion.is_empty()) {
                    eprintln!("block {name}: region scale failures {:?}, still regions with a scale over 0.005 {:?}", k.scale_failures, k.false_motion);
                }
            }
        }
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

/// The default tracker measures the resolvable fast cases (objects of 32 and 48 px at 6 to 12 px
/// per pair, pans of 16 to 32 px per pair, a 233 ms interval) on every pair.
#[test]
fn default_tracker_reaches_fast_motion() {
    for name in [
        "x-reg32-v6",
        "x-reg32-v9",
        "x-reg32-v12",
        "x-reg48-v12",
        "x-reg32-v12-broad",
        "x-portrait-reg32-v9",
        "x-pan16",
        "x-pan24",
        "x-pan32",
        "x-pan32-broad",
        "x-vfr-gap",
        "x-scroll-fast",
    ] {
        let (r, truth) = run3(name, &[]);
        let sc = score(&r, &truth).unwrap();
        assert_eq!((sc.global.abstained, sc.regions.abstained, sc.global.failures(), sc.regions.failures()), (0, 0, 0, 0), "{name}: {sc:?}");
    }
}

/// B2: a scale without evidence is unknown everywhere, never a measured 1.0.
#[test]
fn unsupported_scale_is_unknown_throughout() {
    for method in ["flow", "block"] {
        // A 12x12 world card under a 2 % per frame zoom.
        let (r, _) = run3("x-zoom-tiny", &["--method", method]);
        let ps = r["pairs"].as_array().unwrap();
        let mut measured = 0;
        for p in ps {
            let x = &p["regions"][0];
            assert!(f(&p["global"]["scale"]) > 1.015, "{method}: {}", p["global"]);
            if x["status"] == "measured" {
                measured += 1;
                assert_eq!((x["scale"].is_null(), x["scale_status"].as_str()), (true, Some("unconstrained")), "{method}: {x}");
                assert!(x["scale_why"].is_string());
                assert!(x["residual"]["scale_ratio"].is_null() && x["residual"]["scale_ratio_why"].is_string(), "{method}: {x}");
                // The box follows the global scale as an explicit prior.
                assert!(p["pos"] == 0 || x["box_scale"] == "global_prior", "{method}: {x}");
            }
        }
        assert!(measured >= 15, "{method}: {measured}");
        let seg = &r["summary"]["regions"]["r1"]["segments"][0];
        assert!(seg["scale"].is_null() && seg["scale_pairs"] == 0, "{method}: {seg}");
        // The box grew with the zoom (prior), as the card did (1.02^19 = 1.46).
        let last = &ps.last().unwrap()["regions"][0]["box"];
        assert!(f(&last[2]) > 15.0, "{method}: {last}");
        // A small target and a small reference under the zoom: no scale ratio, and no
        // displacement either (the picture zooms), so nothing is shown.
        let (r, _) = run3("x-zoom-tiny-ref", &["--method", method]);
        for p in r["pairs"].as_array().unwrap() {
            let d = &p["differential"][0];
            assert!(d["status"] != "shown", "{method}: {d}");
        }
        let text =
            String::from_utf8_lossy(&run(&["motion", "regions", s(&set3().0.join("x-zoom-tiny")), "--target", "r1", "--method", method]).stdout).to_string();
        assert!(text.contains("scale unknown") && !text.contains("scale 1 "), "{text}");
    }
    // A genuine local scale: a 40 px button growing 3 % per pair, with an uncertainty.
    let (r, _) = run3("x-local-scale", &[]);
    for p in r["pairs"].as_array().unwrap() {
        let x = &p["regions"][0];
        assert_eq!(x["scale_status"], "fitted", "{x}");
        assert!((f(&x["scale"]) - 1.03).abs() < 0.005, "{x}");
        assert!(f(&x["residual"]["scale_ratio"]) > 1.02, "{x}");
    }
    let seg = &r["summary"]["regions"]["r1"]["segments"][0];
    assert!((f(&seg["scale"]) - 1.03f64.powi(10)).abs() < 0.03 && f(&seg["scale_se"]) > 0.0, "{seg}");
    // A still 32 px card: evidence of a unit scale, not a lack of it.
    let (r, _) = run3("x-still", &[]);
    for p in r["pairs"].as_array().unwrap() {
        assert_eq!(p["regions"][0]["scale_status"], "unit_supported", "{}", p["regions"][0]);
        assert_eq!(p["regions"][0]["scale"], 1.0);
    }
}

/// M2/M3: a panel easing to rest is never a measured zoom; mixed, turning and unstable regions
/// are not measured as if they were whole; still and fading pictures show no motion.
#[test]
fn layers_and_mixed_regions_are_not_measurements() {
    for method in ["flow", "block"] {
        let (r, _) = run3("x-panel-rest", &["--method", method]);
        for p in r["pairs"].as_array().unwrap() {
            let g = &p["global"];
            if g["status"] == "measured" {
                assert!(g["scale"].as_f64().is_none_or(|s| (s - 1.0).abs() <= 0.002) && f(&g["at_centre"]["magnitude_px"]) < 0.1, "{method}: {p}");
            }
            let x = &p["regions"][0];
            if x["residual"]["status"] == "measured" {
                assert!(f(&x["residual"]["magnitude_px"]) < 0.1, "{method}: {x}");
            }
        }
        assert_ne!(r["pairs"][29]["global"]["status"], "measured", "{method}: {}", r["pairs"][29]["global"]);
        // A box holding a moving card and still background: never measured.
        let (r, _) = run3("x-mixed-box", &["--method", method]);
        assert!(r["pairs"].as_array().unwrap().iter().all(|p| p["regions"][0]["status"] != "measured"), "{method}");
        // An 8 degree turn per pair: never measured.
        let (r, _) = run3("x-rotate8", &["--method", method]);
        assert!(r["pairs"].as_array().unwrap().iter().all(|p| p["regions"][0]["status"] != "measured"), "{method}");
        // An unstable reference: never shown.
        let (r, _) = run3("x-unstable-ref", &["--method", method]);
        assert!(r["pairs"].as_array().unwrap().iter().all(|p| p["differential"][0]["status"] != "shown"), "{method}");
        // Still, flickering and fading pictures: no motion, brightness apart.
        for name in ["x-still", "x-flicker-h264", "x-fade"] {
            let (r, _) = run3(name, &["--method", method]);
            for p in r["pairs"].as_array().unwrap() {
                assert_eq!(p["global"]["status"], "measured", "{method} {name}");
                assert!(f(&p["global"]["at_centre"]["magnitude_px"]) < 0.1, "{method} {name}: {}", p["global"]);
            }
        }
    }
    // A genuine small zoom (0.3 % per pair) stays a measured zoom.
    let (r, _) = run3("x-small-zoom", &[]);
    for p in r["pairs"].as_array().unwrap() {
        assert_eq!(p["global"]["status"], "measured", "{}", p["global"]);
        assert!((f(&p["global"]["scale"]) - 1.003).abs() < 0.0005, "{}", p["global"]);
    }
    // The report says what confidence and appearance are.
    let (r, _) = run3("x-still", &[]);
    assert!(r["conventions"]["confidence"].as_str().unwrap().contains("not accuracy"));
    assert!(r["conventions"]["appearance_match"].as_str().unwrap().contains("not a measured visible area"));
}

fn hash_tree(root: &Path) -> Vec<(String, String)> {
    use sha2::Digest;
    let mut out = vec![];
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let m = std::fs::symlink_metadata(&p).unwrap();
            let rel = p.strip_prefix(root).unwrap().display().to_string();
            if m.file_type().is_symlink() {
                out.push((rel, format!("link {}", std::fs::read_link(&p).unwrap().display())));
            } else if m.is_dir() {
                out.push((rel, "dir".into()));
                stack.push(p);
            } else {
                out.push((rel, format!("{:x}", sha2::Sha256::digest(std::fs::read(&p).unwrap()))));
            }
        }
    }
    out.sort();
    out
}

/// `gen --scenario motion-rm03` never overwrites or mixes with existing data, and never leaves
/// an incomplete set where a set is expected.
#[test]
fn gen_refuses_to_replace_and_never_leaves_a_partial_set() {
    let dir = tmp("motion_regions", "gen");
    let gen = |out: &Path, env: Option<(&str, &str)>| {
        let mut c = std::process::Command::new(BIN);
        c.args(["gen", "--scenario", "motion-rm03", "--seed", "1", "--out", s(out)]);
        if let Some((k, v)) = env {
            c.env(k, v);
        }
        c.output().unwrap()
    };
    // Disposable placeholders where a set would go: refused, untouched.
    let placeholder = dir.join("placeholder");
    std::fs::create_dir_all(placeholder.join("pan")).unwrap();
    std::fs::create_dir_all(placeholder.join("labels")).unwrap();
    for (p, t) in [("pan/session.json", "keep me"), ("labels/index.json", "{}"), ("labels/pan.json", "[]"), ("notes.txt", "mine")] {
        std::fs::write(placeholder.join(p), t).unwrap();
    }
    let before = hash_tree(&placeholder);
    let o = gen(&placeholder, None);
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("not empty"));
    assert_eq!(hash_tree(&placeholder), before);
    // A file and a symbolic link: refused, untouched.
    let file = dir.join("file");
    std::fs::write(&file, "data").unwrap();
    assert_eq!(gen(&file, None).status.code(), Some(2));
    assert_eq!(std::fs::read(&file).unwrap(), b"data");
    #[cfg(unix)]
    {
        let link = dir.join("link");
        std::os::unix::fs::symlink(&placeholder, &link).unwrap();
        assert_eq!(gen(&link, None).status.code(), Some(2));
        assert_eq!(hash_tree(&placeholder), before);
        let empty = dir.join("empty-target");
        std::fs::create_dir(&empty).unwrap();
        let link2 = dir.join("link-to-empty");
        std::os::unix::fs::symlink(&empty, &link2).unwrap();
        assert_eq!(gen(&link2, None).status.code(), Some(2));
        assert!(std::fs::read_dir(&empty).unwrap().next().is_none());
    }
    // An injected failure: nothing at --out, no staging left beside it.
    let fresh = dir.join("fresh");
    let o = gen(&fresh, Some(("RETINA_RM03_GEN_FAIL_AFTER", "2")));
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!fresh.exists());
    let empty_out = dir.join("empty-out");
    std::fs::create_dir(&empty_out).unwrap();
    assert_eq!(gen(&empty_out, Some(("RETINA_RM03_GEN_FAIL_AFTER", "0"))).status.code(), Some(1));
    assert!(empty_out.is_dir() && std::fs::read_dir(&empty_out).unwrap().next().is_none());
    let names = || -> Vec<String> { std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect() };
    assert!(!names().iter().any(|n| n.contains("retina-gen")), "{:?}", names());
    // A new directory and an empty one: written; a rerun over a set is refused and changes
    // nothing.
    let o = gen(&fresh, None);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(fresh.join("labels/index.json").is_file() && fresh.join("pan/session.json").is_file());
    let set = hash_tree(&fresh);
    assert_eq!(gen(&fresh, None).status.code(), Some(2));
    assert_eq!(hash_tree(&fresh), set);
    assert!(gen(&empty_out, None).status.success());
    // The same set either way.
    assert_eq!(hash_tree(&empty_out), set);
    assert!(!names().iter().any(|n| n.contains("retina-gen")), "{:?}", names());
}
