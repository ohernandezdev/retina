//! Stage 3: the Token-Budget Compiler. Backend-independent.
//!
//! Budgeted coverage: cost-benefit greedy over Delta-Crops and context
//! keyframes, with a facility-location term for temporal coverage.

use crate::backend::{FlowBackend, VideoSource};
use crate::events::{Anomaly, Event, EventKind, FrameSummary};
use crate::profile::{tiles, ImageKind, Payload, PayloadImage, Profile};
use crate::util::Rect;
use serde_json::json;

#[derive(Clone, Debug)]
pub struct CompileOpts {
    pub budget: u32,
    pub profile: Profile,
    /// Short-event weight β_d. At 0, duration does not affect the ranking.
    pub beta_d: f64,
    pub lambda_time: f64,
    /// Do not emit or pay for the timeline.
    pub images_only: bool,
    pub pad_px: i32,
    pub context_edge: u32,
    /// Providers cap images per request, and a model does not integrate hundreds of crops.
    pub max_images: usize,
    /// Value of covering the whole reference frame once at native resolution. It is low, so
    /// tiles are bought only with budget that events and context did not need.
    pub lambda_detail: f64,
    /// Events below this saliency stay in the timeline but do not get a Delta-Crop.
    pub min_crop_saliency: f64,
}

impl CompileOpts {
    pub fn new(budget: u32, profile: Profile) -> Self {
        CompileOpts {
            budget,
            profile,
            beta_d: 1.0,
            lambda_time: 6.0,
            images_only: false,
            pad_px: 24,
            context_edge: 768,
            max_images: 40,
            lambda_detail: 2.0,
            min_crop_saliency: 1.5,
        }
    }
}

pub fn saliency(e: &Event, beta_d: f64) -> f64 {
    if e.kind == EventKind::GlobalChange {
        return 1.0;
    }
    let d = (e.t_end - e.t_start).max(1e-3);
    // One-off events keep their weight; regions that are busy all the time (duty) or that
    // switch on again and again (repeats) are scaled down.
    let novelty = (1.0 - e.recurrence as f64).powi(4) / (1.0 + e.repeats as f64 / 3.0).powi(2);
    (1.0 + e.peak_z as f64).ln() * (1.0 + beta_d * (1.0 / d).min(1.0)) * novelty
}

struct Cand {
    img: PayloadImage,
    /// (event index, coverage q).
    covers: Vec<(usize, f64)>,
    /// Time of a context frame, for temporal coverage.
    time: Option<f64>,
    /// Fixed gain: a native-resolution tile of the reference frame (static detail).
    detail: f64,
}

