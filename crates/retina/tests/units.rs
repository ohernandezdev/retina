//! Unit tests of the backend-independent parts: cost profiles, geometry, the compiler.

use retina::backend::{FlowBackend, Mode, Similarity, VideoSource};
use retina::compiler::{compile, saliency, CompileOpts};
use retina::events::{Event, EventKind, FrameSummary};
use retina::fast::uniform;
use retina::profile::{tiles, ImageKind, PayloadImage, Profile};
use retina::util::{Pcg64, Rect, Rgb};

#[test]
fn rng_is_reproducible_and_seed_sensitive() {
    let (mut a, mut b, mut c) = (Pcg64::new(7, 1), Pcg64::new(7, 1), Pcg64::new(8, 1));
    let (xa, xb, xc): (Vec<u64>, Vec<u64>, Vec<u64>) =
        ((0..8).map(|_| a.next_u64()).collect(), (0..8).map(|_| b.next_u64()).collect(), (0..8).map(|_| c.next_u64()).collect());
    assert_eq!(xa, xb);
    assert_ne!(xa, xc);
    let mut r = Pcg64::new(1, 2);
    let mean = (0..20000).map(|_| r.f64()).sum::<f64>() / 20000.0;
    assert!((mean - 0.5).abs() < 0.01, "uniform mean {mean}");
    let g: Vec<f64> = (0..20000).map(|_| r.gauss()).collect();
    let var = g.iter().map(|x| x * x).sum::<f64>() / g.len() as f64;
    assert!((var - 1.0).abs() < 0.05, "gauss variance {var}");
}

#[test]
fn rect_geometry() {
    let (a, b) = (Rect::new(0, 0, 10, 10), Rect::new(5, 5, 15, 15));
    assert!((a.iou(&b) - 25.0 / 175.0).abs() < 1e-9);
    assert_eq!(a.contains_frac(&Rect::new(2, 2, 4, 4)), 1.0);
    assert_eq!(a.contains_frac(&Rect::new(8, 0, 12, 10)), 0.5);
    assert_eq!(a.gap(&Rect::new(13, 0, 20, 5)), 3);
    assert_eq!(a.pad(4).clamp(12, 12), Rect::new(0, 0, 12, 12));
}

/// The `qwen4` profile reproduces token counts measured on a Qwen4 server
/// (usage.prompt_tokens with the image minus the same request without it).
#[test]
fn qwen4_profile_matches_the_measured_server_costs() {
    for ((w, h), tokens) in [
        ((448, 448), 198),
        ((1920, 1080), 2042),
        ((2880, 1620), 4592),
        ((1568, 882), 1374),
        ((1024, 576), 578),
        ((768, 432), 338),
        ((384, 216), 86),
        ((980, 980), 963),
        ((2000, 300), 560),
        ((300, 2000), 560),
        ((96, 64), 72),
        ((228, 78), 72),
        ((16, 16), 66),
        ((224, 224), 66),
    ] {
        assert_eq!(Profile::Qwen4.deliver(w, h).2, tokens, "{w}x{h}");
    }
    // Nothing is downscaled: a 12 px glyph in a whole 1080p frame stays 12 px.
    assert_eq!(PayloadImage::new(Profile::Qwen4, 0, None, 1920, 1080, 1.0, ImageKind::Uniform, false).scale, 1.0);
    assert_eq!(Profile::parse("qwen4"), Some(Profile::Qwen4));
    assert!(!Profile::ALL.contains(&Profile::Qwen4), "the three stylised profiles exclude Qwen4");
}

#[test]
fn cost_profiles_follow_their_rules() {
    // Pixel: downscale to 1568 on the long edge, then ⌈w·h/750⌉.
    assert_eq!(Profile::Pixel.deliver(1920, 1080), (1568, 882, 1844));
    assert_eq!(Profile::Pixel.deliver(300, 100), (300, 100, 40));
    // Fixed: 258 tokens whatever the size; downscaled to 768.
    assert_eq!(Profile::Fixed.deliver(1920, 1080), (768, 432, 258));
    assert_eq!(Profile::Fixed.deliver(64, 64).2, 258);
    // Patch: 28 px patches plus 2, capped at 1280 patches.
    assert_eq!(Profile::Patch.deliver(280, 140), (280, 140, 52));
    let (w, h, t) = Profile::Patch.deliver(1920, 1080);
    assert!(t <= 1282 && w < 1920 && (w as f64 / h as f64 - 16.0 / 9.0).abs() < 0.02);
    // A 12 px glyph in a 1080p frame is delivered below 10 px on the pixel profile, and a
    // native crop keeps it at 12 px.
    let whole = PayloadImage::new(Profile::Pixel, 0, None, 1920, 1080, 1.0, ImageKind::Uniform, false);
    assert!((12.0 * whole.scale - 9.8).abs() < 0.01);
    let crop = PayloadImage::new(Profile::Pixel, 0, Some(Rect::new(100, 100, 400, 200)), 1920, 1080, 1.0, ImageKind::DeltaCrop, true);
    assert_eq!((crop.scale, crop.tokens), (1.0, 40));
    for p in Profile::ALL {
        let s = p.fit_scale(1920, 1080, 500).unwrap();
        assert!(p.deliver((1920.0 * s).round() as u32, (1080.0 * s).round() as u32).2 <= 500);
        let ts = tiles(p, 0, 1920, 1080, ImageKind::Tile, false);
        let area: i64 = ts.iter().map(|t| t.roi.unwrap().area()).sum();
        assert_eq!(area, 1920 * 1080, "{}: tiles must cover the frame exactly once", p.name());
        assert!(ts.iter().all(|t| (t.scale - 1.0).abs() < 1e-9), "{}: tiles must be delivered at native resolution", p.name());
    }
}

