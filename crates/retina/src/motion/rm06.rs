//! Synthetic controls for RM-06 (`retina gen --scenario motion-rm06 --seed 1`): 18 small
//! recordings (`r01`..`r18`) of one card sliding over a still background, 17 before/after pairs
//! (`p01`..`p16`) over them, and, apart, the truth of what was drawn and what a comparison must
//! report. Nothing is recorded from a real application; the scenes are test controls.
//!
//! Every recording is an H.264 MP4 written by Retina's own encoder with a `motion/0.1` session and
//! a trace. The pairs are neutral (`pairs.json` names only the two recordings). What each pair
//! must give, the card's true boxes and the defects drawn live in `labels/`, which no session
//! references and no command reads. The labels derive from the scene parameters below, never from
//! the output of any detector.

use super::rm05::{texture, write, CardSpec, Case, Scene, TIMESCALE};
use crate::motion::r9;
use anyhow::Result;
use serde_json::{json, Value};
use std::path::Path;

pub const SCENARIO: &str = "motion-rm06";

/// Frames per second of the engine and of the nominal media rate.
const FPS: f64 = 30.0;

/// The card's centre x as a function of `u`, time in frame periods (1/30 s): 60 px, plus for each
/// segment `(start, len, dist)` a linear move of `dist` px from `start` over `len`, plus each
/// jump `(at, dx)` once `u >= at` (a permanent shift).
#[derive(Clone, Default)]
struct Curve {
    segs: Vec<(f64, f64, f64)>,
    jumps: Vec<(f64, f64)>,
}

impl Curve {
    fn slide(start: f64, len: f64, dist: f64) -> Curve {
        Curve { segs: vec![(start, len, dist)], jumps: vec![] }
    }
    fn jump(mut self, at: f64, dx: f64) -> Curve {
        self.jumps.push((at, dx));
        self
    }
    fn x(&self, u: f64) -> f64 {
        let mut x = 60.0;
        for &(s, l, d) in &self.segs {
            x += d * ((u - s) / l).clamp(0.0, 1.0);
        }
        for &(a, dx) in &self.jumps {
            if u >= a {
                x += dx;
            }
        }
        x
    }
}

/// How a recording's engine time relates to its media time.
#[derive(Clone)]
enum Mode {
    /// `fixed_offscreen`: engine frame `f` is at `f / 30` s; `engine_of[k]` is the engine frame
    /// shown in display slot `k` (frames the recorder dropped are skipped).
    Fixed { n_engine: usize, engine_of: Vec<usize> },
    /// `realtime_device`: engine seconds = media seconds + `offset_s`.
    Realtime { offset_s: f64 },
}

/// One animation run of the trace, in frame periods of engine time.
#[derive(Clone)]
struct RunSpec {
    start: f64,
    end: Option<f64>,
    id: Value,
    dur_s: f64,
}

#[derive(Clone)]
struct Spec {
    name: &'static str,
    what: &'static str,
    w: usize,
    h: usize,
    card: usize,
    ticks: Vec<i64>,
    path: Curve,
    mode: Mode,
    taps: Vec<f64>,
    runs: Vec<RunSpec>,
    /// The trace carries no animation run and no marker row at all (only object samples).
    bare_trace: bool,
}

fn steady(n: usize) -> Vec<i64> {
    (0..n).map(|k| k as i64 * 3000).collect()
}

fn fixed(n: usize) -> Mode {
    Mode::Fixed { n_engine: n, engine_of: (0..n).collect() }
}

fn run1(dur_frames: f64) -> RunSpec {
    RunSpec { start: 20.0, end: Some(20.0 + dur_frames), id: json!(1), dur_s: r9(dur_frames / FPS) }
}

/// The base recording: a 1 s slide from frame 20 over 90 frames of a 320x180 picture.
fn base(name: &'static str, what: &'static str) -> Spec {
    Spec {
        name,
        what,
        w: 320,
        h: 180,
        card: 40,
        ticks: steady(90),
        path: Curve::slide(20.0, 30.0, 90.0),
        mode: fixed(90),
        taps: vec![18.0],
        runs: vec![run1(30.0)],
        bare_trace: false,
    }
}

