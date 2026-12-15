//! Test scenes: application UI (s1, s1n), camera pan (s3), monitoring panel
//! (s4short) and gameplay capture (g1).

use super::draw::{text, text_width, Canvas, Color, NoiseBank, Shape, ValueNoise};
use super::{code, is_negative, GroundTruth, GtAnomaly, GtEvent, Question, Role, Scene, VideoMeta};
use crate::util::{Pcg64, Rect, Rgb};
use serde_json::json;

const CORNERS: [&str; 4] = ["top-left", "top-right", "bottom-left", "bottom-right"];
const NAMED: [(&str, Color); 4] = [("red", [220, 50, 50]), ("yellow", [240, 210, 40]), ("cyan", [40, 210, 230]), ("magenta", [220, 60, 200])];
const LIGHTS: [(&str, Color); 4] = [("red", [230, 40, 40]), ("amber", [240, 170, 30]), ("blue", [50, 110, 240]), ("white", [240, 240, 240])];

fn ev(id: &str, role: Role, kind: &str, f0: u32, f1: u32, fps: u32, bbox: Rect, detail: Rect, detail_h: f32, attrs: serde_json::Value) -> GtEvent {
    GtEvent {
        id: id.into(),
        role,
        kind: kind.into(),
        persistent: false,
        continuous: false,
        frames: [f0, f1],
        t_start: f0 as f64 / fps as f64,
        t_end: (f1 + 1) as f64 / fps as f64,
        bbox_px: bbox.arr(),
        detail_bbox_px: detail.arr(),
        detail_h_px: detail_h,
        track: vec![],
        speed_px_s: None,
        attrs,
    }
}

fn meta(scenario: &str, seed: u64, w: u32, h: u32, fps: u32, frames: u32) -> VideoMeta {
    VideoMeta { file: format!("{scenario}_{seed}.mp4"), width: w, height: h, fps, frames, duration_s: frames as f64 / fps as f64 }
}

fn q(id: &str, class: &str, pixel: bool, text: &str, answer: serde_json::Value, event: Option<&str>) -> Question {
    Question { id: id.into(), class: class.into(), pixel, text: text.into(), answer, event: event.map(Into::into) }
}

/// Draw `n` non-overlapping intervals of `len(i)` frames in `[lo, hi)`, at least `sep` frames apart.
fn spaced(rng: &mut Pcg64, lens: &[u32], lo: u32, hi: u32, sep: u32, taken: &mut Vec<(u32, u32)>) -> Vec<u32> {
    lens.iter()
        .map(|&len| loop {
            let f0 = lo + rng.below((hi - lo - len) as usize) as u32;
            if taken.iter().all(|&(a, b)| f0 + len + sep <= a || b + sep <= f0) {
                taken.push((f0, f0 + len));
                break f0;
            }
        })
        .collect()
}

// ───────────────────────────── s1 / s1n: application UI ─────────────────────────────

