//! The RM-03 scorer in Rust: the same rows, quantities, outcomes and denominators as
//! scripts/rm03_score.py (whose docstring and bench/motion/rm03/README.md, "Scoring", define
//! them). The `motion_regions` tests check that both give the same counts on shared controls
//! and on real reports.
use serde_json::{json, Value};
use std::collections::BTreeMap;

// Tolerances of bench/motion/rm03/README.md.
pub const G_EPE: f64 = 0.25;
pub const G_EPE_REL: f64 = 0.02;
pub const G_SCALE: f64 = 0.002;
pub const G_DIR: f64 = 5.0;
pub const DIR_MIN: f64 = 2.0;
pub const R_EPE: f64 = 0.5;
pub const R_EPE_REL: f64 = 0.05;
pub const R_SCALE: f64 = 0.01;
pub const R_DIR: f64 = 10.0;
pub const RES_EPE: f64 = 0.6;
pub const RES_REL: f64 = 0.05;
pub const D_EPE: f64 = 0.75;
pub const D_REL: f64 = 0.05;
pub const D_SCALE: f64 = 0.015;
pub const VIS_TOL: f64 = 0.25;
pub const STILL_D: f64 = 0.5;
pub const STILL_S_REGION: f64 = 0.005;
pub const STILL_S_GLOBAL: f64 = 0.002;
pub const RES_SCALE: f64 = R_SCALE + G_SCALE;
pub const SCALE_MIN_PX: f64 = 24.0;
pub const SCALE_MIN_VISIBLE: f64 = 0.6;
pub const ZOOM_FREE: f64 = 0.002;
pub const DEFAULT_MAX_SIDE: f64 = 1920.0;

fn quantity_names(kind: &str) -> [&'static str; 2] {
    match kind {
        "global" | "regions" => ["displacement", "scale"],
        _ => ["displacement", "scale_ratio"],
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Correct,
    Wrong,
    Unknown,
    Inapplicable,
}

/// The state of one quantity of a measured row: `ok` is whether a given value is within
/// tolerance, or None when the truth cannot judge it.
fn state(applicable: bool, given: bool, ok: Option<bool>) -> State {
    match (given, ok) {
        (false, _) if applicable => State::Unknown,
        (false, _) | (true, None) => State::Inapplicable,
        (true, Some(true)) => State::Correct,
        (true, Some(false)) => State::Wrong,
    }
}

#[derive(Default, Debug, Clone)]
pub struct Quantity {
    pub correct: u32,
    pub wrong: u32,
    pub unknown: u32,
    pub inapplicable: u32,
    pub applicable_measurable: u32,
    pub correct_measurable: u32,
}

/// Outcomes of one kind of row, with labels for the failures.
#[derive(Default, Debug)]
pub struct Score {
    pub kind: &'static str,
    pub scored: u32,
    pub correct: u32,
    pub inaccurate: u32,
    pub measurable: u32,
    pub correct_measurable: u32,
    pub abstained: u32,
    pub correct_abstention: u32,
    pub either_abstained: u32,
    /// Rows with a wrong displacement; rows with a wrong scale (or scale ratio).
    pub displacement_failures: Vec<String>,
    pub scale_failures: Vec<String>,
    /// Rows measured with an applicable quantity left unknown.
    pub incomplete: Vec<String>,
    pub measured_when_abstain: Vec<String>,
    pub visibility_failures: Vec<String>,
    pub false_motion: Vec<String>,
    pub q: [Quantity; 2],
    /// |scale error| of every scale (or ratio) the truth could judge, with its row.
    pub scale_errors: Vec<(String, f64)>,
}

impl Score {
    fn new(kind: &'static str) -> Score {
        Score { kind, ..Default::default() }
    }
    pub fn scale_unknown(&self) -> u32 {
        self.q[1].unknown
    }
    fn add(&mut self, label: String, expect: &str, measured: bool, q: [(bool, State); 2]) -> Result<(), String> {
        if !["measurable", "either", "abstain"].contains(&expect) {
            return Err(format!("{label}: expectation {expect}"));
        }
        self.scored += 1;
        if expect == "measurable" {
            self.measurable += 1;
            for (k, (app, _)) in q.iter().enumerate() {
                self.q[k].applicable_measurable += *app as u32;
            }
        }
        match (measured, expect) {
            (false, "measurable") => self.abstained += 1,
            (false, "abstain") => self.correct_abstention += 1,
            (false, _) => self.either_abstained += 1,
            (true, "abstain") => self.measured_when_abstain.push(label),
            (true, _) => {
                for (k, (app, st)) in q.iter().enumerate() {
                    let x = &mut self.q[k];
                    match st {
                        State::Correct => x.correct += 1,
                        State::Wrong => x.wrong += 1,
                        State::Unknown => x.unknown += 1,
                        State::Inapplicable => x.inapplicable += 1,
                    }
                    if expect == "measurable" && *app && *st == State::Correct {
                        x.correct_measurable += 1;
                    }
                }
                if q[0].1 == State::Wrong {
                    self.displacement_failures.push(label.clone());
                }
                if q[1].1 == State::Wrong {
                    self.scale_failures.push(label.clone());
                }
                if q.iter().any(|x| x.1 == State::Wrong) {
                    self.inaccurate += 1;
                } else if q.iter().any(|x| x.1 == State::Unknown) {
                    self.incomplete.push(label);
                } else {
                    self.correct += 1;
                    self.correct_measurable += (expect == "measurable") as u32;
                }
            }
        }
        Ok(())
    }
    /// Inaccurate + incomplete + measured where abstention was required.
    pub fn failures(&self) -> usize {
        self.inaccurate as usize + self.incomplete.len() + self.measured_when_abstain.len()
    }
    pub fn outcomes(&self) -> BTreeMap<&'static str, u32> {
        BTreeMap::from([
            ("correct", self.correct),
            ("inaccurate", self.inaccurate),
            ("incomplete", self.incomplete.len() as u32),
            ("measured_when_abstain", self.measured_when_abstain.len() as u32),
            ("abstained", self.abstained),
            ("correct_abstention", self.correct_abstention),
            ("either_abstained", self.either_abstained),
        ])
    }
    /// The same shape as `summary_of` in scripts/rm03_score.py, for one kind.
    pub fn summary(&self) -> Value {
        let names = quantity_names(self.kind);
        let mut qs = serde_json::Map::new();
        for (k, n) in names.iter().enumerate() {
            let x = &self.q[k];
            qs.insert(
                n.to_string(),
                json!({"correct": x.correct, "wrong": x.wrong, "unknown": x.unknown, "inapplicable": x.inapplicable, "applicable_measurable": x.applicable_measurable}),
            );
        }
        json!({"outcomes": self.outcomes(), "measurable": self.measurable, "correct_measurable": self.correct_measurable, "quantities": qs})
    }
}