/// Three taps at frames 8, 38 and 68, each followed 2 frames later by a 15-frame run of
/// `card.slide` (run ids 1, 2, 3): right 45 px, left 45 px, right 45 px.
fn taps(name: &'static str, what: &'static str, jump_in: Option<(f64, f64)>) -> Spec {
    let mut s = base(name, what);
    s.ticks = steady(100);
    s.mode = fixed(100);
    s.path = Curve { segs: vec![(10.0, 15.0, 45.0), (40.0, 15.0, -45.0), (70.0, 15.0, 45.0)], jumps: vec![] };
    if let Some((at, dx)) = jump_in {
        s.path = s.path.jump(at, dx);
    }
    s.taps = vec![8.0, 38.0, 68.0];
    s.runs = [10.0, 40.0, 70.0].iter().enumerate().map(|(i, &a)| RunSpec { start: a, end: Some(a + 15.0), id: json!(i + 1), dur_s: 0.5 }).collect();
    s
}

/// The 18 recordings (`r18` and its pair `p17` were added after the independent review of the first 17). Names are neutral; `what` is for labels and documents only.
fn specs() -> Vec<Spec> {
    let mut v = vec![];
    v.push(base("r01", "smooth slide"));
    v.push(base("r02", "smooth slide, a second copy"));
    let mut s = base("r03", "slide with a 30 px jump at frame 35");
    s.path = s.path.jump(35.0, 30.0);
    v.push(s.clone());
    s.name = "r04";
    s.what = "slide with a 30 px jump at frame 35, a second copy";
    v.push(s);
    // A smaller viewport: 256x144, everything scaled by 0.8.
    let mut s = base("r05", "smooth slide in a 256x144 viewport");
    s.w = 256;
    s.h = 144;
    s.card = 32;
    s.path = Curve::slide(20.0, 30.0, 72.0);
    v.push(s);
    // The recorder dropped 4 frames before frame 35: the picture jumps ahead, the clock shows it.
    let mut s = base("r06", "smooth slide; the recorder dropped 4 frames before slot 35");
    s.ticks = (0..90).map(|k| (if k < 35 { k } else { k + 4 }) as i64 * 3000).collect();
    s.mode = Mode::Fixed { n_engine: 94, engine_of: (0..90).map(|k| if k < 35 { k } else { k + 4 }).collect() };
    v.push(s);
    let mut s = base("r07", "smooth slide; the trace has object samples only, no marker and no run");
    s.bare_trace = true;
    v.push(s);
    // The recording ends at frame 31; the run has no end row.
    let mut s = base("r08", "smooth slide cut off after frame 31");
    s.ticks = steady(32);
    s.mode = fixed(32);
    s.runs = vec![RunSpec { start: 20.0, end: None, id: json!(1), dur_s: 1.0 }];
    v.push(s);
    v.push(taps("r09", "three taps, three runs, smooth", None));
    v.push(taps("r10", "three taps; the second run jumps 20 px at frame 47", Some((47.0, 20.0))));
    v.push(taps("r11", "three taps; the third run jumps 20 px at frame 77", Some((77.0, 20.0))));
    let mut s = taps("r18", "three taps; the second run jumps 20 px at frame 47 and the third at frame 77", Some((47.0, 20.0)));
    s.path = s.path.jump(77.0, 20.0);
    v.push(s);
    let mut s = taps("r12", "two taps, two runs, smooth", None);
    s.taps.pop();
    s.runs.pop();
    v.push(s);
    let mut s = base("r13", "smooth slide; the run id is the string \"1\"");
    s.runs[0].id = json!("1");
    v.push(s);
    // 1.5 s instead of 1 s for the same 90 px.
    let mut s = base("r14", "smooth slide over 45 frames");
    s.path = Curve::slide(20.0, 45.0, 90.0);
    s.runs = vec![run1(45.0)];
    v.push(s);
    let mut s = base("r15", "smooth slide of 120 px in the same 30 frames");
    s.path = Curve::slide(20.0, 30.0, 120.0);
    v.push(s);
    // Live sessions with the engine clock offset from the media clock.
    let mut s = base("r16", "smooth slide, live session, engine clock 1.5 s ahead");
    s.mode = Mode::Realtime { offset_s: 1.5 };
    v.push(s);
    // Variable spacing: 2.7 ms and 3.3 ms alternating at 90 kHz ticks per period of 3000.
    let mut s = base("r17", "smooth slide, live session, variable rate, engine clock 3.2 s ahead");
    let mut t = vec![0i64];
    for k in 1..90 {
        t.push(t[k - 1] + if k % 2 == 1 { 2700 } else { 3300 });
    }
    s.ticks = t;
    s.mode = Mode::Realtime { offset_s: 3.2 };
    v.push(s);
    v
}