pub struct Ui {
    gt: GroundTruth,
    base: Rgb,
    strip: Rgb,
    noise: Option<NoiseBank>,
    list: Rect,
    caret: Rect,
    spinner: (i32, i32),
    buttons: Vec<(Rect, &'static str)>,
    rows: Vec<Rect>,
    badge: Rect,
    phase: (f64, f64),
    toast: Option<(u32, u32, Rect, String)>,
    flicker: Option<(u32, u32, usize, Color)>,
    badge_change: Option<(u32, String, Color)>,
    hovers: Vec<(u32, u32, usize)>,
}

pub fn ui(scenario: &str, seed: u64, noise_sigma: f64) -> Ui {
    let mut rng = Pcg64::new(seed, 0x5331);
    let (fps, frames) = (60u32, 1200u32);
    let (w, h) = (1920, 1080);
    let neg = is_negative(seed);
    let mut base = Rgb::new(w as usize, h as usize);
    let mut events = vec![];

    Canvas(&mut base).rect(Rect::new(0, 0, w, h), [30, 30, 30]);
    Canvas(&mut base).rect(Rect::new(0, 0, 360, h), [43, 43, 43]);
    text(&mut base, 20, 90, 20.0, [235, 235, 235], "Projects");
    let names = ["atlas", "beacon", "cinder", "delta", "ember", "fjord", "garnet", "harbor"];
    let rows: Vec<Rect> = (0..8).map(|i| Rect::new(8, 150 + 44 * i, 352, 186 + 44 * i)).collect();
    for (r, n) in rows.iter().zip(names) {
        text(&mut base, r.x0 + 14, r.y0 + 10, 14.0, [190, 190, 190], n);
    }
    // Static control: small text in a quiet corner of the sidebar.
    let build = format!("build {}", code(&mut rng, 6));
    let bb = text(&mut base, 24, h - 130, 12.0, [150, 150, 150], &build);
    let mut st = ev("build_id", Role::Static, "static_text", 0, frames - 1, fps, bb, bb, 12.0, json!({"text": build}));
    st.persistent = true;
    events.push(st);

    // Chart panel with a static polyline.
    let chart = Rect::new(400, 100, 1800, 560);
    Canvas(&mut base).rect(chart, [58, 63, 92]);
    let mut yv = 330.0;
    for i in 0..140 {
        yv = (yv + rng.range(-28.0, 28.0)).clamp(150.0, 510.0);
        let y = yv.round() as i32;
        Canvas(&mut base).rect(Rect::new(400 + 10 * i, y, 410 + 10 * i, y + 3), [140, 200, 255]);
    }
    let list = Rect::new(400, 600, 1100, 1000);
    Canvas(&mut base).rect(list, [36, 36, 40]);
    // The list content lives in a tall strip that scrolls through the panel.
    let row_h = 36;
    let mut strip = Rgb::new(list.w() as usize, (row_h * 24) as usize);
    Canvas(&mut strip).rect(Rect::new(0, 0, list.w(), row_h * 24), [36, 36, 40]);
    for i in 0..24 {
        let line = format!("{:03}  job-{}  {}", i * 7 + 11, code(&mut rng, 5).to_lowercase(), ["queued", "running", "done", "failed"][rng.below(4)]);
        text(&mut strip, 16, i * row_h + 11, 14.0, [170, 175, 185], &line);
    }
    let field = Rect::new(1200, 620, 1560, 664);
    Canvas(&mut base).rect(field, [50, 50, 54]);
    let tb = text(&mut base, field.x0 + 12, field.y0 + 15, 14.0, [210, 210, 210], "search");
    let caret = Rect::new(tb.x1 + 4, field.y0 + 10, tb.x1 + 6, field.y1 - 10);
    let spinner = (1700, 642);
    let buttons: Vec<(Rect, &'static str)> =
        ["Run", "Stop", "Save", "Open"].iter().enumerate().map(|(i, l)| (Rect::new(1200 + 160 * i as i32, 760, 1340 + 160 * i as i32, 800), *l)).collect();
    for (r, l) in &buttons {
        draw_button(&mut base, *r, [70, 110, 170], l);
    }
    let badge = Rect::new(1200, 860, 1380, 892);
    Canvas(&mut base).rect(badge, [60, 130, 80]);
    text(&mut base, badge.x0 + 12, badge.y0 + (badge.h() - 12) / 2, 12.0, [240, 240, 240], &format!("OK-{}", code(&mut rng, 3)));

    // Continuous distractors.
    let cont = |id: &str, kind: &str, r: Rect| {
        let mut e = ev(id, Role::Distractor, kind, 0, frames - 1, fps, r, r, r.h() as f32, json!({}));
        e.continuous = true;
        e
    };
    events.push(cont("scroll", "scrolling_list", list));
    events.push(cont("caret", "caret_blink", caret.pad(2)));
    events.push(cont("spinner", "spinner", Rect::new(spinner.0 - 20, spinner.1 - 20, spinner.0 + 20, spinner.1 + 20)));
    let phase = (rng.range(0.0, 6.28), rng.range(0.0, 6.28));
    let mut cur = cont("cursor", "cursor", Rect::new(600, 130, 1614, 550));
    cur.track = (0..frames).map(|f| cursor_box(f, fps, phase).arr()).collect();
    events.push(cur);

    // Transient events, kept apart from each other.
    let mut taken = vec![];
    let dur = *rng.pick(&[9u32, 12, 15]);
    let mut toast = None;
    let mut flicker = None;
    let mut badge_change = None;
    let mut questions = vec![];
    if !neg {
        let f0 = spaced(&mut rng, &[dur], 60, frames - 90, 30, &mut taken)[0];
        let corner = rng.below(4);
        let (tw, th, m) = (256, 48, 24);
        let r = match corner {
            0 => Rect::new(m, m, m + tw, m + th),
            1 => Rect::new(w - m - tw, m, w - m, m + th),
            2 => Rect::new(m, h - m - th, m + tw, h - m),
            _ => Rect::new(w - m - tw, h - m - th, w - m, h - m),
        };
        let txt = format!("ERR-{}", code(&mut rng, 4));
        let mut tmp = Rgb::new(w as usize, h as usize);
        let tb = text(&mut tmp, r.x0 + 16, r.y0 + (th - 12) / 2, 12.0, [255, 255, 255], &txt);
        events.push(ev("toast", Role::Target, "toast", f0, f0 + dur - 1, fps, r, tb, 12.0, json!({"text": txt, "corner": CORNERS[corner]})));
        questions.push(q("error_code", "fine_detail", true, "What was the error code shown in the message?", json!(txt), Some("toast")));
        questions.push(q("error_when", "timing", false, "At what time did the error message appear?", json!(f0 as f64 / fps as f64), Some("toast")));
        toast = Some((f0, f0 + dur - 1, r, txt));
        if rng.chance(0.5) {
            let f0 = spaced(&mut rng, &[6], 60, frames - 60, 30, &mut taken)[0];
            let (idx, (cname, col)) = (rng.below(4), NAMED[rng.below(4)]);
            let r = buttons[idx].0;
            events.push(ev(
                "button_flicker",
                Role::Target,
                "button_flicker",
                f0,
                f0 + 5,
                fps,
                r,
                r,
                r.h() as f32,
                json!({"button": buttons[idx].1, "colour": cname}),
            ));
            questions.push(q(
                "flicker_colour",
                "micro_event",
                true,
                "One button briefly changed colour. Which colour did it flash?",
                json!(cname),
                Some("button_flicker"),
            ));
            flicker = Some((f0, f0 + 5, idx, col));
        }
        let fb = 120 + rng.below((frames - 300) as usize) as u32;
        let (txt, col) = (format!("REV-{}", code(&mut rng, 4)), [150, 80, 40]);
        let mut tmp = Rgb::new(w as usize, h as usize);
        let tb = text(&mut tmp, badge.x0 + 12, badge.y0 + (badge.h() - 12) / 2, 12.0, [240, 240, 240], &txt);
        let mut e = ev("badge", Role::Target, "badge_change", fb, frames - 1, fps, badge, tb, 12.0, json!({"text": txt}));
        e.persistent = true;
        events.push(e);
        questions.push(q("badge_text", "fine_detail", true, "What does the status badge say at the end of the video?", json!(txt), Some("badge")));
        badge_change = Some((fb, txt, col));
    } else {
        questions.push(q("error_code", "fine_detail", true, "What was the error code shown in the message?", json!(null), None));
    }
    // Short distractors: two hover highlights on sidebar rows.
    let lens = [9 + rng.below(10) as u32, 9 + rng.below(10) as u32];
    let starts = spaced(&mut rng, &lens, 60, frames - 60, 30, &mut taken);
    let hovers: Vec<(u32, u32, usize)> = starts.iter().zip(lens).map(|(&f0, l)| (f0, f0 + l - 1, rng.below(8))).collect();
    for (i, &(f0, f1, row)) in hovers.iter().enumerate() {
        events.push(ev(&format!("hover{i}"), Role::Distractor, "hover", f0, f1, fps, rows[row], rows[row], rows[row].h() as f32, json!({})));
    }

    let noise = (noise_sigma > 0.0).then(|| NoiseBank::new(seed, w as usize, h as usize, noise_sigma));
    let gt = GroundTruth {
        scenario: scenario.into(),
        seed,
        negative: neg,
        camera_moving: false,
        video: meta(scenario, seed, w as u32, h as u32, fps, frames),
        events,
        anomalies: vec![],
        questions,
    };
    Ui { gt, base, strip, noise, list, caret, spinner, buttons, rows, badge, phase, toast, flicker, badge_change, hovers }
}

fn draw_button(img: &mut Rgb, r: Rect, c: Color, label: &str) {
    Canvas(img).rect(r, c);
    let cap = 14.0;
    text(img, r.x0 + (r.w() - text_width(cap, label)) / 2, r.y0 + (r.h() - cap as i32) / 2, cap, [245, 245, 245], label);
}

fn cursor_box(f: u32, fps: u32, phase: (f64, f64)) -> Rect {
    let t = f as f64 / fps as f64;
    let x = (1100.0 + 480.0 * (0.9 * t + phase.0).sin()) as i32;
    let y = (330.0 + 180.0 * (0.63 * t + phase.1).cos()) as i32;
    Rect::new(x, y, x + 14, y + 20)
}

impl Scene for Ui {
    fn gt(&self) -> &GroundTruth {
        &self.gt
    }
    fn render(&mut self, f: u32, out: &mut Rgb) -> anyhow::Result<()> {
        let fps = self.gt.video.fps;
        let t = f as f64 / fps as f64;
        out.data.copy_from_slice(&self.base.data);
        // Scrolling list.
        let off = (40.0 * t) as usize % self.strip.h;
        let lw = self.list.w() as usize;
        for y in 0..self.list.h() as usize {
            let sy = (y + off) % self.strip.h;
            let d = ((self.list.y0 as usize + y) * out.w + self.list.x0 as usize) * 3;
            out.data[d..d + lw * 3].copy_from_slice(&self.strip.data[sy * lw * 3..(sy + 1) * lw * 3]);
        }
        if ((t / 0.53) as u32) % 2 == 0 {
            Canvas(out).rect(self.caret, [230, 230, 230]);
        }
        for i in 0..8 {
            let a = i as f32 * std::f32::consts::FRAC_PI_4;
            let lit = (f / 4) % 8 == i;
            Canvas(out).shape(
                Shape::Circle,
                self.spinner.0 as f32 + 12.0 * a.cos(),
                self.spinner.1 as f32 + 12.0 * a.sin(),
                6.0,
                if lit { [240, 240, 240] } else { [95, 95, 100] },
                1.0,
            );
        }
        for &(f0, f1, row) in &self.hovers {
            if f >= f0 && f <= f1 {
                Canvas(out).rect_alpha(self.rows[row], [255, 255, 255], 0.16);
            }
        }
        if let Some((f0, f1, idx, col)) = self.flicker {
            if f >= f0 && f <= f1 {
                draw_button(out, self.buttons[idx].0, col, self.buttons[idx].1);
            }
        }
        if let Some((f0, txt, col)) = &self.badge_change {
            if f >= *f0 {
                Canvas(out).rect(self.badge, *col);
                text(out, self.badge.x0 + 12, self.badge.y0 + (self.badge.h() - 12) / 2, 12.0, [240, 240, 240], txt);
            }
        }
        if let Some((f0, f1, r, txt)) = &self.toast {
            if f >= *f0 && f <= *f1 {
                Canvas(out).rect(*r, [192, 57, 43]);
                text(out, r.x0 + 16, r.y0 + (r.h() - 12) / 2, 12.0, [255, 255, 255], txt);
            }
        }
        let c = cursor_box(f, fps, self.phase);
        Canvas(out).shape(Shape::Triangle, (c.x0 + c.x1) as f32 / 2.0, (c.y0 + c.y1) as f32 / 2.0, c.h() as f32, [255, 255, 255], 1.0);
        if let Some(n) = &self.noise {
            n.apply(out, f, 1.0);
        }
        Ok(())
    }
}

// ───────────────────────────── S3: camera pan with a fast foreground event ─────────────────────────────

pub struct Pan {
    gt: GroundTruth,
    pano: Rgb,
    view: Vec<(i32, i32)>,
    blur: usize,
    tmp: Rgb,
    noise: NoiseBank,
    mover: Option<(u32, Vec<(f32, f32)>, Shape, Color, f32, (f32, f32))>,
    marker: Option<(u32, i32, i32, Color, char)>,
    glints: Vec<(u32, u32, i32, i32)>,
}

const MARK: i32 = 56;

pub fn pan(seed: u64) -> Pan {
    let mut rng = Pcg64::new(seed, 0x5333);
    let (w, h, fps, frames) = (1920i32, 1080i32, 30u32, 450u32);
    let (pw, ph) = (8192usize, 1088usize);
    let neg = is_negative(seed);
    let vn = ValueNoise::new(seed);
    let mut pano = Rgb::new(pw, ph);
    for y in 0..ph {
        for x in 0..pw {
            let v = vn.at(x as f32, y as f32, 160.0, 5);
            let i = (y * pw + x) * 3;
            pano.data[i..i + 3].copy_from_slice(&[(60.0 + 110.0 * v) as u8, (70.0 + 120.0 * v) as u8, (90.0 + 120.0 * v) as u8]);
        }
    }
    for _ in 0..70 {
        let (bx, bw, bh) = (rng.below(pw - 300) as i32, 80 + rng.below(220) as i32, 150 + rng.below(500) as i32);
        let col = [50 + rng.below(140) as u8, 50 + rng.below(140) as u8, 50 + rng.below(140) as u8];
        Canvas(&mut pano).rect(Rect::new(bx, ph as i32 - bh, bx + bw, ph as i32), col);
        for wy in (ph as i32 - bh + 16..ph as i32 - 24).step_by(40) {
            for wx in (bx + 12..bx + bw - 20).step_by(32) {
                Canvas(&mut pano).rect(Rect::new(wx, wy, wx + 14, wy + 20), [230, 220, 150]);
            }
        }
    }
    // Landmarks: small text on a plate.
    let mut marks = vec![];
    for i in 0..8 {
        let (x, y) = (700 + 900 * i, 120 + rng.below(420) as i32);
        let txt = format!("SEC-{}", code(&mut rng, 3));
        Canvas(&mut pano).rect(Rect::new(x, y, x + 132, y + 34), [20, 20, 24]);
        let tb = text(&mut pano, x + 12, y + 10, 14.0, [235, 235, 235], &txt);
        marks.push((tb, txt));
    }

    let dir = if rng.chance(0.5) { 1.0 } else { -1.0 };
    let speed = rng.range(200.0, 400.0);
    let x0 = if dir > 0.0 { 40.0 } else { (pw as f64) - w as f64 - 60.0 };
    let blur = ((speed / fps as f64 * 0.5).round() as usize).max(1);
    let view: Vec<(i32, i32)> =
        (0..frames).map(|f| ((x0 + dir * speed * f as f64 / fps as f64).round() as i32 + rng.below(3) as i32 - 1, 4 + rng.below(3) as i32 - 1)).collect();
    let on_screen = |sx: i32, sy: i32, bw: i32, bh: i32, f: u32| -> Option<Rect> {
        let (vx, vy) = view[f as usize];
        let r = Rect::new(sx - vx - blur as i32, sy - vy, sx - vx + bw, sy - vy + bh);
        (r.x0 >= 0 && r.x1 <= w && r.y0 >= 0 && r.y1 <= h).then_some(r)
    };
    let scene_track = |sx: i32, sy: i32, bw: i32, bh: i32, from: u32| -> Vec<[i32; 4]> {
        (from..frames).map_while(|f| on_screen(sx, sy, bw, bh, f).map(|r| r.arr())).collect()
    };

    let mut events = vec![];
    let mut questions = vec![];
    // Static control: the landmark that stays fully visible longest.
    let best = marks
        .iter()
        .map(|(tb, txt)| ((0..frames).filter(|&f| on_screen(tb.x0, tb.y0, tb.w(), tb.h(), f).is_some()).collect::<Vec<_>>(), tb, txt))
        .max_by_key(|(v, _, _)| v.len())
        .unwrap();
    if let (Some(&fa), Some(&fb)) = (best.0.first(), best.0.last()) {
        let track: Vec<[i32; 4]> = (fa..=fb).map_while(|f| on_screen(best.1.x0, best.1.y0, best.1.w(), best.1.h(), f).map(|r| r.arr())).collect();
        let union = track.iter().fold(Rect::from_arr(track[0]), |a, b| a.union(&Rect::from_arr(*b)));
        let mut e = ev("landmark", Role::Static, "static_text", fa, fa + track.len() as u32 - 1, fps, union, union, 14.0, json!({"text": best.2}));
        e.track = track;
        e.persistent = true;
        events.push(e);
    }

    let mut taken = vec![];
    let (mut mover, mut marker) = (None, None);
    if !neg {
        // Mover: 300 ms (9 frames), against or across the pan.
        let f0 = spaced(&mut rng, &[9], 60, frames - 90, 20, &mut taken)[0];
        let (shape, (cname, col), size) = (*rng.pick(&Shape::ALL), NAMED[rng.below(4)], rng.range(40.0, 60.0) as f32);
        let dist = rng.range(400.0, 700.0) as f32;
        let across = rng.chance(0.5);
        let (vx, vy) = if across { (0.0, dist / 9.0 * if rng.chance(0.5) { 1.0 } else { -1.0 }) } else { (dist / 9.0 * dir as f32, 0.0) };
        let (sx, sy) = (rng.range(800.0, 1100.0) as f32 - vx * 4.5, rng.range(450.0, 630.0) as f32 - vy * 4.5);
        let path: Vec<(f32, f32)> = (0..9).map(|i| (sx + vx * i as f32, sy + vy * i as f32)).collect();
        let smear = (vx * 0.25, vy * 0.25);
        let track: Vec<[i32; 4]> = path
            .iter()
            .map(|&(x, y)| {
                let r = size / 2.0 + 1.0;
                Rect::new(
                    (x.min(x + smear.0) - r) as i32,
                    (y.min(y + smear.1) - r) as i32,
                    (x.max(x + smear.0) + r).ceil() as i32,
                    (y.max(y + smear.1) + r).ceil() as i32,
                )
                .arr()
            })
            .collect();
        let union = track.iter().fold(Rect::from_arr(track[0]), |a, b| a.union(&Rect::from_arr(*b)));
        let mut e = ev(
            "mover",
            Role::Target,
            "mover",
            f0,
            f0 + 8,
            fps,
            union,
            union,
            size,
            json!({"shape": shape.name(), "colour": cname, "direction": if across { "vertical" } else { "horizontal" }}),
        );
        e.track = track;
        e.speed_px_s = Some((dist / 9.0 * fps as f32) as f64);
        events.push(e);
        questions.push(q(
            "mover_shape",
            "micro_event",
            true,
            "A small object crossed the frame quickly. What shape was it?",
            json!(shape.name()),
            Some("mover"),
        ));
        questions.push(q("mover_colour", "micro_event", true, "What colour was the fast object?", json!(cname), Some("mover")));
        mover = Some((f0, path, shape, col, size, smear));

        // Persistent target: a marker that appears in the scene and stays.
        let fm = 60 + rng.below(240) as u32;
        let (vx0, vy0) = view[fm as usize];
        let scr_x = if dir > 0.0 { rng.range(0.55, 0.85) } else { rng.range(0.15, 0.45) } * w as f64;
        let (mx, my) = (vx0 + scr_x as i32, vy0 + 150 + rng.below(650) as i32);
        let ((cname, col), letter) = (NAMED[rng.below(4)], code(&mut rng, 1).chars().next().unwrap());
        let track = scene_track(mx, my, MARK, MARK, fm);
        if track.len() > 30 {
            let union = track.iter().fold(Rect::from_arr(track[0]), |a, b| a.union(&Rect::from_arr(*b)));
            let mut e = ev(
                "marker",
                Role::Target,
                "marker_appears",
                fm,
                fm + track.len() as u32 - 1,
                fps,
                union,
                union,
                MARK as f32,
                json!({"colour": cname, "letter": letter.to_string()}),
            );
            e.track = track;
            e.persistent = true;
            events.push(e);
            questions.push(q(
                "marker_colour",
                "fine_detail",
                true,
                "A square marker appeared in the scene and stayed. What colour is it?",
                json!(cname),
                Some("marker"),
            ));
            marker = Some((fm, mx, my, col, letter));
        }
    } else {
        questions.push(q("mover_shape", "micro_event", true, "A small object crossed the frame quickly. What shape was it?", json!(null), None));
    }
    // Short distractors: two dim glints fixed to the scene.
    let lens = [3 + rng.below(4) as u32, 3 + rng.below(4) as u32];
    let starts = spaced(&mut rng, &lens, 30, frames - 30, 20, &mut taken);
    let mut glints = vec![];
    for (i, (&f0, l)) in starts.iter().zip(lens).enumerate() {
        let (vx0, vy0) = view[f0 as usize];
        let (gx, gy) = (vx0 + 300 + rng.below(1300) as i32, vy0 + 150 + rng.below(700) as i32);
        let track: Vec<[i32; 4]> = (f0..f0 + l).filter_map(|f| on_screen(gx, gy, 24, 24, f).map(|r| r.arr())).collect();
        if track.len() == l as usize {
            let union = track.iter().fold(Rect::from_arr(track[0]), |a, b| a.union(&Rect::from_arr(*b)));
            let mut e = ev(&format!("glint{i}"), Role::Distractor, "glint", f0, f0 + l - 1, fps, union, union, 24.0, json!({}));
            e.track = track;
            events.push(e);
            glints.push((f0, f0 + l - 1, gx, gy));
        }
    }
    questions.push(q("pan_direction", "camera", false, "In which direction did the camera pan?", json!(if dir > 0.0 { "right" } else { "left" }), None));
    let gt = GroundTruth {
        scenario: "s3".into(),
        seed,
        negative: neg,
        camera_moving: true,
        video: meta("s3", seed, w as u32, h as u32, fps, frames),
        events,
        anomalies: vec![],
        questions,
    };
    Pan { gt, pano, view, blur, tmp: Rgb::new(w as usize + blur, h as usize), noise: NoiseBank::new(seed, w as usize, h as usize, 2.0), mover, marker, glints }
}

impl Scene for Pan {
    fn gt(&self) -> &GroundTruth {
        &self.gt
    }
    fn render(&mut self, f: u32, out: &mut Rgb) -> anyhow::Result<()> {
        let (vx, vy) = self.view[f as usize];
        let (tw, w, l) = (self.tmp.w, out.w, self.blur);
        for y in 0..out.h {
            let s = ((y + vy as usize) * self.pano.w + vx as usize) * 3;
            self.tmp.data[y * tw * 3..(y + 1) * tw * 3].copy_from_slice(&self.pano.data[s..s + tw * 3]);
        }
        // Scene-fixed overlays go in before the blur, so they smear like the scene.
        if let Some((f0, mx, my, col, letter)) = self.marker {
            if f >= f0 {
                let r = Rect::new(mx - vx, my - vy, mx - vx + MARK, my - vy + MARK);
                Canvas(&mut self.tmp).rect(r, col);
                text(&mut self.tmp, r.x0 + 16, r.y0 + 14, 28.0, [15, 15, 15], &letter.to_string());
            }
        }
        for &(f0, f1, gx, gy) in &self.glints {
            if f >= f0 && f <= f1 {
                Canvas(&mut self.tmp).shape(Shape::Circle, (gx - vx + 12) as f32, (gy - vy + 12) as f32, 22.0, [255, 255, 255], 0.3);
            }
        }
        // Horizontal box blur of length `l` (motion blur proportional to pan speed).
        for y in 0..out.h {
            let src = &self.tmp.data[y * tw * 3..(y + 1) * tw * 3];
            let dst = &mut out.data[y * w * 3..(y + 1) * w * 3];
            let mut acc = [0u32; 3];
            for x in 0..l {
                for c in 0..3 {
                    acc[c] += src[x * 3 + c] as u32;
                }
            }
            for x in 0..w {
                for c in 0..3 {
                    dst[x * 3 + c] = (acc[c] / l as u32) as u8;
                    acc[c] = acc[c] + src[(x + l) * 3 + c] as u32 - src[x * 3 + c] as u32;
                }
            }
        }
        if let Some((f0, path, shape, col, size, smear)) = &self.mover {
            if f >= *f0 && ((f - f0) as usize) < path.len() {
                let (x, y) = path[(f - f0) as usize];
                for i in 0..6 {
                    let a = i as f32 / 5.0;
                    Canvas(out).shape(*shape, x + smear.0 * a, y + smear.1 * a, *size, *col, 1.0 / (6 - i) as f32);
                }
            }
        }
        self.noise.apply(out, f, 1.0);
        Ok(())
    }
}

// ───────────────────────────── s4short: mostly static monitoring scene ─────────────────────────────

pub struct Monitor {
    gt: GroundTruth,
    base: Rgb,
    noise: NoiseBank,
    drift_phase: f64,
    light: Option<(u32, u32, Color)>,
    object: Option<(u32, u32, Shape, Color, (f32, f32))>,
    sign: Option<(u32, u32, String)>,
    indicator: Option<(u32, Color)>,
    lamps: Vec<(u32, u32)>,
}

const LIGHT: (f32, f32) = (500.0, 300.0);
const SIGN: Rect = Rect { x0: 1100, y0: 200, x1: 1400, y1: 270 };
const INDICATOR: Rect = Rect { x0: 700, y0: 282, x1: 736, y1: 318 };
const LED: Rect = Rect { x0: 300, y0: 296, x1: 308, y1: 304 };
const LAMP: Rect = Rect { x0: 200, y0: 600, x1: 560, y1: 900 };

fn sign_text(img: &mut Rgb, s: &str) -> Rect {
    Canvas(img).rect(SIGN, [24, 28, 36]);
    text(img, SIGN.x0 + 24, SIGN.y0 + 28, 14.0, [240, 230, 120], s)
}

pub fn monitor(seed: u64) -> Monitor {
    let mut rng = Pcg64::new(seed, 0x5334);
    let (w, h, fps) = (1920i32, 1080i32, 30u32);
    let frames = 20 * fps;
    let scenario = "s4short";
    let neg = is_negative(seed);
    let vn = ValueNoise::new(seed);
    let mut base = Rgb::new(w as usize, h as usize);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let v = vn.at(x as f32, y as f32, 220.0, 3);
            let i = (y * w as usize + x) * 3;
            base.data[i..i + 3].copy_from_slice(&[(46.0 + 40.0 * v) as u8, (50.0 + 40.0 * v) as u8, (56.0 + 44.0 * v) as u8]);
        }
    }
    Canvas(&mut base).rect(Rect::new(160, 180, 1760, 440), [38, 40, 46]);
    Canvas(&mut base).rect(Rect::new(860, 480, 1760, 940), [34, 36, 40]);
    Canvas(&mut base).rect(LAMP, [70, 72, 64]);
    Canvas(&mut base).shape(Shape::Circle, LIGHT.0, LIGHT.1, 40.0, [40, 180, 70], 1.0);
    Canvas(&mut base).rect(INDICATOR, [90, 90, 90]);
    Canvas(&mut base).rect(LED, [40, 40, 40]);
    sign_text(&mut base, "READY");
    let label = format!("UNIT {}", code(&mut rng, 6));
    let lb = text(&mut base, 1500, 980, 12.0, [170, 170, 170], &label);

