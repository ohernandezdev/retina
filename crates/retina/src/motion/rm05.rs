//! Synthetic controls for RM-05 (`retina gen --scenario motion-rm05 --seed 1`): small recordings
//! drawn from code, their sessions, and, apart, the truth of what was drawn. Nothing is recorded
//! from a real application, and the scenes are test controls, not demonstrations.
//!
//! Each scene is an H.264 MP4 written by Retina's own encoder (OpenH264, QP 18, I and P pictures
//! only) with explicit timestamps: a constant rate, variable spacing, a late first picture (an
//! empty edit) and pictures shown in another order than they are stored (composition offsets
//! that swap neighbours within each group of pictures). Display slot `k` always shows the
//! picture drawn for slot `k`, whatever order the samples are stored in.
//!
//! What a scene's session gets: its pictures and timestamps, a `motion/0.1` manifest with neutral
//! region boxes, and for some scenes a trace (`events.jsonl`) with anchors. The truth goes to
//! `labels/<scene>.json` and `labels/index.json`, which no session references and no command
//! reads. `request.json` at the root is the evidence request of the roadmap example; it names a
//! session, an action and a region, never an expected result.

use super::rm03::Tex;
use crate::media::encode::{EncodeOpts, H264Writer};
use crate::media::mux;
use crate::util::Rgb;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::path::Path;

pub const SCENARIO: &str = "motion-rm05";

/// Ticks per second of every scene's track.
pub const TIMESCALE: u32 = 90_000;

/// One scene.
pub struct Case {
    pub name: &'static str,
    pub w: usize,
    pub h: usize,
    /// Nominal rate given to the encoder.
    pub fps: u32,
    /// Key frame every this many stored pictures.
    pub keyint: u32,
    /// Display slot start times, track ticks from the first slot.
    pub ticks: Vec<i64>,
    /// The first picture is shown this late (an empty edit), seconds.
    pub delay_s: f64,
    /// Neighbours swapped within each group of pictures: stored order differs from display order.
    pub reorder: bool,
    pub scene: Scene,
}

/// What a scene draws.
pub enum Scene {
    /// A page scrolling under a screen-fixed title bar that is missing for a few frames.
    Portfolio { page: Vec<u8>, page_h: usize, title: Vec<u8>, sched: Sched },
    /// Cards that move on a still background.
    Cards { bg: Vec<u8>, cards: Vec<CardSpec> },
}

/// A textured card: its luma pixels, size, and its centre per display slot (`None`: not drawn).
pub struct CardSpec {
    pub id: &'static str,
    pub pix: Vec<u8>,
    pub size: [usize; 2],
    pub at: Vec<Option<[i64; 2]>>,
}

/// A page's scroll: still until `start`, down `step` px a frame until `reverse`, back up until
/// `stop`, then still; the title bar is not drawn over `missing` (`[first, end)` slots).
#[derive(Clone, Copy, Debug)]
pub struct Sched {
    pub start: usize,
    pub reverse: usize,
    pub stop: usize,
    pub step: i64,
    pub missing: [usize; 2],
}

impl Sched {
    pub fn offset(&self, k: usize) -> i64 {
        let (k, a, r, z) = (k as i64, self.start as i64, self.reverse as i64, self.stop as i64);
        let top = self.step * (r - a);
        if k <= a {
            0
        } else if k <= r {
            self.step * (k - a)
        } else if k <= z {
            top - self.step * (k - r)
        } else {
            top - self.step * (z - r)
        }
    }
    /// The page height the scroll needs over a picture `h` tall.
    pub fn page_h(&self, h: usize) -> usize {
        h + (self.step * (self.reverse - self.start) as i64) as usize
    }
}

/// The roadmap scene's schedule (`portfolio-run-02`).
pub const PORTFOLIO: Sched = Sched { start: 30, reverse: 450, stop: 570, step: 4, missing: [454, 457] };
/// The 60 s 720p measurement scene (`long-run-720p`): the reversal at 55 s.
pub const LONG: Sched = Sched { start: 30, reverse: 1650, stop: 1770, step: 2, missing: [1654, 1657] };

/// Scroll offset of the portfolio page at slot `k` (pixels): still, down 4 px a frame, back up
/// from slot 450, still from slot 570.
pub fn scroll(k: usize) -> i64 {
    PORTFOLIO.offset(k)
}