impl Spec {
    fn n(&self) -> usize {
        self.ticks.len()
    }
    fn pts_s(&self, k: usize) -> f64 {
        r9(self.ticks[k] as f64 / TIMESCALE as f64)
    }
    /// The card's centre per slot, rounded to a pixel.
    fn centre(&self, k: usize) -> i64 {
        let u = match &self.mode {
            Mode::Fixed { engine_of, .. } => engine_of[k] as f64,
            Mode::Realtime { .. } => self.ticks[k] as f64 / 3000.0,
        };
        let s = self.w as f64 / 320.0;
        (self.path.x(u) * s).round() as i64
    }
    fn y(&self) -> i64 {
        self.h as i64 / 2
    }
    fn case(&self) -> Case {
        let n = self.n();
        let at: Vec<Option<[i64; 2]>> = (0..n).map(|k| Some([self.centre(k), self.y()])).collect();
        let seed = if self.w == 320 { 601 } else { 611 };
        Case {
            name: self.name,
            w: self.w,
            h: self.h,
            fps: 30,
            keyint: 30,
            ticks: self.ticks.clone(),
            delay_s: 0.0,
            reorder: false,
            scene: Scene::Cards {
                bg: texture(seed, self.w, self.h, 110.0, 50.0, 5.0),
                cards: vec![CardSpec { id: "card", pix: texture(seed + 1, self.card, self.card, 150.0, 90.0, 4.0), size: [self.card, self.card], at }],
            },
        }
    }
    /// Engine seconds of display slot `k`.
    fn engine_s(&self, k: usize) -> f64 {
        match &self.mode {
            Mode::Fixed { engine_of, .. } => r9(engine_of[k] as f64 / FPS),
            Mode::Realtime { offset_s } => r9(self.pts_s(k) + offset_s),
        }
    }
    fn manifest(&self, case: &Case) -> Value {
        let n = self.n();
        let box0 = case.card_box("card", 0);
        let mut m = json!({
            "schema": "motion/0.1", "media": "clip.mp4", "events": "events.jsonl",
            "viewport": {"width": self.w, "height": self.h},
            "coordinates": {"origin": "top_left", "units": "px", "y": "down"},
            "animations": ["card.slide", "card.fade"],
            "regions": [{"id": "card", "bbox_px": box0, "target": "card"}],
            "capture": {"source": "offscreen_render", "scope": "target_only", "permission": "not_required"},
        });
        let anchor = |k: usize| json!({"engine_s": self.engine_s(k), "media_pts_s": self.pts_s(k), "uncertainty_s": 0.002, "reference": format!("slot {k} drawn and shown")});
        match &self.mode {
            Mode::Fixed { n_engine, engine_of } => {
                m["mode"] = json!("fixed_offscreen");
                m["clock"] = json!("simulation");
                m["step_num"] = json!(1);
                m["step_den"] = json!(30);
                m["frames"] = json!(n_engine);
                m["inactive_policy"] = json!("omitted");
                m["anchors"] = json!([
                    {"engine_s": 0.0, "engine_f": 0, "media_pts_s": self.pts_s(0), "uncertainty_s": 0.002, "reference": "frame 0 drawn and shown"},
                    {"engine_s": r9(engine_of[n - 1] as f64 / FPS), "engine_f": engine_of[n - 1], "media_pts_s": self.pts_s(n - 1), "uncertainty_s": 0.002, "reference": "last frame drawn and shown"},
                ]);
            }
            Mode::Realtime { .. } => {
                m["mode"] = json!("realtime_device");
                m["clock"] = json!({"kind": "monotonic", "description": "the page's performance clock"});
                m["anchors"] = json!([anchor(5), anchor(n - 6)]);
            }
        }
        m
    }
    /// Trace rows, in engine order.
    fn rows(&self) -> Vec<Value> {
        let mut rows: Vec<(f64, u8, Value)> = vec![];
        let t = |u: f64| -> f64 {
            match &self.mode {
                Mode::Fixed { .. } => r9(u / FPS),
                Mode::Realtime { offset_s } => r9(u / FPS + offset_s),
            }
        };
        let stamp = |u: f64, mut row: Value| {
            row["t"] = json!(t(u));
            if matches!(self.mode, Mode::Fixed { .. }) {
                row["f"] = json!(u.round() as i64);
            }
            row
        };
        if !self.bare_trace {
            for &a in &self.taps {
                rows.push((a, 0, stamp(a, json!({"ev": "marker", "name": "tap"}))));
            }
            for r in &self.runs {
                rows.push((r.start, 2, stamp(r.start, json!({"ev": "anim_start", "id": "card.slide", "run": r.id, "target": "card", "dur": r.dur_s}))));
                if let Some(e) = r.end {
                    rows.push((e, 1, stamp(e, json!({"ev": "anim_end", "id": "card.slide", "run": r.id, "interrupted": false}))));
                }
            }
        }
        if let Mode::Fixed { n_engine, .. } = &self.mode {
            // One sample of the card per engine frame, as `inactive_policy: omitted` describes.
            let s = self.w as f64 / 320.0;
            for f in 0..*n_engine {
                let x = (self.path.x(f as f64) * s).round() as i64;
                let (c, y) = (self.card as i64, self.y());
                rows.push((
                    f as f64,
                    3,
                    stamp(f as f64, json!({"ev": "obj", "obj": "card", "x": x, "y": y, "bbox_px": [x - c / 2, y - c / 2, c, c], "vis": true})),
                ));
            }
        }
        rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap().then(a.1.cmp(&b.1)));
        rows.into_iter().map(|r| r.2).collect()
    }
    /// What was drawn, for the labels.
    fn truth(&self) -> Value {
        let n = self.n();
        let s = self.w as f64 / 320.0;
        json!({
            "recording": self.name, "what": self.what, "size": [self.w, self.h], "frames": n,
            "time_base": format!("1/{TIMESCALE}"),
            "mode": match &self.mode { Mode::Fixed { .. } => "fixed_offscreen", Mode::Realtime { .. } => "realtime_device" },
            "per_frame": (0..n).map(|k| json!({"pos": k, "pts_s": self.pts_s(k), "card_centre_x": self.centre(k)})).collect::<Vec<_>>(),
            "jumps": self.path.jumps.iter().map(|&(at, dx)| json!({"engine_frame": at, "dx_px": dx * s})).collect::<Vec<_>>(),
            "capture_gaps": match &self.mode {
                Mode::Fixed { engine_of, .. } => (1..n).filter(|&k| engine_of[k] > engine_of[k - 1] + 1)
                    .map(|k| json!({"after_pos": k - 1, "before_pos": k, "missing_frames": engine_of[k] - engine_of[k - 1] - 1})).collect::<Vec<_>>(),
                _ => vec![],
            },
        })
    }
}