    let mut events = vec![];
    let mut questions = vec![];
    let mut st = ev("wall_label", Role::Static, "static_text", 0, frames - 1, fps, lb, lb, 12.0, json!({"text": label}));
    st.persistent = true;
    events.push(st);
    let mut led = ev("led", Role::Distractor, "led_blink", 0, frames - 1, fps, LED.pad(4), LED.pad(4), 8.0, json!({}));
    led.continuous = true;
    events.push(led);

    let sep = fps;
    let (lo, hi) = (frames / 60 + 15, frames - frames / 40 - 15);
    let len = |rng: &mut Pcg64| 15 + rng.below(31) as u32;
    let mut taken = vec![];
    let (mut light, mut object, mut sign, mut indicator) = (None, None, None, None);
    if !neg {
        let lens = [len(&mut rng), len(&mut rng), len(&mut rng)];
        let starts = spaced(&mut rng, &lens, lo, hi, sep, &mut taken);
        let (cname, col) = LIGHTS[rng.below(4)];
        let lr = Rect::new(LIGHT.0 as i32 - 20, LIGHT.1 as i32 - 20, LIGHT.0 as i32 + 20, LIGHT.1 as i32 + 20);
        events.push(ev("light", Role::Target, "status_light", starts[0], starts[0] + lens[0] - 1, fps, lr, lr, 40.0, json!({"colour": cname})));
        questions.push(q(
            "light_colour",
            "micro_event",
            true,
            "The status light briefly changed colour. Which colour did it show?",
            json!(cname),
            Some("light"),
        ));
        light = Some((starts[0], starts[0] + lens[0] - 1, col));

        let (shape, (oname, ocol)) = (*rng.pick(&Shape::ALL), NAMED[rng.below(4)]);
        let (ox, oy) = (rng.range(940.0, 1680.0) as f32, rng.range(540.0, 880.0) as f32);
        let or = Rect::new(ox as i32 - 21, oy as i32 - 21, ox as i32 + 21, oy as i32 + 21);
        events.push(ev(
            "object",
            Role::Target,
            "object_appears",
            starts[1],
            starts[1] + lens[1] - 1,
            fps,
            or,
            or,
            40.0,
            json!({"shape": shape.name(), "colour": oname}),
        ));
        questions.push(q("object_shape", "micro_event", true, "A small object appeared briefly. What shape was it?", json!(shape.name()), Some("object")));
        object = Some((starts[1], starts[1] + lens[1] - 1, shape, ocol, (ox, oy)));

        let sc = code(&mut rng, 5);
        let mut tmp = Rgb::new(w as usize, h as usize);
        let tb = sign_text(&mut tmp, &sc);
        events.push(ev("sign", Role::Target, "sign_code", starts[2], starts[2] + lens[2] - 1, fps, SIGN, tb, 14.0, json!({"text": sc})));
        questions
            .insert(0, q("sign_code", "fine_detail", true, "The sign briefly showed a code instead of READY. What was the code?", json!(sc), Some("sign")));
        sign = Some((starts[2], starts[2] + lens[2] - 1, sc));

        let fi = lo + rng.below((hi - lo) as usize) as u32;
        let (iname, icol) = LIGHTS[rng.below(4)];
        let mut e = ev("indicator", Role::Target, "indicator_change", fi, frames - 1, fps, INDICATOR, INDICATOR, 36.0, json!({"colour": iname}));
        e.persistent = true;
        events.push(e);
        questions.push(q(
            "indicator_colour",
            "fine_detail",
            true,
            "What colour is the square panel indicator at the end of the video?",
            json!(iname),
            Some("indicator"),
        ));
        indicator = Some((fi, icol));
        questions.push(q("event_count", "counting", false, "How many brief events occurred?", json!(3), None));
    } else {
        questions.push(q("sign_code", "fine_detail", true, "The sign briefly showed a code instead of READY. What was the code?", json!(null), None));
    }
    // Short distractors with the same duration range as the targets: lamp flickers.
    let lens = [len(&mut rng), len(&mut rng), len(&mut rng)];
    let starts = spaced(&mut rng, &lens, lo, hi, sep / 3, &mut taken);
    let lamps: Vec<(u32, u32)> = starts.iter().zip(lens).map(|(&a, l)| (a, a + l - 1)).collect();
    for (i, &(a, b)) in lamps.iter().enumerate() {
        events.push(ev(&format!("lamp{i}"), Role::Distractor, "lamp_flicker", a, b, fps, LAMP, LAMP, LAMP.h() as f32, json!({})));
    }
    let gt = GroundTruth {
        scenario: scenario.into(),
        seed,
        negative: neg,
        camera_moving: false,
        video: meta(scenario, seed, w as u32, h as u32, fps, frames),
        events,
        anomalies: vec![],
        questions,
    };
    Monitor { gt, base, noise: NoiseBank::new(seed, w as usize, h as usize, 2.0), drift_phase: rng.range(0.0, 6.28), light, object, sign, indicator, lamps }
}