/// Slots where the portfolio's title bar is not drawn.
pub const TITLE_MISSING: [usize; 2] = PORTFOLIO.missing;
/// The title bar's box (media pixels).
pub const TITLE_BOX: [i64; 4] = [40, 16, 240, 48];
/// Engine clock minus media clock in the portfolio session, seconds.
pub const PORTFOLIO_ENGINE_OFFSET_S: f64 = 3.2;

pub(crate) fn texture(seed: u64, w: usize, h: usize, base: f64, amp: f64, cell: f64) -> Vec<u8> {
    let t = Tex { seed, base, amp, cell, spot: 0.0, band: [0.0, 0.0] };
    let mut v = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            v[y * w + x] = t.eval(x as f64 + 0.5, y as f64 + 0.5).round().clamp(0.0, 255.0) as u8;
        }
    }
    v
}

/// A title bar: a dark panel with bright glyph columns laid out from a seed.
fn title_bar(seed: u64, w: usize, h: usize) -> Vec<u8> {
    let mut v = vec![36u8; w * h];
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut x = 6;
    while x + 4 < w - 6 {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let cw = 2 + (s % 4) as usize;
        let top = 8 + ((s >> 8) % 10) as usize;
        let bot = h - 8 - ((s >> 16) % 10) as usize;
        let lum = 170 + ((s >> 24) % 80) as u8;
        for y in top..bot.max(top + 1) {
            for i in x..(x + cw).min(w - 6) {
                v[y * w + i] = lum;
            }
        }
        x += cw + 2 + ((s >> 32) % 5) as usize;
    }
    v
}

pub(crate) fn steady(n: usize, fps: u32) -> Vec<i64> {
    (0..n).map(|k| k as i64 * TIMESCALE as i64 / fps as i64).collect()
}