/// The pairs: (id, name, before, after, expected result).
fn pairs() -> Vec<Value> {
    let u = |kind: &str, name: &str, k: usize, outcome: &str| json!({"unit": format!("{kind}:{name}#{k}"), "outcome": outcome});
    let tap = |o: &str| u("marker", "tap", 1, o);
    let run = |o: &str| u("run", "card.slide", 1, o);
    let item = |unit: &str, class: &str, outcome: &str| json!({"unit": unit, "region": "card", "class": class, "outcome": outcome});
    let p = |id: &str, name: &str, before: &str, after: &str, overall: &str, exit: i64, units: Vec<Value>, items: Vec<Value>, extra: Value| {
        json!({"pair": id, "name": name, "before": before, "after": after,
               "expected": {"overall": overall, "exit": exit, "units": units, "items": items, "extra": extra}})
    };
    let jump = |unit: &str, o: &str| item(unit, "position_jump", o);
    let none = json!({});
    vec![
        p("p01", "fixed-defect", "r03", "r01", "fixed", 0, vec![tap("unchanged"), run("fixed")], vec![jump("run:card.slide#1", "fixed")], none.clone()),
        p(
            "p02",
            "new-regression",
            "r01",
            "r03",
            "regression",
            10,
            vec![tap("unchanged"), run("new_regression")],
            vec![jump("run:card.slide#1", "new_regression")],
            none.clone(),
        ),
        p(
            "p03",
            "unchanged-defect",
            "r03",
            "r04",
            "unchanged",
            0,
            vec![tap("unchanged"), run("unchanged")],
            vec![jump("run:card.slide#1", "unchanged")],
            none.clone(),
        ),
        p("p04", "unchanged-clean", "r01", "r02", "unchanged", 0, vec![tap("unchanged"), run("unchanged")], vec![], none.clone()),
        p(
            "p05",
            "incomparable-viewport",
            "r01",
            "r05",
            "incomparable",
            12,
            vec![tap("incomparable"), run("incomparable")],
            vec![],
            json!({"differences": ["media_size", "viewport"]}),
        ),
        p(
            "p06",
            "capture-gap-control",
            "r03",
            "r06",
            "insufficient_evidence",
            11,
            vec![tap("unchanged"), run("insufficient_evidence")],
            vec![jump("run:card.slide#1", "insufficient_evidence")],
            none.clone(),
        ),
        p(
            "p07",
            "missing-event",
            "r03",
            "r07",
            "insufficient_evidence",
            11,
            vec![tap("insufficient_evidence"), run("insufficient_evidence")],
            vec![],
            none.clone(),
        ),
        p(
            "p08",
            "truncated-recording",
            "r03",
            "r08",
            "insufficient_evidence",
            11,
            vec![tap("insufficient_evidence"), run("insufficient_evidence")],
            vec![],
            none.clone(),
        ),
        p(
            "p09",
            "repeated-fixed",
            "r10",
            "r09",
            "fixed",
            0,
            vec![
                u("marker", "tap", 1, "unchanged"),
                u("marker", "tap", 2, "fixed"),
                u("marker", "tap", 3, "unchanged"),
                u("run", "card.slide", 1, "unchanged"),
                u("run", "card.slide", 2, "fixed"),
                u("run", "card.slide", 3, "unchanged"),
            ],
            vec![jump("marker:tap#2", "fixed"), jump("run:card.slide#2", "fixed")],
            none.clone(),
        ),
        p(
            "p10",
            "repeat-count-differs",
            "r09",
            "r12",
            "incomparable",
            12,
            vec![
                u("marker", "tap", 1, "incomparable"),
                u("marker", "tap", 2, "incomparable"),
                u("marker", "tap", 3, "incomparable"),
                u("run", "card.slide", 1, "incomparable"),
                u("run", "card.slide", 2, "incomparable"),
                u("run", "card.slide", 3, "incomparable"),
            ],
            vec![],
            none.clone(),
        ),
        p("p11", "typed-run-id", "r03", "r13", "insufficient_evidence", 11, vec![tap("unchanged"), run("incomparable")], vec![], none.clone()),
        p(
            "p12",
            "variable-rate-offset",
            "r16",
            "r17",
            "unchanged",
            0,
            vec![tap("unchanged"), run("unchanged")],
            vec![],
            json!({"elapsed": {"unit": "run:card.slide#1", "status": "within_uncertainty", "delta_s_max_abs": 0.05}, "geometry": {"unit": "run:card.slide#1", "region": "card", "status": "same"}}),
        ),
        p(
            "p13",
            "slower",
            "r01",
            "r14",
            "unchanged",
            0,
            vec![tap("unchanged"), run("unchanged")],
            vec![],
            json!({"elapsed": {"unit": "run:card.slide#1", "status": "slower", "delta_s": 0.5, "tolerance_s": 0.05}, "geometry": {"unit": "run:card.slide#1", "region": "card", "status": "differs"}}),
        ),
        p(
            "p14",
            "geometry-only",
            "r01",
            "r15",
            "unchanged",
            0,
            vec![tap("unchanged"), run("unchanged")],
            vec![],
            json!({"elapsed": {"unit": "run:card.slide#1", "status": "within_uncertainty", "delta_s_max_abs": 0.05}, "geometry": {"unit": "run:card.slide#1", "region": "card", "status": "differs"}, "continuity": {"unit": "run:card.slide#1", "region": "card", "before": "continuous", "after": "continuous"}}),
        ),
        p(
            "p15",
            "incomparable-mode",
            "r01",
            "r16",
            "incomparable",
            12,
            vec![tap("incomparable"), run("incomparable")],
            vec![],
            json!({"differences": ["mode"]}),
        ),
        p(
            "p16",
            "mixed-outcomes",
            "r10",
            "r11",
            "regression",
            10,
            vec![
                u("marker", "tap", 1, "unchanged"),
                u("marker", "tap", 2, "fixed"),
                u("marker", "tap", 3, "new_regression"),
                u("run", "card.slide", 1, "unchanged"),
                u("run", "card.slide", 2, "fixed"),
                u("run", "card.slide", 3, "new_regression"),
            ],
            vec![
                jump("marker:tap#2", "fixed"),
                jump("marker:tap#3", "new_regression"),
                jump("run:card.slide#2", "fixed"),
                jump("run:card.slide#3", "new_regression"),
            ],
            none.clone(),
        ),
        p(
            "p17",
            "fixed-and-persistent",
            "r18",
            "r11",
            "fixed",
            0,
            vec![
                u("marker", "tap", 1, "unchanged"),
                u("marker", "tap", 2, "fixed"),
                u("marker", "tap", 3, "unchanged"),
                u("run", "card.slide", 1, "unchanged"),
                u("run", "card.slide", 2, "fixed"),
                u("run", "card.slide", 3, "unchanged"),
            ],
            vec![jump("marker:tap#2", "fixed"), jump("marker:tap#3", "unchanged"), jump("run:card.slide#2", "fixed"), jump("run:card.slide#3", "unchanged")],
            none,
        ),
    ]
}