#[test]
fn uniform_sampling_is_mid_interval() {
    assert_eq!(uniform(4, 100), vec![12, 37, 62, 87]);
    assert_eq!(uniform(1, 10), vec![5]);
    assert!(uniform(200, 100).iter().all(|f| *f < 100));
}

#[test]
fn resize_preserves_mean_and_size() {
    let mut img = Rgb::new(64, 48);
    for (i, v) in img.data.iter_mut().enumerate() {
        *v = ((i * 7) % 251) as u8;
    }
    let small = img.resize(20, 15);
    assert_eq!((small.w, small.h), (20, 15));
    let mean = |im: &Rgb| im.data.iter().map(|v| *v as f64).sum::<f64>() / im.data.len() as f64;
    assert!((mean(&img) - mean(&small)).abs() < 1.5);
    assert_eq!(img.resize(64, 48).data, img.data);
    assert_eq!(img.crop(&Rect::new(10, 10, 30, 20)).w, 20);
}

fn source(frames: usize) -> VideoSource {
    VideoSource {
        path: "none.mp4".into(),
        width: 1920,
        height: 1080,
        fps: 60.0,
        end_s: None,
        pts: (0..frames).map(|i| i as f64 / 60.0).collect(),
        key: (0..frames).map(|i| i % 120 == 0).collect(),
    }
}

fn summaries(frames: usize) -> Vec<FrameSummary> {
    (0..frames)
        .map(|i| FrameSummary {
            index: i as u32,
            pts: i as f64 / 60.0,
            key_frame: i % 120 == 0,
            mode: Mode::Static,
            sharpness: 100.0,
            frame_delta: 0.1,
            active_frac: 0.0,
            motion: Similarity::IDENTITY,
            confidence: 0.0,
        })
        .collect()
}

fn event(id: usize, f0: u32, f1: u32, bbox: Rect, z: f32, repeats: u32) -> Event {
    Event {
        id,
        kind: EventKind::AppearanceChange,
        mode: Mode::Static,
        f_start: f0,
        f_end: f1,
        t_start: f0 as f64 / 60.0,
        t_end: f1 as f64 / 60.0,
        bbox,
        crop_frame: (f0 + f1) / 2,
        crop_bbox: bbox,
        peak_z: z,
        recurrence: 0.0,
        repeats,
        persistent: false,
        speed_px_s: 0.0,
        direction_deg: None,
    }
}

#[test]
fn saliency_prefers_strong_one_off_short_events() {
    let b = Rect::new(100, 100, 300, 160);
    let (short, long) = (event(0, 100, 112, b, 50.0, 0), event(1, 100, 700, b, 50.0, 0));
    assert!(saliency(&short, 1.0) > saliency(&long, 1.0));
    // With β_d = 0, duration no longer matters.
    assert!((saliency(&short, 0.0) - saliency(&long, 0.0)).abs() < 1e-9);
    // A region that keeps switching on (caret, sprite) is scaled down hard.
    assert!(saliency(&event(2, 100, 112, b, 50.0, 30), 1.0) < 0.02 * saliency(&short, 1.0));
    let mut busy = short.clone();
    busy.recurrence = 0.9;
    assert!(saliency(&busy, 1.0) < 0.001 * saliency(&short, 1.0));
}