pub fn compile(src: &VideoSource, frames: &[FrameSummary], events: &[Event], anomalies: &[Anomaly], flow: FlowBackend, o: &CompileOpts) -> Payload {
    let (w, h) = (src.width, src.height);
    let n = frames.len().max(1) as u32;
    let dur = src.duration().max(1e-3);
    let s: Vec<f64> = events.iter().map(|e| saliency(e, o.beta_d)).collect();

    let mut payload = Payload::default();
    let mut budget = o.budget;
    if !o.images_only {
        // The timeline is always paid for first, truncated to 25 % of the budget.
        let mut keep: Vec<usize> = (0..events.len()).collect();
        keep.sort_by(|a, b| s[*b].total_cmp(&s[*a]));
        let mut truncated = false;
        loop {
            let tl = timeline(src, frames, events, &keep, anomalies, flow, o, truncated);
            let cost = (tl.to_string().len() as f64 / 3.5).ceil() as u32;
            if cost <= o.budget / 4 || keep.is_empty() {
                budget = budget.saturating_sub(cost);
                payload.tokens = cost;
                payload.timeline = Some(tl);
                break;
            }
            keep.truncate(keep.len() * 3 / 4);
            truncated = true;
        }
    }

    let ctx_scale = (o.context_edge as f64 / w.max(h) as f64).min(1.0);
    let mut cands: Vec<Cand> = vec![];
    let ctx = |frame: u32, covers: Vec<(usize, f64)>| Cand {
        img: PayloadImage::new(o.profile, frame, None, w, h, ctx_scale, ImageKind::Context, false),
        covers,
        time: Some(frame as f64 / n as f64 * dur),
        detail: 0.0,
    };
    const N_CTX: u32 = 12;
    for k in 0..N_CTX {
        let f = ((k as f64 + 0.5) * n as f64 / N_CTX as f64) as u32;
        let covers = events.iter().enumerate().filter(|(_, e)| f >= e.f_start && f < e.f_end).map(|(i, _)| (i, 0.25)).collect();
        cands.push(ctx(f.min(n - 1), covers));
    }
    for (i, e) in events.iter().enumerate() {
        // Keep the threshold at β_d = 1 so that the weight changes ranking, not the candidate set.
        if saliency(e, 1.0) < o.min_crop_saliency {
            continue;
        }
        // Under camera motion the active cells are the part of the object that differs most
        // from what was behind it, often not all of it: the margin is doubled.
        let mut roi = e.crop_bbox.pad(if e.mode == crate::backend::Mode::Moving { 2 * o.pad_px } else { o.pad_px });
        // Minimum crop size so that a tiny region keeps some surroundings.
        let (cx, cy) = roi.center();
        if roi.w() < 96 {
            roi = Rect::new(cx as i32 - 48, roi.y0, cx as i32 + 48, roi.y1);
        }
        if roi.h() < 64 {
            roi = Rect::new(roi.x0, cy as i32 - 32, roi.x1, cy as i32 + 32);
        }
        let roi = roi.clamp(w as i32, h as i32);
        if e.kind == EventKind::GlobalChange || roi.area() as f64 > 0.5 * w as f64 * h as f64 {
            cands.push(ctx(e.crop_frame.min(n - 1), vec![(i, 0.5)]));
            continue;
        }
        let mut img = PayloadImage::new(o.profile, e.crop_frame.min(n - 1), Some(roi), w, h, 1.0, ImageKind::DeltaCrop, true);
        img.event = Some(e.id);
        cands.push(Cand { img, covers: vec![(i, 1.0)], time: None, detail: 0.0 });
        cands.push(ctx(e.crop_frame.min(n - 1), vec![(i, 0.25)]));
    }

    // Static detail: the middle frame at native resolution, as tiles.
    let ts = tiles(o.profile, n / 2, w, h, ImageKind::Tile, false);
    let per_tile = o.lambda_detail / ts.len() as f64;
    cands.extend(ts.into_iter().map(|img| Cand { img, covers: vec![], time: None, detail: per_tile }));

    // Greedy: largest marginal gain per token that still fits. Two limits bind, tokens and
    // image count, so an image cheaper than budget / max_images is ranked as if it cost that:
    // otherwise the image quota fills with tiny crops while most of the budget stays unspent.
    let cost_floor = (o.budget as f64 / o.max_images as f64).max(1.0);
    const M: usize = 48;
    let tau = dur / 6.0;
    let mut tcov = vec![0f64; M];
    let mut uncovered = vec![1f64; events.len()];
    let mut taken = vec![false; cands.len()];
    let gain = |c: &Cand, tcov: &[f64], uncovered: &[f64]| -> f64 {
        let ev: f64 = c.covers.iter().map(|&(i, q)| s[i] * uncovered[i] * q).sum();
        let tm = match c.time {
            Some(t) => {
                let add: f64 = (0..M).map(|p| ((-(((p as f64 + 0.5) / M as f64 * dur - t).abs()) / tau).exp() - tcov[p]).max(0.0)).sum();
                o.lambda_time * add / M as f64
            }
            None => 0.0,
        };
        ev + tm + c.detail
    };
    let mut first = true;
    loop {
        let mut best: Option<(usize, f64)> = None;
        for (i, c) in cands.iter().enumerate() {
            // Rule: at least one context keyframe, chosen before anything else.
            if taken[i] || c.img.tokens > budget || (first && c.time.is_none()) {
                continue;
            }
            let g = gain(c, &tcov, &uncovered);
            let ratio = if first { g } else { g / (c.img.tokens as f64).max(cost_floor) };
            if g > 1e-9 && best.map(|b| ratio > b.1).unwrap_or(true) {
                best = Some((i, ratio));
            }
        }
        let Some((i, _)) = best else {
            if first {
                first = false;
                continue;
            }
            break;
        };
        first = false;
        taken[i] = true;
        let c = &cands[i];
        for &(e, q) in &c.covers {
            uncovered[e] *= 1.0 - q;
        }
        if let Some(t) = c.time {
            for (p, tc) in tcov.iter_mut().enumerate() {
                *tc = tc.max((-(((p as f64 + 0.5) / M as f64 * dur - t).abs()) / tau).exp());
            }
        }
        budget -= c.img.tokens;
        payload.push(c.img.clone());
        if payload.images.len() >= o.max_images {
            break;
        }
    }
    payload.sort();
    payload
}