/// The scenes of seed 1.
pub fn cases_for(seed: u64) -> Result<Vec<Case>> {
    anyhow::ensure!(seed == 1, "the {SCENARIO} set has one seed: 1 (development)");
    let mut v = vec![];
    // The roadmap example: 20 s at 640x360, a key frame every 2 s.
    let page_h = PORTFOLIO.page_h(360);
    v.push(Case {
        name: "portfolio-run-02",
        w: 640,
        h: 360,
        fps: 30,
        keyint: 60,
        ticks: steady(600, 30),
        delay_s: 0.0,
        reorder: false,
        scene: Scene::Portfolio { page: texture(501, 640, page_h, 118.0, 70.0, 6.0), page_h, title: title_bar(502, 240, 48), sched: PORTFOLIO },
    });
    // The same flow over 60 s at 1280x720 (measurement only: bench/motion/rm05).
    let page_h = LONG.page_h(720);
    v.push(Case {
        name: "long-run-720p",
        w: 1280,
        h: 720,
        fps: 30,
        keyint: 60,
        ticks: steady(1800, 30),
        delay_s: 0.0,
        reorder: false,
        scene: Scene::Portfolio { page: texture(503, 1280, page_h, 118.0, 70.0, 8.0), page_h, title: title_bar(504, 240, 48), sched: LONG },
    });
    // Repeated and overlapping animation runs: a card and a toast.
    let n = 150;
    let mut card = vec![];
    let mut toast = vec![];
    for k in 0..n {
        let kf = k as f64;
        let x = if k < 10 {
            40.0
        } else if k < 30 {
            40.0 + 3.0 * (kf - 10.0)
        } else if k < 60 {
            100.0
        } else if k < 80 {
            100.0 - 3.0 * (kf - 60.0)
        } else if k < 142 {
            40.0
        } else {
            40.0 + 2.0 * (kf - 142.0)
        };
        let y = if (135..142).contains(&k) {
            40.0 + 2.0 * (kf - 135.0)
        } else if k >= 142 {
            54.0
        } else {
            40.0
        };
        card.push(Some([x.round() as i64, y.round() as i64]));
        let ty = if (90..120).contains(&k) { 120.0 - 20.0 * (std::f64::consts::PI * (kf - 90.0) / 30.0).sin() } else { 120.0 };
        let tx = if (100..130).contains(&k) { 220.0 + 20.0 * (std::f64::consts::PI * (kf - 100.0) / 30.0).sin() } else { 220.0 };
        toast.push(Some([tx.round() as i64, ty.round() as i64]));
    }
    v.push(Case {
        name: "repeat-overlap",
        w: 320,
        h: 180,
        fps: 30,
        keyint: 30,
        ticks: steady(n, 30),
        delay_s: 0.0,
        reorder: false,
        scene: Scene::Cards {
            bg: texture(511, 320, 180, 110.0, 50.0, 5.0),
            cards: vec![
                CardSpec { id: "card", pix: texture(512, 40, 40, 150.0, 90.0, 4.0), size: [40, 40], at: card },
                CardSpec { id: "toast", pix: texture(513, 48, 24, 160.0, 80.0, 3.0), size: [48, 24], at: toast },
            ],
        },
    });
    // A video alone: variable spacing, a late first picture, stored order unlike display order.
    let n = 90;
    let pattern = [3000i64, 3000, 1500, 4500, 3000, 6000];
    let mut ticks = vec![0i64];
    for k in 1..n {
        ticks.push(ticks[k - 1] + pattern[(k - 1) % pattern.len()]);
    }
    let card: Vec<Option<[i64; 2]>> = (0..n).map(|k| Some([30 + 3 * k as i64, 90])).collect();
    v.push(Case {
        name: "bare-vfr-reorder",
        w: 320,
        h: 180,
        fps: 30,
        keyint: 30,
        ticks,
        delay_s: 0.25,
        reorder: true,
        scene: Scene::Cards {
            bg: texture(521, 320, 180, 110.0, 50.0, 5.0),
            cards: vec![CardSpec { id: "card", pix: texture(522, 40, 40, 150.0, 90.0, 4.0), size: [40, 40], at: card }],
        },
    });
    // Quiet windows, transitions without alerts, a hold, a jump and a timing gap; no trace.
    let n = 180;
    let mut ticks: Vec<i64> = (0..n).map(|k| k as i64 * 3000).collect();
    for t in ticks.iter_mut().skip(161) {
        *t += 3 * 3000;
    }
    let mut card = vec![];
    for k in 0..n {
        let x = if k < 10 {
            60
        } else if k < 40 {
            60 + 3 * (k as i64 - 10)
        } else if k < 136 {
            150
        } else if k < 150 {
            150 + 2 * (k as i64 - 136) + if k >= 141 { 30 } else { 0 }
        } else if k <= 160 {
            208
        } else if k < 176 {
            208 - 3 * (k as i64 - 160)
        } else {
            160
        };
        let m = if k <= 100 {
            0
        } else if k <= 112 {
            k as i64 - 100
        } else if k <= 118 {
            12
        } else if k <= 136 {
            k as i64 - 106
        } else {
            30
        };
        card.push(Some([x, 60 + 2 * m]));
    }
    v.push(Case {
        name: "quiet-gaps",
        w: 320,
        h: 180,
        fps: 30,
        keyint: 30,
        ticks,
        delay_s: 0.0,
        reorder: false,
        scene: Scene::Cards {
            bg: texture(531, 320, 180, 110.0, 50.0, 5.0),
            cards: vec![CardSpec { id: "card", pix: texture(532, 40, 40, 150.0, 90.0, 4.0), size: [40, 40], at: card }],
        },
    });
    // Two sessions over one short recording whose anchors cannot place the trace.
    for name in ["anchors-contradictory", "anchors-one"] {
        let n = 60;
        let card: Vec<Option<[i64; 2]>> = (0..n).map(|k| Some([60 + 2 * k as i64, 80])).collect();
        v.push(Case {
            name,
            w: 320,
            h: 180,
            fps: 30,
            keyint: 30,
            ticks: steady(n, 30),
            delay_s: 0.0,
            reorder: false,
            scene: Scene::Cards {
                bg: texture(541, 320, 180, 110.0, 50.0, 5.0),
                cards: vec![CardSpec { id: "card", pix: texture(542, 40, 40, 150.0, 90.0, 4.0), size: [40, 40], at: card }],
            },
        });
    }
    Ok(v)
}

impl Case {
    pub fn frames(&self) -> usize {
        self.ticks.len()
    }