impl Scene for Monitor {
    fn gt(&self) -> &GroundTruth {
        &self.gt
    }
    fn render(&mut self, f: u32, out: &mut Rgb) -> anyhow::Result<()> {
        let fps = self.gt.video.fps;
        out.data.copy_from_slice(&self.base.data);
        if (f % fps) < fps / 2 {
            Canvas(out).rect(LED, [250, 60, 60]);
        }
        let on = |a: u32, b: u32| f >= a && f <= b;
        if let Some((a, b, col)) = self.light {
            if on(a, b) {
                Canvas(out).shape(Shape::Circle, LIGHT.0, LIGHT.1, 40.0, col, 1.0);
            }
        }
        if let Some((a, b, shape, col, (x, y))) = self.object {
            if on(a, b) {
                Canvas(out).shape(shape, x, y, 40.0, col, 1.0);
            }
        }
        if let Some((a, b, s)) = &self.sign {
            if on(*a, *b) {
                sign_text(out, s);
            }
        }
        if let Some((a, col)) = self.indicator {
            if f >= a {
                Canvas(out).rect(INDICATOR, col);
            }
        }
        for &(a, b) in &self.lamps {
            if on(a, b) {
                Canvas(out).brighten(LAMP, 10);
            }
        }
        // Slow global brightness drift of ±5 % over the clip.
        let gain = 1.0 + 0.05 * (std::f64::consts::TAU * f as f64 / self.gt.video.frames as f64 + self.drift_phase).sin();
        self.noise.apply(out, f, gain as f32);
        Ok(())
    }
}