/// Writes every recording, `pairs.json`, and the labels under `root`.
pub fn write_set(root: &Path, seed: u64) -> Result<Value> {
    anyhow::ensure!(seed == 1, "the {SCENARIO} set has one seed: 1 (development)");
    let mut listed = vec![];
    for s in specs() {
        let dir = root.join("recordings").join(s.name);
        std::fs::create_dir_all(&dir)?;
        let case = s.case();
        write(&dir.join("session.json"), (serde_json::to_string_pretty(&s.manifest(&case))? + "\n").as_bytes())?;
        let mut text = String::new();
        for r in s.rows() {
            text.push_str(&serde_json::to_string(&r)?);
            text.push('\n');
        }
        write(&dir.join("events.jsonl"), text.as_bytes())?;
        case.write_media(&dir.join("clip.mp4"))?;
        write(&root.join("labels").join(format!("{}.json", s.name)), (serde_json::to_string(&s.truth())? + "\n").as_bytes())?;
        listed.push(json!({"recording": s.name, "session": format!("recordings/{}", s.name)}));
    }
    let ps = pairs();
    let neutral: Vec<Value> = ps.iter().map(|p| json!({"pair": p["pair"], "before": format!("recordings/{}", p["before"].as_str().unwrap()), "after": format!("recordings/{}", p["after"].as_str().unwrap())})).collect();
    write(&root.join("pairs.json"), (serde_json::to_string_pretty(&json!({"pairs": neutral}))? + "\n").as_bytes())?;
    for p in &ps {
        write(&root.join("labels").join(format!("{}.json", p["pair"].as_str().unwrap())), (serde_json::to_string_pretty(p)? + "\n").as_bytes())?;
    }
    let v = json!({"scenario": SCENARIO, "seed": seed, "recordings": listed, "pairs": ps.len()});
    write(&root.join("labels").join("index.json"), (serde_json::to_string_pretty(&v)? + "\n").as_bytes())?;
    Ok(v)
}