    /// The display slot that stored picture `s` is shown in.
    pub fn slot_of(&self, s: usize) -> usize {
        if !self.reorder {
            return s;
        }
        let g = self.keyint as usize;
        let (base, i) = (s - s % g, s % g);
        let end = (base + g).min(self.frames());
        let j = if i == 0 {
            0
        } else if i % 2 == 1 && base + i + 1 < end {
            i + 1
        } else if i % 2 == 0 {
            i - 1
        } else {
            i
        };
        base + j
    }

    /// The picture of display slot `k`, as drawn (before encoding).
    pub fn draw(&self, k: usize) -> Rgb {
        let (w, h) = (self.w, self.h);
        let mut luma = vec![0u8; w * h];
        match &self.scene {
            Scene::Portfolio { page, page_h, title, sched } => {
                let off = sched.offset(k) as usize;
                debug_assert!(off + h <= *page_h);
                luma.copy_from_slice(&page[off * w..(off + h) * w]);
                if !(sched.missing[0]..sched.missing[1]).contains(&k) {
                    let [x0, y0, tw, th] = TITLE_BOX.map(|v| v as usize);
                    for y in 0..th {
                        luma[(y0 + y) * w + x0..(y0 + y) * w + x0 + tw].copy_from_slice(&title[y * tw..(y + 1) * tw]);
                    }
                }
            }
            Scene::Cards { bg, cards } => {
                luma.copy_from_slice(bg);
                for c in cards {
                    if let Some([cx, cy]) = c.at[k] {
                        let (cw, ch) = (c.size[0] as i64, c.size[1] as i64);
                        let (x0, y0) = (cx - cw / 2, cy - ch / 2);
                        for y in 0..ch {
                            for x in 0..cw {
                                let (px, py) = (x0 + x, y0 + y);
                                if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h {
                                    luma[py as usize * w + px as usize] = c.pix[(y * cw + x) as usize];
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut img = Rgb::new(w, h);
        for (i, &l) in luma.iter().enumerate() {
            img.data[i * 3..i * 3 + 3].copy_from_slice(&[l, l, l]);
        }
        img
    }

    /// Track ticks of each display slot as stored in the file (the empty edit included).
    pub fn pts_ticks(&self) -> Vec<i64> {
        let d = (self.delay_s * TIMESCALE as f64).round() as i64;
        self.ticks.iter().map(|t| t + d).collect()
    }

    /// The box of card `id` at slot `k` (media pixels), `None` when not drawn.
    pub fn card_box(&self, id: &str, k: usize) -> Option<[i64; 4]> {
        let Scene::Cards { cards, .. } = &self.scene else { return None };
        let c = cards.iter().find(|c| c.id == id)?;
        let [cx, cy] = c.at[k]?;
        let (cw, ch) = (c.size[0] as i64, c.size[1] as i64);
        Some([cx - cw / 2, cy - ch / 2, cw, ch])
    }

    /// Writes the MP4: stored picture `s` shows slot `slot_of(s)`.
    pub(crate) fn write_media(&self, path: &Path) -> Result<()> {
        let n = self.frames();
        let mut enc = H264Writer::new(self.w, self.h, self.fps as f64, &EncodeOpts { qp: 18, keyint: self.keyint, screen: false, bt709: false })?;
        for s in 0..n {
            enc.push_rgb(&self.draw(self.slot_of(s)))?;
        }
        let mut t = enc.into_track()?;
        anyhow::ensure!(t.samples.len() == n, "the encoder gave {} samples for {n} pictures", t.samples.len());
        t.timescale = TIMESCALE;
        // Decode times follow the display slots; composition offsets move each sample to its slot.
        let period = *self.ticks.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>().last().unwrap_or(&3000);
        let end = |k: usize| if k + 1 < n { self.ticks[k + 1] } else { self.ticks[k] + period };
        let base = (0..n).map(|s| self.ticks[s] - self.ticks[self.slot_of(s)]).max().unwrap_or(0).max(0);
        for (s, smp) in t.samples.iter_mut().enumerate() {
            smp.duration = (end(s) - self.ticks[s]) as u32;
            smp.cto = self.ticks[self.slot_of(s)] - self.ticks[s] + base;
        }
        let total = end(n - 1) as f64 / TIMESCALE as f64;
        t.edits = if self.delay_s > 0.0 {
            vec![(mux::ticks(self.delay_s), -1), (mux::ticks(total), base)]
        } else if base > 0 {
            vec![(mux::ticks(total), base)]
        } else {
            vec![]
        };
        mux::write(path, &[t], &[]).with_context(|| format!("write {}", path.display()))?;
        Ok(())
    }
}

pub(crate) fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

/// Seconds as written in a trace: 9 decimals.
fn t9(x: f64) -> f64 {
    crate::motion::r9(x)
}

/// The session (manifest and trace rows) and the scene-specific truth of a case.
fn session(c: &Case) -> (Option<Value>, Vec<Value>, Value) {
    let secs = |k: usize| c.pts_ticks()[k] as f64 / TIMESCALE as f64;
    let capture = json!({"source": "offscreen_render", "scope": "target_only", "permission": "not_required"});
    match c.name {
        "portfolio-run-02" | "long-run-720p" => {
            let Scene::Portfolio { sched: sc, .. } = &c.scene else { unreachable!("a portfolio scene") };
            let (a, rv, z, n) = (sc.start, sc.reverse, sc.stop, c.frames());
            let off = PORTFOLIO_ENGINE_OFFSET_S;
            let e = |k: usize| t9(secs(k) + off);
            let dur = |x: usize, y: usize| t9((y - x) as f64 / c.fps as f64);
            let rows = vec![
                json!({"t": e(a), "ev": "marker", "name": "scroll-start"}),
                json!({"t": e(a), "ev": "anim_start", "id": "page.scroll", "run": 1, "target": "page", "dur": dur(a, rv)}),
                json!({"t": e(rv - 3), "ev": "down", "pointer": 0, "x": 320, "y": 200, "target": "page"}),
                json!({"t": e(rv), "ev": "marker", "name": "reverse-scroll-1"}),
                json!({"t": e(rv), "ev": "anim_end", "id": "page.scroll", "run": 1, "interrupted": true}),
                json!({"t": e(rv), "ev": "anim_start", "id": "page.scroll", "run": 2, "target": "page", "dur": dur(rv, z)}),
                json!({"t": e(rv + 3), "ev": "up", "pointer": 0, "target": "page"}),
                json!({"t": e(z), "ev": "anim_end", "id": "page.scroll", "run": 2, "interrupted": false}),
                json!({"t": e(z), "ev": "marker", "name": "scroll-stop"}),
            ];
            let m = json!({
                "schema": "motion/0.1", "mode": "realtime_device", "media": "clip.mp4", "events": "events.jsonl",
                "clock": {"kind": "monotonic", "description": "the page's performance clock"},
                "viewport": {"width": c.w, "height": c.h},
                "coordinates": {"origin": "top_left", "units": "px", "y": "down"},
                "animations": ["page.scroll"],
                "regions": [{"id": "title", "bbox_px": TITLE_BOX, "target": "title"}],
                "anchors": [
                    {"engine_s": e(15), "media_pts_s": t9(secs(15)), "uncertainty_s": 0.002, "reference": "marker frame shown at 0.5 s"},
                    {"engine_s": e(n - 15), "media_pts_s": t9(secs(n - 15)), "uncertainty_s": 0.002, "reference": format!("marker frame shown at {} s", t9(secs(n - 15)))},
                ],
                "capture": capture,
            });
            let truth = json!({
                "actions": [
                    {"kind": "marker", "name": "scroll-start", "occurrence": 1, "media_frame": a, "media_s": t9(secs(a))},
                    {"kind": "marker", "name": "reverse-scroll-1", "occurrence": 1, "media_frame": rv, "media_s": t9(secs(rv))},
                    {"kind": "marker", "name": "scroll-stop", "occurrence": 1, "media_frame": z, "media_s": t9(secs(z))},
                    {"kind": "input", "name": "page", "occurrence": 1, "media_frame": rv - 3, "media_s": t9(secs(rv - 3)), "release_frame": rv + 3},
                ],
                "runs": [
                    {"animation": "page.scroll", "run": 1, "start_frame": a, "end_frame": rv, "status": "interrupted"},
                    {"animation": "page.scroll", "run": 2, "start_frame": rv, "end_frame": z, "status": "completed"},
                ],
                "defects": [{"what": "the title bar is not drawn", "region": "title", "frames": sc.missing}],
                "timing_gaps": [],
            });
            (Some(m), rows, truth)
        }
        "repeat-overlap" => {
            // Engine frame f is display slot f (a fixed step at the media's rate).
            let r = |f: usize| t9(f as f64 / 30.0);
            let rows = vec![
                json!({"f": 10, "t": r(10), "ev": "anim_start", "id": "card.open", "run": 1, "target": "card", "dur": 0.666666667}),
                json!({"f": 30, "t": r(30), "ev": "anim_end", "id": "card.open", "run": 1, "interrupted": false}),
                json!({"f": 60, "t": r(60), "ev": "anim_start", "id": "card.open", "run": "1", "target": "card", "dur": 0.666666667}),
                json!({"f": 80, "t": r(80), "ev": "anim_end", "id": "card.open", "run": "1", "interrupted": false}),
                json!({"f": 90, "t": r(90), "ev": "anim_start", "id": "toast.show", "run": 2, "target": "toast", "dur": 1.0}),
                json!({"f": 100, "t": r(100), "ev": "anim_start", "id": "toast.show", "run": "2", "target": "toast", "dur": 1.0}),
                json!({"f": 120, "t": r(120), "ev": "anim_end", "id": "toast.show", "run": 2, "interrupted": false}),
                json!({"f": 130, "t": r(130), "ev": "anim_end", "id": "toast.show", "run": "2", "interrupted": false}),
                json!({"f": 135, "t": r(135), "ev": "anim_start", "id": "card.close", "run": 4, "target": "card", "dur": 0.5}),
                json!({"f": 142, "t": r(142), "ev": "anim_end", "id": "card.close", "run": 4, "interrupted": true}),
                json!({"f": 142, "t": r(142), "ev": "anim_start", "id": "card.open", "run": 5, "target": "card", "dur": 0.4}),
            ];
            let m = json!({
                "schema": "motion/0.1", "mode": "fixed_offscreen", "media": "clip.mp4", "events": "events.jsonl", "clock": "simulation",
                "step_num": 1, "step_den": 30, "frames": c.frames(),
                "viewport": {"width": c.w, "height": c.h},
                "coordinates": {"origin": "top_left", "units": "px", "y": "down"},
                "animations": ["card.open", "card.close", "toast.show"],
                "inactive_policy": "omitted",
                "regions": [{"id": "card", "bbox_px": c.card_box("card", 0), "target": "card"}, {"id": "toast", "bbox_px": c.card_box("toast", 0), "target": "toast"}],
                "anchors": [
                    {"engine_s": 0.0, "engine_f": 0, "media_pts_s": 0.0, "uncertainty_s": 0.001, "reference": "frame 0 drawn and shown"},
                    {"engine_s": r(149), "engine_f": 149, "media_pts_s": t9(secs(149)), "uncertainty_s": 0.001, "reference": "frame 149 drawn and shown"},
                ],
                "capture": capture,
            });
            let truth = json!({
                "runs": [
                    {"animation": "card.open", "run": 1, "start_frame": 10, "end_frame": 30, "status": "completed", "object": "card"},
                    {"animation": "card.open", "run": "1", "start_frame": 60, "end_frame": 80, "status": "completed", "object": "card"},
                    {"animation": "toast.show", "run": 2, "start_frame": 90, "end_frame": 120, "status": "completed", "object": "toast"},
                    {"animation": "toast.show", "run": "2", "start_frame": 100, "end_frame": 130, "status": "completed", "object": "toast"},
                    {"animation": "card.close", "run": 4, "start_frame": 135, "end_frame": 142, "status": "interrupted", "object": "card"},
                    {"animation": "card.open", "run": 5, "start_frame": 142, "end_frame": null, "status": "incomplete", "object": "card"},
                ],
                "timing_gaps": [],
            });
            (Some(m), rows, truth)
        }
        "bare-vfr-reorder" => (None, vec![], json!({"timing_gaps": [], "stored_order_differs": true, "first_pts_s": t9(secs(0))})),
        "quiet-gaps" => {
            let m = json!({
                "schema": "motion/0.1", "mode": "imported", "media": "clip.mp4", "clock": "unknown",
                "viewport": {"width": c.w, "height": c.h},
                "coordinates": {"origin": "top_left", "units": "px", "y": "down"},
                "regions": [{"id": "card", "bbox_px": c.card_box("card", 0)}],
                "capture": capture,
            });
            let truth = json!({
                "holds": [[113, 119]],
                "defects": [{"what": "the card jumps 30 px", "region": "card", "frames": [141, 142]}],
                "timing_gaps": [{"after_frame": 160, "before_frame": 161, "missing_frames": 3}],
            });
            (Some(m), vec![], truth)
        }
        _ => {
            // anchors-contradictory, anchors-one: a marker at engine 1.5 s (the media's 1.0 s).
            let e = |k: usize| t9(secs(k) + 0.5);
            let rows = vec![json!({"t": e(30), "ev": "marker", "name": "tap-1"})];
            let anchors = if c.name == "anchors-one" {
                json!([{"engine_s": e(15), "media_pts_s": t9(secs(15)), "uncertainty_s": 0.001, "reference": "one frame shown"}])
            } else {
                json!([
                    {"engine_s": 0.5, "media_pts_s": 0.5, "uncertainty_s": 0.001, "reference": "a"},
                    {"engine_s": 1.5, "media_pts_s": 1.0, "uncertainty_s": 0.001, "reference": "b"},
                    {"engine_s": 1.9, "media_pts_s": 1.9, "uncertainty_s": 0.001, "reference": "c"},
                ])
            };
            let m = json!({
                "schema": "motion/0.1", "mode": "realtime_device", "media": "clip.mp4", "events": "events.jsonl", "clock": "monotonic",
                "viewport": {"width": c.w, "height": c.h},
                "regions": [{"id": "card", "bbox_px": c.card_box("card", 0), "target": "card"}],
                "anchors": anchors,
                "capture": capture,
            });
            let truth = json!({
                "actions": [{"kind": "marker", "name": "tap-1", "occurrence": 1, "media_frame": 30, "media_s": t9(secs(30)), "placeable": false}],
                "timing_gaps": [],
            });
            (Some(m), rows, truth)
        }
    }
}

/// Renders one case: media and session under `root/<name>/`, truth in `root/labels/<name>.json`.
pub fn write_case(root: &Path, c: &Case) -> Result<Value> {
    let dir = root.join(c.name);
    std::fs::create_dir_all(&dir)?;
    let (manifest, rows, extra) = session(c);
    let input = match &manifest {
        Some(m) => {
            write(&dir.join("session.json"), (serde_json::to_string_pretty(m)? + "\n").as_bytes())?;
            if !rows.is_empty() {
                let mut s = String::new();
                for r in &rows {
                    s.push_str(&serde_json::to_string(r)?);
                    s.push('\n');
                }
                write(&dir.join("events.jsonl"), s.as_bytes())?;
            }
            c.name.to_string()
        }
        None => format!("{}/clip.mp4", c.name),
    };
    c.write_media(&dir.join("clip.mp4"))?;
    let pts = c.pts_ticks();
    let per_frame: Vec<Value> = (0..c.frames())
        .map(|k| {
            let mut f = json!({"pos": k, "pts": pts[k], "pts_s": t9(pts[k] as f64 / TIMESCALE as f64)});
            match &c.scene {
                Scene::Portfolio { sched, .. } => {
                    f["scroll_px"] = json!(sched.offset(k));
                    f["title_drawn"] = json!(!(sched.missing[0]..sched.missing[1]).contains(&k));
                }
                Scene::Cards { cards, .. } => {
                    for cs in cards {
                        f[cs.id] = json!(c.card_box(cs.id, k));
                    }
                }
            }
            f
        })
        .collect();
    let stored: Vec<usize> = (0..c.frames()).map(|s| c.slot_of(s)).collect();
    // Display slots whose drawn picture differs from the slot before, as maximal runs; the rest
    // (from slot 1 on) are quiet: the same picture again.
    let (mut changing, mut quiet): (Vec<[usize; 2]>, Vec<[usize; 2]>) = (vec![], vec![]);
    let mut prev = c.draw(0);
    for k in 1..c.frames() {
        let cur = c.draw(k);
        let list = if cur.data != prev.data { &mut changing } else { &mut quiet };
        match list.last_mut() {
            Some(r) if r[1] == k => r[1] = k + 1,
            _ => list.push([k, k + 1]),
        }
        prev = cur;
    }
    let truth = json!({
        "case": c.name,
        "size": [c.w, c.h],
        "time_base": format!("1/{TIMESCALE}"),
        "keyint": c.keyint,
        "conventions": {
            "space": "media pixels: origin at the top-left corner, x right, y down",
            "pos": "display order, as `retina inspect --frame` numbers it",
            "frames": "[first, end): end is exclusive",
            "boxes": "[x, y, width, height] of what was drawn",
        },
        "stored_slot": stored,
        "per_frame": per_frame,
        "changing_runs": changing,
        "quiet_runs": quiet,
        "scene": extra,
    });
    write(&root.join("labels").join(format!("{}.json", c.name)), (serde_json::to_string(&truth)? + "\n").as_bytes())?;
    Ok(json!({"case": c.name, "input": input, "labels": format!("labels/{}.json", c.name), "size": [c.w, c.h], "frames": c.frames()}))
}

/// The roadmap's evidence request, as a file beside the sessions.
pub fn roadmap_request() -> Value {
    json!({
        "session": "portfolio-run-02",
        "action": "reverse-scroll-1",
        "window_ms_relative_to_action": [-250, 500],
        "region": "title",
        "include": ["scene_overview", "ordered_crops", "timing_gaps"],
        "budget": {"max_images": 3, "max_bytes": 750000}
    })
}

/// Writes every case of `seed` under `root`, `labels/index.json` and `request.json`.
pub fn write_set(root: &Path, seed: u64) -> Result<Value> {
    write_some(root, seed, |_| true)
}

/// [`write_set`] with the cases `keep` selects.
pub fn write_some(root: &Path, seed: u64, keep: impl Fn(&Case) -> bool) -> Result<Value> {
    let all = cases_for(seed)?;
    std::fs::create_dir_all(root.join("labels"))?;
    let mut index = vec![];
    for c in all.iter().filter(|c| keep(c)) {
        index.push(write_case(root, c)?);
    }
    write(&root.join("request.json"), (serde_json::to_string_pretty(&roadmap_request())? + "\n").as_bytes())?;
    let v = json!({"scenario": SCENARIO, "seed": seed, "cases": index});
    write(&root.join("labels").join("index.json"), (serde_json::to_string_pretty(&v)? + "\n").as_bytes())?;
    Ok(v)
}

/// `retina gen --scenario motion-rm05 --seed 1 --out DIR`: `DIR` must not exist; the set is
/// built in a private hidden directory beside it and published by one move that never replaces
/// anything (as `motion-rm03`).
pub fn generate(out: &Path, seed: u64) -> Result<Value> {
    let usage = |m: String| -> anyhow::Error { super::validate::UsageError(m).into() };
    cases_for(seed).map_err(|e| usage(format!("{e:#}")))?;
    super::rm03::publish_new(out, |stage| write_set(stage, seed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_a_permutation_within_each_group() {
        for c in cases_for(1).unwrap() {
            let n = c.frames();
            let mut seen = vec![false; n];
            for s in 0..n {
                let k = c.slot_of(s);
                assert!(k < n && !seen[k], "{} {s}", c.name);
                assert_eq!(k / c.keyint as usize, s / c.keyint as usize, "{} {s}", c.name);
                seen[k] = true;
            }
            assert!(c.ticks.windows(2).all(|w| w[1] > w[0]), "{}", c.name);
            if c.name == "bare-vfr-reorder" {
                assert!((0..n).any(|s| c.slot_of(s) != s));
            }
        }
        assert!(cases_for(2).is_err());
    }

    #[test]
    fn the_title_is_missing_only_on_its_frames() {
        let all = cases_for(1).unwrap();
        let p = all.iter().find(|c| c.name == "portfolio-run-02").unwrap();
        let at = |img: &Rgb| img.data[((TITLE_BOX[1] as usize + 10) * p.w + TITLE_BOX[0] as usize + 3) * 3];
        // The panel's left margin is flat (36); the page underneath is textured and moving.
        assert_eq!(at(&p.draw(453)), 36);
        assert_ne!(p.draw(454).data, p.draw(453).data);
        assert_eq!(at(&p.draw(457)), 36);
        assert_eq!(scroll(450), 1680);
        assert_eq!(scroll(451), 1676);
        assert_eq!(scroll(600), 1200);
        assert_eq!((LONG.offset(1650), LONG.offset(1651), LONG.page_h(720)), (3240, 3238, 3960));
    }
}