/// The four kinds scored for one report.
#[derive(Debug)]
pub struct Scores {
    pub global: Score,
    pub regions: Score,
    pub residual: Score,
    pub differential: Score,
}

impl Scores {
    pub fn kinds(&self) -> [(&'static str, &Score); 4] {
        [("global", &self.global), ("regions", &self.regions), ("residual", &self.residual), ("differential", &self.differential)]
    }
    pub fn summary(&self) -> Value {
        Value::Object(self.kinds().iter().map(|(k, s)| (k.to_string(), s.summary())).collect())
    }
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}
fn v2(v: &Value) -> [f64; 2] {
    [f(&v[0]), f(&v[1])]
}
fn norm(v: [f64; 2]) -> f64 {
    v[0].hypot(v[1])
}
fn angle(a: [f64; 2], b: [f64; 2]) -> Option<f64> {
    if norm(a) < 1e-9 || norm(b) < 1e-9 {
        return None;
    }
    let d = (a[1].atan2(a[0]) - b[1].atan2(b[0])).to_degrees();
    Some(((d + 180.0).rem_euclid(360.0) - 180.0).abs())
}
/// Where a truth transform (`s`, `t`, optional 2x2 `a`) takes `c`.
fn apply(t: &Value, c: [f64; 2]) -> [f64; 2] {
    match t.get("a").filter(|a| !a.is_null()) {
        Some(a) => [f(&a[0][0]) * c[0] + f(&a[0][1]) * c[1] + f(&t["t"][0]), f(&a[1][0]) * c[0] + f(&a[1][1]) * c[1] + f(&t["t"][1])],
        None => [f(&t["s"]) * c[0] + f(&t["t"][0]), f(&t["s"]) * c[1] + f(&t["t"][1])],
    }
}
pub fn disp(t: &Value, c: [f64; 2]) -> [f64; 2] {
    let q = apply(t, c);
    [q[0] - c[0], q[1] - c[1]]
}
/// The truth's uniform scale, or None for a rotation or shear.
pub fn tscale(t: &Value) -> Option<f64> {
    match t.get("a").filter(|a| !a.is_null()) {
        Some(a) => ((f(&a[0][1])).abs() < 1e-9 && (f(&a[1][0])).abs() < 1e-9 && (f(&a[0][0]) - f(&a[1][1])).abs() < 1e-9).then(|| f(&a[0][0])),
        None => Some(f(&t["s"])),
    }
}
fn still(t: &Value) -> bool {
    tscale(t) == Some(1.0) && norm(v2(&t["t"])) < 0.01
}
fn num<'a>(row: &'a Value, key: &str, label: &str) -> Result<&'a Value, String> {
    let v = &row[key];
    if v.is_null() {
        return Err(format!("{label}: measured without `{key}`"));
    }
    Ok(v)
}