// ───────────────────────────── G1: gameplay capture ─────────────────────────────

const KEY: Color = [255, 0, 254];
const GROUND: i32 = 800;
const PROPS: [(&str, i32, i32); 4] = [("crate", 64, 64), ("barrel", 56, 80), ("tree", 96, 160), ("signpost", 48, 96)];

/// Draw a prop standing on the ground at scene x; `mono` paints its silhouette in one colour.
fn draw_prop(img: &mut Rgb, kind: usize, x: i32, mono: Option<Color>) -> Rect {
    let (_, pw, ph) = PROPS[kind];
    let r = Rect::new(x, GROUND - ph, x + pw, GROUND);
    let c = |col: Color| mono.unwrap_or(col);
    let mut cv = Canvas(img);
    match kind {
        0 => {
            cv.rect(r, c([150, 100, 50]));
            cv.rect(Rect::new(r.x0 + 6, r.y0 + 6, r.x1 - 6, r.y1 - 6), c([180, 125, 65]));
            cv.rect(Rect::new(r.x0 + 28, r.y0, r.x0 + 36, r.y1), c([120, 80, 40]));
        }
        1 => {
            cv.rect(r, c([150, 50, 40]));
            cv.rect(Rect::new(r.x0, r.y0 + 16, r.x1, r.y0 + 24), c([90, 90, 95]));
            cv.rect(Rect::new(r.x0, r.y1 - 24, r.x1, r.y1 - 16), c([90, 90, 95]));
        }
        2 => {
            cv.rect(Rect::new(r.x0 + 38, r.y0 + 90, r.x0 + 58, r.y1), c([95, 65, 40]));
            cv.shape(Shape::Circle, r.x0 as f32 + 48.0, r.y0 as f32 + 52.0, 96.0, c([40, 140, 60]), 1.0);
        }
        _ => {
            cv.rect(Rect::new(r.x0 + 20, r.y0 + 36, r.x0 + 28, r.y1), c([110, 80, 50]));
            cv.rect(Rect::new(r.x0, r.y0, r.x1, r.y0 + 36), c([225, 205, 130]));
            cv.rect(Rect::new(r.x0 + 8, r.y0 + 14, r.x1 - 8, r.y0 + 20), c([60, 50, 40]));
        }
    }
    r
}