#[test]
fn compiler_respects_budget_and_rules() {
    let (src, frames) = (source(1200), summaries(1200));
    let mut events = vec![event(0, 600, 612, Rect::new(1640, 24, 1896, 72), 120.0, 0)];
    // Sixty weak, repeating events: they must not crowd out the one that matters.
    for i in 0..60u32 {
        events.push(event(i as usize + 1, 10 + i * 18, 14 + i * 18, Rect::new(1280, 620, 1296, 660), 30.0, 59));
    }
    for p in Profile::ALL {
        for budget in [600u32, 2000, 6000] {
            let mut o = CompileOpts::new(budget, p);
            o.images_only = true;
            let pay = compile(&src, &frames, &events, &[], FlowBackend::CpuBlockMatch, &o);
            assert!(pay.tokens <= budget, "{} @ {budget}: spent {}", p.name(), pay.tokens);
            assert_eq!(pay.tokens, pay.images.iter().map(|i| i.tokens).sum::<u32>());
            assert!(pay.images.len() <= o.max_images);
            assert!(pay.images.iter().any(|i| i.kind == ImageKind::Context), "{} @ {budget}: no context keyframe", p.name());
            assert!(pay.images.windows(2).all(|w| w[0].frame <= w[1].frame), "images must be in time order");
            if budget >= 2000 {
                let hit = pay.images.iter().find(|i| i.event == Some(0)).expect("the strong one-off event got no crop");
                assert!(hit.kind == ImageKind::DeltaCrop && hit.frame == 606 && hit.roi.unwrap().contains_frac(&events[0].bbox) == 1.0);
                assert!(pay.images.iter().filter(|i| i.kind == ImageKind::DeltaCrop).count() <= 3, "weak repeating events must not get crops");
            }
        }
        // With the timeline: it is paid for first and never exceeds a quarter of the budget.
        let pay = compile(&src, &frames, &events, &[], FlowBackend::CpuBlockMatch, &CompileOpts::new(6000, p));
        let tl = pay.timeline.as_ref().unwrap();
        let tl_tokens = pay.tokens - pay.images.iter().map(|i| i.tokens).sum::<u32>();
        assert!(tl_tokens <= 1500 && pay.tokens <= 6000);
        assert!(tl["events"].as_array().unwrap().iter().any(|e| e["id"] == "e0"), "the strongest event must survive truncation");
        assert!(tl.get("images").is_none() && tl["notes"]["flow_backend"] == "cpu_block_match");
    }
}

#[test]
fn leftover_budget_buys_native_tiles_of_the_reference_frame() {
    let (src, frames) = (source(1200), summaries(1200));
    let mut o = CompileOpts::new(6000, Profile::Pixel);
    o.images_only = true;
    let pay = compile(&src, &frames, &[], &[], FlowBackend::CpuBlockMatch, &o);
    let tiles: Vec<_> = pay.images.iter().filter(|i| i.kind == ImageKind::Tile).collect();
    assert_eq!(tiles.len(), 4, "a quiet 1080p clip should get the whole reference frame at native resolution");
    assert!(tiles.iter().all(|t| t.frame == 600 && !t.pick));
}

/// Decode order I P B B with composition offsets, and an edit list that starts at the I frame
/// and hides a leading frame: presentation order and times come out as a player shows them.
#[test]
fn the_display_timeline_follows_composition_offsets_and_the_edit_list() {
    use retina::media::mp4::{presentation, Edit, Entry, Kind, Sample, Track};
    // Timescale 30: one tick per frame at 30 fps. Decode order: X (hidden), I, P, B, B.
    let cts = [1i64, 3, 6, 4, 5];
    let samples: Vec<Sample> =
        cts.iter().enumerate().map(|(i, &c)| Sample { offset: 0, size: 1, dts: i as i64, cts: c, duration: 1, sync: i < 2, sdi: 1, hidden: false }).collect();
    let t = Track {
        display_end: None,
        id: 1,
        kind: Kind::Video,
        handler: *b"vide",
        timescale: 30,
        entries: vec![Entry::default()],
        samples,
        // 4 frames (133 ms in a 1000 timescale) from media time 3.
        edits: vec![Edit { duration: 133, media_time: 3, rate: 1.0 }],
        rotation: 0,
        mirror: false,
        tkhd_w: 0.0,
        tkhd_h: 0.0,
        language: *b"und",
        timestamp_jump: None,
        adds: vec![],
        native: None,
    };
    let p = presentation(&t, 1000);
    let f = |x: f64| (x * 30.0).round() as i64;
    assert_eq!(p[0], None, "before the edit");
    assert_eq!(p[1].map(f), Some(0), "I frame first");
    assert_eq!(p[3].map(f), Some(1), "then the B frames");
    assert_eq!(p[4].map(f), Some(2));
    assert_eq!(p[2].map(f), Some(3), "the P frame last");
    // An empty edit delays everything.
    let mut d = t.clone();
    d.edits.insert(0, Edit { duration: 500, media_time: -1, rate: 1.0 });
    let q = presentation(&d, 1000);
    assert!((q[1].unwrap() - 0.5).abs() < 1e-9);
}