fn timeline(
    src: &VideoSource,
    frames: &[FrameSummary],
    events: &[Event],
    keep: &[usize],
    anomalies: &[Anomaly],
    flow: FlowBackend,
    o: &CompileOpts,
    truncated: bool,
) -> serde_json::Value {
    use crate::backend::Mode;
    // Camera segments: runs of frames in the same mode, with mean velocity.
    let mut camera = vec![];
    let mut i = 0;
    while i < frames.len() {
        let mode = frames[i].mode;
        let mut j = i;
        let (mut sx, mut sy, mut sc) = (0f64, 0f64, 0f64);
        while j < frames.len() && frames[j].mode == mode {
            sx += frames[j].motion.tx as f64;
            sy += frames[j].motion.ty as f64;
            sc += frames[j].confidence as f64;
            j += 1;
        }
        let k = (j - i) as f64;
        let scale = src.width as f64 / crate::backend::Grid::for_source(src, &Default::default()).aw as f64;
        camera.push(match mode {
            Mode::Static => json!({"t0": r3(frames[i].pts), "t1": r3(frames[j - 1].pts), "motion": "static"}),
            Mode::Moving => json!({"t0": r3(frames[i].pts), "t1": r3(frames[j - 1].pts), "motion": "moving",
                "velocity_px_s": [r1(sx / k * scale * src.fps), r1(sy / k * scale * src.fps)], "confidence": r3(sc / k)}),
        });
        i = j;
    }
    let mut keep = keep.to_vec();
    keep.sort_unstable();
    let evs: Vec<_> = keep
        .iter()
        .map(|&i| {
            let e = &events[i];
            json!({
                "id": format!("e{}", e.id), "t_start": r3(e.t_start), "t_end": r3(e.t_end),
                "duration_ms": ((e.t_end - e.t_start) * 1000.0).round() as i64,
                "bbox_px": e.bbox.arr(), "kind": e.kind, "persistent": e.persistent,
                "motion": {"speed_px_s": r1(e.speed_px_s), "direction_deg": e.direction_deg.map(r1)},
                "peak_z": r1(e.peak_z as f64),
            })
        })
        .collect();
    json!({
        "retina": "0.1",
        "source": {"duration_s": r3(src.duration()), "fps": r3(src.fps), "width": src.width, "height": src.height, "frames_analysed": frames.len()},
        "budget": {"requested_tokens": o.budget, "profile": o.profile.name()},
        "camera": camera,
        "events": evs,
        "anomalies": anomalies,
        "notes": {"backend": "cpu", "flow_backend": flow, "truncated": truncated},
    })
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}
fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}