pub struct Gameplay {
    gt: GroundTruth,
    far: Rgb,
    near: Rgb,
    cam: Vec<i32>,
    src_map: Vec<u32>,
    version: String,
    flash: Option<(u32, u32, Rect, String)>,
    magenta: Option<(u32, u32, usize, i32)>,
    popin: Option<(u32, usize, i32)>,
    sparkles: Vec<(u32, u32, i32, i32)>,
}

pub fn gameplay(seed: u64) -> Gameplay {
    let mut rng = Pcg64::new(seed, 0x4731);
    let (w, h, fps, frames) = (1920i32, 1080i32, 60u32, 1200u32);
    let neg = is_negative(seed);
    // Camera: 600 ± 300 px/s, integer positions.
    let phi = rng.range(0.0, 6.28);
    let cam: Vec<i32> = (0..frames)
        .map(|f| {
            let t = f as f64 / fps as f64;
            (600.0 * t - 300.0 * 7.0 / std::f64::consts::TAU * ((std::f64::consts::TAU * t / 7.0 + phi).cos() - phi.cos())).round() as i32
        })
        .collect();
    let nw = (*cam.last().unwrap() + w + 64) as usize;
    let fw = (nw as f64 * 0.3) as usize + w as usize + 64;
    let vn = ValueNoise::new(seed);

    // Far layer: sky, two mountain ridges, clouds. Scrolls at 0.3×.
    let mut far = Rgb::new(fw, h as usize);
    let ridge: Vec<(f32, f32)> = (0..fw).map(|x| (430.0 + 260.0 * vn.at(x as f32, 0.0, 700.0, 4), 600.0 + 150.0 * vn.at(x as f32, 77.0, 400.0, 4))).collect();
    for y in 0..h as usize {
        for x in 0..fw {
            let n = vn.at(x as f32, y as f32, 90.0, 4);
            let cloud = vn.at(x as f32, y as f32 * 2.5, 260.0, 4);
            let yf = y as f32;
            let px: [f32; 3] = if yf > ridge[x].1 {
                [60.0 + 50.0 * n, 95.0 + 60.0 * n, 80.0 + 40.0 * n]
            } else if yf > ridge[x].0 {
                [95.0 + 55.0 * n, 110.0 + 55.0 * n, 150.0 + 50.0 * n]
            } else {
                let g = yf / 700.0;
                let c = ((cloud - 0.55) * 6.0).clamp(0.0, 1.0);
                [100.0 + 80.0 * g + 70.0 * c, 155.0 + 60.0 * g + 40.0 * c, 235.0 + 10.0 * c]
            };
            let i = (y * fw + x) * 3;
            far.data[i..i + 3].copy_from_slice(&[px[0] as u8, px[1] as u8, px[2].min(255.0) as u8]);
        }
    }
    // Near layer: ground, platforms, props. Key colour is transparent.
    let mut near = Rgb::new(nw, h as usize);
    Canvas(&mut near).rect(Rect::new(0, 0, nw as i32, h), KEY);
    for y in GROUND as usize..h as usize {
        for x in 0..nw {
            let n = vn.at(x as f32, y as f32, 48.0, 3);
            let tile = if (x / 64 + y / 64) % 2 == 0 { 14.0 } else { 0.0 };
            let top = if y < GROUND as usize + 18 { [70.0, 160.0, 70.0] } else { [120.0, 85.0, 55.0] };
            let i = (y * nw + x) * 3;
            near.data[i..i + 3].copy_from_slice(&[(top[0] + 40.0 * n + tile) as u8, (top[1] + 40.0 * n + tile) as u8, (top[2] + 30.0 * n + tile) as u8]);
        }
    }
    let mut props: Vec<(usize, i32)> = vec![];
    let mut x = 500;
    while x < nw as i32 - 400 {
        if rng.chance(0.35) {
            let (pw, py) = (160 + rng.below(200) as i32, 520 + rng.below(160) as i32);
            Canvas(&mut near).rect(Rect::new(x, py, x + pw, py + 28), [110, 100, 120]);
            Canvas(&mut near).rect(Rect::new(x, py, x + pw, py + 6), [170, 160, 185]);
        } else {
            let kind = rng.below(4);
            draw_prop(&mut near, kind, x, None);
            props.push((kind, x));
        }
        x += 350 + rng.below(350) as i32;
    }

    // Micro-stutter: display repeats one frame, then jumps to where the game is.
    let mut taken: Vec<(u32, u32)> = vec![];
    let mut src_map: Vec<u32> = (0..frames).collect();
    let mut anomalies = vec![];
    if rng.chance(0.5) {
        let n = 3 + rng.below(4) as u32;
        let f0 = spaced(&mut rng, &[n], 120, frames - 120, 40, &mut taken)[0];
        for f in f0..f0 + n {
            src_map[f as usize] = f0 - 1;
        }
        anomalies.push(GtAnomaly { kind: "frame_repeat".into(), frames: [f0, f0 + n - 1], t_start: f0 as f64 / fps as f64 });
    }
    let scr = |sx: i32, kind: usize, f: u32| -> Option<Rect> {
        let (_, pw, ph) = PROPS[kind];
        let c = cam[src_map[f as usize] as usize];
        let r = Rect::new(sx - c, GROUND - ph, sx - c + pw, GROUND);
        (r.x0 >= 0 && r.x1 <= w).then_some(r)
    };

    let mut events = vec![];
    let mut questions = vec![];
    let version = format!("v0.9.3-{}", code(&mut rng, 4));
    let vplate = Rect::new(w - 220, h - 44, w - 12, h - 12);
    let mut tmp = Rgb::new(w as usize, h as usize);
    let vb = text(&mut tmp, vplate.x0 + 12, vplate.y0 + 10, 12.0, [200, 200, 200], &version);
    let mut st = ev("version", Role::Static, "static_text", 0, frames - 1, fps, vplate, vb, 12.0, json!({"text": version}));
    st.persistent = true;
    events.push(st);
    let cont = |id: &str, kind: &str, r: Rect| {
        let mut e = ev(id, Role::Distractor, kind, 0, frames - 1, fps, r, r, r.h() as f32, json!({}));
        e.continuous = true;
        e
    };
    events.push(cont("player", "player_sprite", Rect::new(552, GROUND - 104, 616, GROUND)));
    events.push(cont("score", "hud_score", Rect::new(24, 12, 330, 44)));

    let (mut flash, mut magenta, mut popin) = (None, None, None);
    if !neg {
        let len = *rng.pick(&[6u32, 9, 12, 15]);
        let f0 = spaced(&mut rng, &[len], 90, frames - 90, 30, &mut taken)[0];
        let corner = rng.below(4);
        let (pw, ph) = (180, 30);
        let r = match corner {
            0 => Rect::new(24, 72, 24 + pw, 72 + ph),
            1 => Rect::new(w - 24 - pw, 72, w - 24, 72 + ph),
            2 => Rect::new(24, h - 110, 24 + pw, h - 110 + ph),
            _ => Rect::new(w - 24 - pw, h - 110, w - 24, h - 110 + ph),
        };
        let txt = format!("ERR-{}", code(&mut rng, 4));
        let tb = text(&mut tmp, r.x0 + 14, r.y0 + 9, 12.0, [255, 80, 80], &txt);
        events.push(ev("flash_error", Role::Target, "flash_ui_error", f0, f0 + len - 1, fps, r, tb, 12.0, json!({"text": txt, "corner": CORNERS[corner]})));
        questions.push(q("error_code", "fine_detail", true, "A small red error text flashed on screen. What was the code?", json!(txt), Some("flash_error")));
        flash = Some((f0, f0 + len - 1, r, txt));

        if rng.chance(0.5) {
            // Missing texture: a prop turns magenta for 2–4 frames while fully on screen.
            let len = 2 + rng.below(3) as u32;
            let f0 = spaced(&mut rng, &[len], 90, frames - 90, 30, &mut taken)[0];
            let vis: Vec<&(usize, i32)> = props.iter().filter(|p| (f0..f0 + len).all(|f| scr(p.1, p.0, f).is_some())).collect();
            if !vis.is_empty() {
                let &&(kind, sx) = rng.pick(&vis);
                let track: Vec<[i32; 4]> = (f0..f0 + len).map(|f| scr(sx, kind, f).unwrap().arr()).collect();
                let union = track.iter().fold(Rect::from_arr(track[0]), |a, b| a.union(&Rect::from_arr(*b)));
                let mut e = ev(
                    "missing_texture",
                    Role::Target,
                    "missing_texture",
                    f0,
                    f0 + len - 1,
                    fps,
                    union,
                    union,
                    PROPS[kind].2 as f32,
                    json!({"prop": PROPS[kind].0}),
                );
                e.track = track;
                events.push(e);
                questions.push(q(
                    "magenta_prop",
                    "micro_event",
                    true,
                    "One scene object flashed solid magenta for a moment. Which object was it?",
                    json!(PROPS[kind].0),
                    Some("missing_texture"),
                ));
                magenta = Some((f0, f0 + len - 1, kind, sx));
            }
        }
        if rng.chance(0.5) {
            // Pop-in: a prop appears in mid-screen and then scrolls with the world.
            let f0 = spaced(&mut rng, &[1], 90, frames - 240, 30, &mut taken)[0];
            let kind = rng.below(4);
            let spot = (0..60).map(|_| cam[f0 as usize] + (rng.range(0.45, 0.75) * w as f64) as i32).find(|&sx| props.iter().all(|p| (p.1 - sx).abs() > 180));
            if let Some(sx) = spot {
                let track: Vec<[i32; 4]> = (f0..frames).map_while(|f| scr(sx, kind, f).map(|r| r.arr())).collect();
                let union = track.iter().fold(Rect::from_arr(track[0]), |a, b| a.union(&Rect::from_arr(*b)));
                let mut e = ev(
                    "pop_in",
                    Role::Target,
                    "pop_in",
                    f0,
                    f0 + track.len() as u32 - 1,
                    fps,
                    union,
                    union,
                    PROPS[kind].2 as f32,
                    json!({"prop": PROPS[kind].0}),
                );
                e.track = track;
                e.persistent = true;
                events.push(e);
                questions.push(q(
                    "popin_prop",
                    "micro_event",
                    true,
                    "One object popped into the scene instead of scrolling in. Which object was it?",
                    json!(PROPS[kind].0),
                    Some("pop_in"),
                ));
                popin = Some((f0, kind, sx));
            }
        }
    } else {
        questions.push(q("error_code", "fine_detail", true, "A small red error text flashed on screen. What was the code?", json!(null), None));
    }
    // Short distractors: coin sparkles fixed to the scene.
    let starts = spaced(&mut rng, &[6, 6, 6], 60, frames - 60, 30, &mut taken);
    let mut sparkles = vec![];
    for (i, &f0) in starts.iter().enumerate() {
        let (sx, sy) = (cam[f0 as usize] + 300 + rng.below(1200) as i32, 420 + rng.below(300) as i32);
        let track: Vec<[i32; 4]> = (f0..f0 + 6)
            .map(|f| Rect::new(sx - cam[f as usize] - 14, sy - 14, sx - cam[f as usize] + 14, sy + 14))
            .filter(|r| r.x0 >= 0 && r.x1 <= w)
            .map(|r| r.arr())
            .collect();
        if track.len() == 6 {
            let union = track.iter().fold(Rect::from_arr(track[0]), |a, b| a.union(&Rect::from_arr(*b)));
            let mut e = ev(&format!("sparkle{i}"), Role::Distractor, "sparkle", f0, f0 + 5, fps, union, union, 28.0, json!({}));
            e.track = track;
            events.push(e);
            sparkles.push((f0, f0 + 5, sx, sy));
        }
    }
    let gt = GroundTruth {
        scenario: "g1".into(),
        seed,
        negative: neg,
        camera_moving: true,
        video: meta("g1", seed, w as u32, h as u32, fps, frames),
        events,
        anomalies,
        questions,
    };
    Gameplay { gt, far, near, cam, src_map, version, flash, magenta, popin, sparkles }
}