/// The --max-side of a case's command line, or the default.
pub fn max_side_of(cli: &[String]) -> f64 {
    cli.windows(2).find(|w| w[0] == "--max-side").and_then(|w| w[1].parse().ok()).unwrap_or(DEFAULT_MAX_SIDE)
}

/// Checks that the report covers exactly the truth's pairs, regions, residuals and differentials
/// (nothing missing, repeated, added or cut), then scores every truth row.
pub fn score(r: &Value, truth: &Value, max_side: f64) -> Result<Scores, String> {
    let case = truth["case"].as_str().unwrap_or("?");
    let tpairs = truth["pairs"].as_array().filter(|a| !a.is_empty()).ok_or(format!("{case}: no truth pairs"))?;
    let pairs = r["pairs"].as_array().filter(|a| !a.is_empty()).ok_or(format!("{case}: no pairs"))?;
    let n = tpairs.len() as u64;
    if r["pairs_total"].as_u64() != Some(n) || r["pairs_listed"].as_u64() != Some(n) || pairs.len() as u64 != n {
        return Err(format!("{case}: {} pairs listed, total {}, listed {}; truth {n}", pairs.len(), r["pairs_total"], r["pairs_listed"]));
    }
    let mut by_pos = BTreeMap::new();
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
    let wf = (max_side / w.max(h)).min(1.0);
    let centre = [w / 2.0, h / 2.0];
    let frames = &truth["frames"];
    let mut sc =
        Scores { global: Score::new("global"), regions: Score::new("regions"), residual: Score::new("residual"), differential: Score::new("differential") };
    for tp in tpairs {
        let pos = tp["pos"].as_u64().unwrap();
        let p = by_pos.get(&pos).ok_or(format!("{case}@{pos}: missing"))?;
        let label = format!("{case}@{pos}");
        let gt = tp["global"].clone();
        let gt = (!gt.is_null()).then_some(gt);
        let ge = &p["global"];
        let gexp = tp["expect"]["global"].as_str().unwrap();
        let gstatus = ge["status"].as_str().filter(|s| ["measured", "ambiguous", "unknown"].contains(s)).ok_or(format!("{label}: no global row"))?;
        let measured = gstatus == "measured";
        let g_scale_app = gt.as_ref().is_some_and(|g| tscale(g).is_some());
        let mut q = [(gt.is_some(), State::Inapplicable), (g_scale_app, State::Inapplicable)];
        if let (true, Some(gt)) = (measured, gt.as_ref()) {
            let te = v2(num(ge, "translation_px", &format!("{label} global"))?);
            let se = ge["scale"].as_f64();
            let s_used = se.unwrap_or(1.0);
            let mut epe = 0.0;
            for i in 0..5 {
                for j in 0..5 {
                    let x = [w * i as f64 / 4.0, h * j as f64 / 4.0];
                    let a = apply(gt, x);
                    epe += norm([x[0] * s_used + te[0] - a[0], x[1] * s_used + te[1] - a[1]]) / 25.0;
                }
            }
            let dt = disp(gt, centre);
            let de = [(s_used - 1.0) * centre[0] + te[0], (s_used - 1.0) * centre[1] + te[1]];
            let a = if norm(dt) >= 1.0 { angle(de, dt) } else { None };
            let dir_ok = !(norm(dt) >= DIR_MIN && a.is_some_and(|a| a > G_DIR));
            q[0] = (true, state(true, true, Some(epe <= G_EPE + G_EPE_REL * norm(dt) && dir_ok)));
            let mut sok = None;
            if let (Some(se), Some(st)) = (se, tscale(gt)) {
                sc.global.scale_errors.push((format!("{label} global"), (se - st).abs()));
                sok = Some((se - st).abs() <= G_SCALE);
            }
            q[1] = (g_scale_app, state(g_scale_app, se.is_some(), sok));
            if still(gt) && (norm(de) > STILL_D || se.is_some_and(|s| (s - 1.0).abs() > STILL_S_GLOBAL)) {
                sc.global.false_motion.push(label.clone());
            }
        }
        sc.global.add(format!("{label} global"), gexp, measured, q)?;

        let rows = p["regions"].as_array().ok_or(format!("{label}: no region rows"))?;
        let mut by_id = BTreeMap::new();
        for row in rows {
            if by_id.insert(row["id"].as_str().unwrap_or(""), row).is_some() {
                return Err(format!("{label}: region {} repeated", row["id"]));
            }
        }
        if by_id.len() != regions.len() || regions.iter().any(|x| !by_id.contains_key(x.0)) {
            return Err(format!("{label}: region rows {:?}", by_id.keys().collect::<Vec<_>>()));
        }
        let mut centres = BTreeMap::new();
        let mut scale_app = BTreeMap::new();
        for &(rid, obj, _) in &regions {
            let row = by_id[rid];
            let rexp = tp["expect"][rid].as_str().unwrap();
            let status = row["status"].as_str().filter(|s| ["measured", "ambiguous", "unknown"].contains(s)).ok_or(format!("{label} {rid}: no status"))?;
            let measured = status == "measured";
            let ot = tp["objects"].get(obj);
            let s_app = ot.is_some_and(|o| tscale(o).is_some() && o["visible_min"].as_f64().unwrap_or(1.0) >= SCALE_MIN_VISIBLE) && {
                let b = &frames[pos as usize]["objects"][obj]["box"];
                f(&b[2]).min(f(&b[3])) * wf >= SCALE_MIN_PX
            };
            scale_app.insert(rid, s_app);
            let mut q = [(ot.is_some(), State::Inapplicable), (s_app, State::Inapplicable)];
            let mut c = None;
            if measured {
                let b = num(row, "box", &format!("{label} {rid}"))?;
                c = Some([f(&b[0]) + f(&b[2]) / 2.0, f(&b[1]) + f(&b[3]) / 2.0]);
                centres.insert(rid, c.unwrap());
            }
            if let (Some(ot), Some(c)) = (ot, c) {
                let de = v2(num(row, "displacement_px", &format!("{label} {rid}"))?);
                let dt = disp(ot, c);
                let a = if norm(dt) >= 1.0 { angle(de, dt) } else { None };
                let dir_ok = !(norm(dt) >= DIR_MIN && a.is_some_and(|a| a > R_DIR));
                q[0] = (true, state(true, true, Some(norm([de[0] - dt[0], de[1] - dt[1]]) <= R_EPE + R_EPE_REL * norm(dt) && dir_ok)));
                let se = row["scale"].as_f64();
                let mut sok = None;
                if let (Some(se), Some(st)) = (se, tscale(ot)) {
                    sc.regions.scale_errors.push((format!("{label} {rid}"), (se - st).abs()));
                    sok = Some((se - st).abs() <= R_SCALE);
                }
                q[1] = (s_app, state(s_app, se.is_some(), sok));
                if still(ot) && (norm(de) > STILL_D || se.is_some_and(|s| (s - 1.0).abs() > STILL_S_REGION)) {
                    sc.regions.false_motion.push(format!("{label} {rid}"));
                }
                let vt = f(&frames[pos as usize]["objects"][obj]["visible"]);
                let seen = if row["appearance_match"].is_null() { &row["visible_fraction"] } else { &row["appearance_match"] };
                if let Some(ve) = seen.as_f64() {
                    if (ve - vt).abs() > VIS_TOL {
                        sc.regions.visibility_failures.push(format!("{label} {rid}"));
                    }
                }
            }
            sc.regions.add(format!("{label} {rid}"), rexp, measured, q)?;

            // Residual: one per region and pair.
            let res = &row["residual"];
            let rmeas = match res["status"].as_str() {
                Some("measured") => true,
                Some("unknown") => false,
                _ => return Err(format!("{label} {rid}: no residual row")),
            };
            let xexp = if gt.is_none() || ot.is_none() || gexp == "abstain" || rexp == "abstain" {
                "abstain"
            } else if gexp == "measurable" && rexp == "measurable" {
                "measurable"
            } else {
                "either"
            };
            let both = gt.is_some() && ot.is_some();
            let ratio_app = both && s_app && g_scale_app;
            let mut q = [(both, State::Inapplicable), (ratio_app, State::Inapplicable)];
            if rmeas && c.is_none() {
                return Err(format!("{label} {rid}: a residual for a region that is not measured"));
            }
            if let (true, Some(ot), Some(gt), Some(c)) = (rmeas, ot, gt.as_ref(), c) {
                let (a, b) = (disp(ot, c), disp(gt, c));
                let rt = [a[0] - b[0], a[1] - b[1]];
                let rd = v2(num(res, "displacement_px", &format!("{label} {rid} residual"))?);
                q[0] = (true, state(true, true, Some(norm([rd[0] - rt[0], rd[1] - rt[1]]) <= RES_EPE + RES_REL * norm(rt))));
                let sr = res["scale_ratio"].as_f64();
                let mut sok = None;
                if let (Some(sr), Some(sa), Some(sg)) = (sr, tscale(ot), tscale(gt)) {
                    sc.residual.scale_errors.push((format!("{label} {rid} residual"), (sr - sa / sg).abs()));
                    sok = Some((sr - sa / sg).abs() <= RES_SCALE);
                }
                q[1] = (ratio_app, state(ratio_app, sr.is_some(), sok));
            }
            sc.residual.add(format!("{label} {rid} residual"), xexp, rmeas, q)?;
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
                    let both = oa.is_some() && orf.is_some();
                    let zoom_free = both && {
                        let s: Vec<Option<f64>> = [oa, orf, gt.as_ref()].into_iter().flatten().map(tscale).collect();
                        s.iter().all(|x| x.is_some_and(|x| (x - 1.0).abs() <= ZOOM_FREE))
                    };
                    let ratio_app = both && scale_app[t] && scale_app[rf];
                    let mut q = [(zoom_free, State::Inapplicable), (ratio_app, State::Inapplicable)];
                    let shown = d["status"] == "shown";
                    if let (true, Some(oa), Some(orf)) = (shown, oa, orf) {
                        let (ca, cr) = (
                            *centres.get(t).ok_or(format!("{label} {t}: shown for a target not measured"))?,
                            *centres.get(rf).ok_or(format!("{label} {t}: shown for a reference not measured"))?,
                        );
                        if d["displacement_px"].is_null() && d["scale_ratio"].is_null() {
                            return Err(format!("{label} {t}: shown with neither quantity"));
                        }
                        let mut dok = None;
                        if !d["displacement_px"].is_null() {
                            let (a, b) = (disp(oa, ca), disp(orf, cr));
                            let want = [a[0] - b[0], a[1] - b[1]];
                            let dd = v2(&d["displacement_px"]);
                            dok = Some(norm([dd[0] - want[0], dd[1] - want[1]]) <= D_EPE + D_REL * norm(want));
                        }
                        q[0] = (zoom_free, state(zoom_free, !d["displacement_px"].is_null(), dok));
                        let sr = d["scale_ratio"].as_f64();
                        let mut sok = None;
                        if let (Some(sr), Some(sa), Some(sb)) = (sr, tscale(oa), tscale(orf)) {
                            sc.differential.scale_errors.push((format!("{label} {t} differential"), (sr - sa / sb).abs()));
                            sok = Some((sr - sa / sb).abs() <= D_SCALE);
                        }
                        q[1] = (ratio_app, state(ratio_app, sr.is_some(), sok));
                    }
                    sc.differential.add(format!("{label} {t} differential"), xexp, shown, q)?;
                }
            }
        }
    }
    if sc.kinds().iter().all(|k| k.1.scored == 0) {
        return Err(format!("{case}: nothing scored"));
    }
    Ok(sc)
}