/// `retina gen --scenario motion-rm06 --seed 1 --out DIR`: published as `motion-rm05` is.
pub fn generate(out: &Path, seed: u64) -> Result<Value> {
    if seed != 1 {
        return Err(super::validate::UsageError(format!("the {SCENARIO} set has one seed: 1 (development)")).into());
    }
    super::rm03::publish_new(out, |stage| write_set(stage, seed))
}

/// The recordings' names and their descriptions, for tests and documents.
pub fn recordings() -> Vec<(&'static str, &'static str)> {
    specs().iter().map(|s| (s.name, s.what)).collect()
}

/// The scene of a recording as the renderer draws it, for pixel comparisons in tests.
pub fn case(name: &str) -> Option<Case> {
    specs().iter().find(|s| s.name == name).map(|s| s.case())
}

/// The expected result of each pair (the truth): read by tests only.
pub fn expected() -> Vec<Value> {
    pairs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scenes_follow_their_parameters() {
        let all = specs();
        assert_eq!(all.len(), 18);
        let by = |n: &str| all.iter().find(|s| s.name == n).unwrap();
        // Smooth: 3 px a frame from frame 20 to 50, then still.
        let r1 = by("r01");
        assert_eq!((r1.centre(19), r1.centre(20), r1.centre(21), r1.centre(50), r1.centre(89)), (60, 60, 63, 150, 150));
        // The jump: 30 px extra at frame 35 only.
        let r3 = by("r03");
        assert_eq!(r3.centre(35) - r3.centre(34), 33);
        assert_eq!(r3.centre(36) - r3.centre(35), 3);
        // The dropped frames: engine 35..38 are not shown; the clock shows the gap.
        let r6 = by("r06");
        assert_eq!(r6.ticks[35] - r6.ticks[34], 5 * 3000);
        assert_eq!(r6.centre(35) - r6.centre(34), 15);
        // Variable rate: alternating spacing, the same path in real time.
        let r17 = by("r17");
        assert_eq!(r17.ticks[1] - r17.ticks[0], 2700);
        assert_eq!(r17.ticks[2] - r17.ticks[1], 3300);
        assert!(r17.ticks.windows(2).all(|w| w[1] > w[0]));
        // Taps: three markers and three runs with number ids.
        let r9 = by("r09");
        assert_eq!((r9.taps.len(), r9.runs.len()), (3, 3));
        assert_eq!(by("r12").runs.len(), 2);
        assert_eq!(by("r13").runs[0].id, json!("1"));
    }

    #[test]
    fn rows_are_in_engine_order_and_manifests_carry_no_label() {
        for s in specs() {
            let rows = s.rows();
            let mut last = f64::MIN;
            for r in &rows {
                let t = r["t"].as_f64().unwrap();
                assert!(t >= last, "{} {r}", s.name);
                last = t;
            }
            let case = s.case();
            let text = s.manifest(&case).to_string() + &rows.iter().map(|r| r.to_string()).collect::<String>();
            for k in crate::motion::LABEL_KEYS {
                assert!(!text.contains(&format!("\"{k}\"")), "{} carries `{k}`", s.name);
            }
            assert!(!text.contains("jump") && !text.contains("defect"), "{}", s.name);
        }
    }

    #[test]
    fn every_pair_names_two_recordings_and_one_outcome() {
        let names: Vec<_> = specs().iter().map(|s| s.name).collect();
        for p in pairs() {
            assert!(names.contains(&p["before"].as_str().unwrap()) && names.contains(&p["after"].as_str().unwrap()));
            let e = &p["expected"];
            let exit = match e["overall"].as_str().unwrap() {
                "regression" => 10,
                "insufficient_evidence" => 11,
                "incomparable" => 12,
                "fixed" | "unchanged" => 0,
                o => panic!("{o}"),
            };
            assert_eq!(e["exit"], exit, "{}", p["pair"]);
        }
    }
}