impl Scene for Gameplay {
    fn gt(&self) -> &GroundTruth {
        &self.gt
    }
    fn render(&mut self, display: u32, out: &mut Rgb) -> anyhow::Result<()> {
        // During a stutter the display repeats an earlier game frame; overlays are game state too.
        let f = self.src_map[display as usize];
        let (w, h) = (out.w, out.h);
        let nx = self.cam[f as usize] as usize;
        let fx = (self.cam[f as usize] as f64 * 0.3) as usize;
        for y in 0..h {
            let dst = &mut out.data[y * w * 3..(y + 1) * w * 3];
            let n = &self.near.data[(y * self.near.w + nx) * 3..(y * self.near.w + nx + w) * 3];
            if y >= GROUND as usize {
                dst.copy_from_slice(n);
                continue;
            }
            let fr = &self.far.data[(y * self.far.w + fx) * 3..(y * self.far.w + fx + w) * 3];
            dst.copy_from_slice(fr);
            if y >= 300 {
                for (d, s) in dst.chunks_exact_mut(3).zip(n.chunks_exact(3)) {
                    if s != KEY {
                        d.copy_from_slice(s);
                    }
                }
            }
        }
        let cam = self.cam[f as usize];
        if let Some((f0, kind, sx)) = self.popin {
            if f >= f0 {
                draw_prop(out, kind, sx - cam, None);
            }
        }
        if let Some((f0, f1, kind, sx)) = self.magenta {
            if f >= f0 && f <= f1 {
                draw_prop(out, kind, sx - cam, Some([255, 0, 255]));
            }
        }
        for &(f0, f1, sx, sy) in &self.sparkles {
            if f >= f0 && f <= f1 {
                Canvas(out).shape(Shape::Diamond, (sx - cam) as f32, sy as f32, 26.0, [255, 245, 150], 1.0);
            }
        }
        // Player sprite: body, head, two legs that alternate every 6 frames.
        let step = (f / 6) % 2 == 0;
        let mut cv = Canvas(out);
        cv.rect(Rect::new(560, GROUND - 80, 608, GROUND - 24), [230, 230, 240]);
        cv.rect(Rect::new(568, GROUND - 104, 600, GROUND - 80), [240, 200, 170]);
        cv.rect(Rect::new(if step { 556 } else { 572 }, GROUND - 24, if step { 572 } else { 588 }, GROUND), [50, 60, 140]);
        cv.rect(Rect::new(if step { 596 } else { 584 }, GROUND - 24, if step { 612 } else { 600 }, GROUND), [50, 60, 140]);
        // Opaque screen-space HUD.
        cv.rect(Rect::new(0, 0, w as i32, 56), [20, 20, 28]);
        cv.rect(Rect::new(w as i32 - 340, 18, w as i32 - 40, 38), [70, 30, 30]);
        cv.rect(Rect::new(w as i32 - 340, 18, w as i32 - 130, 38), [210, 60, 60]);
        cv.rect(Rect::new(w as i32 - 220, h as i32 - 44, w as i32 - 12, h as i32 - 12), [20, 20, 28]);
        text(out, 28, 20, 16.0, [240, 240, 240], &format!("SCORE {:06}", (f / 30) * 10));
        text(out, w as i32 - 208, h as i32 - 34, 12.0, [200, 200, 200], &self.version);
        if let Some((f0, f1, r, txt)) = &self.flash {
            if f >= *f0 && f <= *f1 {
                Canvas(out).rect(*r, [18, 18, 22]);
                text(out, r.x0 + 14, r.y0 + 9, 12.0, [255, 80, 80], txt);
            }
        }
        Ok(())
    }
}
