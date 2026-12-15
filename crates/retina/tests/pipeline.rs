//! Integration tests: generator determinism, ground-truth alignment, and the whole pipeline
//! against real encoded video (encoded and decoded natively; no external program runs).
//!
//! The three `*_end_to_end` tests generate and analyse a 20-second 1080p clip each and take
//! about 30 s apiece. They are ignored by default so that `cargo test --release` stays quick;
//! run them with `cargo test --release -- --ignored`.

use retina::backend::{AnalysisConfig, ComputeBackend, Mode};
use retina::compiler::{compile, CompileOpts};
use retina::cpu::CpuBackend;
use retina::events::Params;
use retina::gen::{self, GroundTruth, Role};
use retina::profile::{ImageKind, Profile};
use retina::util::{sha256_file, Rect, Rgb};
use retina::video;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    // Under target/tmp, never the system temp directory.
    let d = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("retina_test").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn frame(scene: &mut dyn gen::Scene, f: u32) -> Rgb {
    let gt = scene.gt().clone();
    let mut img = Rgb::new(gt.video.width as usize, gt.video.height as usize);
    scene.render(f, &mut img).unwrap();
    img
}

fn diff_in(a: &Rgb, b: &Rgb, r: &Rect) -> f64 {
    let (ca, cb) = (a.crop(r), b.crop(r));
    ca.data.iter().zip(&cb.data).map(|(x, y)| x.abs_diff(*y) as f64).sum::<f64>() / ca.data.len().max(1) as f64
}

#[test]
fn generator_is_a_pure_function_of_scenario_and_seed() {
    for scn in ["s1", "s1n", "s3", "s4short", "g1"] {
        let (mut a, mut b) = (gen::build(scn, 3).unwrap(), gen::build(scn, 3).unwrap());
        assert_eq!(serde_json::to_string(a.gt()).unwrap(), serde_json::to_string(b.gt()).unwrap(), "{scn}: ground truth differs");
        // Random access: rendering frames in a different order gives the same pixels.
        let (x1, x0) = (frame(a.as_mut(), 97), frame(a.as_mut(), 5));
        let (y0, y1) = (frame(b.as_mut(), 5), frame(b.as_mut(), 97));
        assert!(x0.data == y0.data && x1.data == y1.data, "{scn}: pixels differ between runs");
        let other = gen::build(scn, 4).unwrap();
        assert_ne!(serde_json::to_string(a.gt()).unwrap(), serde_json::to_string(other.gt()).unwrap(), "{scn}: seed has no effect");
    }
}

#[test]
fn negatives_have_no_targets_and_positives_do() {
    for scn in ["s1", "s3", "s4short", "g1"] {
        let neg = gen::build(scn, 4).unwrap();
        assert!(neg.gt().negative && neg.gt().targets().count() == 0, "{scn}: seed 4 must be a negative");
        assert!(neg.gt().events.iter().any(|e| e.role == Role::Distractor), "{scn}: negatives keep distractors");
        let pos = gen::build(scn, 1).unwrap();
        assert!(!pos.gt().negative && pos.gt().targets().count() >= 2, "{scn}: positives need transient and persistent targets");
        assert!(pos.gt().targets().any(|e| e.persistent) && pos.gt().targets().any(|e| !e.persistent), "{scn}: expected both persistent and transient targets");
        assert!(pos.gt().events.iter().any(|e| e.role == Role::Static), "{scn}: static control missing");
        assert!(pos.gt().questions.first().map(|q| q.pixel).unwrap_or(false), "{scn}: first question must need pixels");
    }
}

/// Every transient target is on screen exactly during its ground-truth frames, inside its box.
#[test]
fn ground_truth_frames_and_boxes_match_the_pixels() {
    for (scn, seed) in [("s1", 0u64), ("s1", 1), ("s4short", 0), ("g1", 0), ("s3", 0)] {
        let mut scene = gen::build(scn, seed).unwrap();
        let gt = scene.gt().clone();
        let (w, h) = (gt.video.width as i32, gt.video.height as i32);
        for e in gt.targets().filter(|e| !e.persistent) {
            let (f0, f1) = (e.frames[0], e.frames[1]);
            let (before, first, last, after) =
                (frame(scene.as_mut(), f0 - 1), frame(scene.as_mut(), f0), frame(scene.as_mut(), f1), frame(scene.as_mut(), f1 + 1));
            let b0 = e.bbox_at(f0);
            assert!(b0.x0 >= 0 && b0.y0 >= 0 && b0.x1 <= w && b0.y1 <= h, "{scn}/{}: box outside frame", e.id);
            assert!(Rect::from_arr(e.bbox_px).contains_frac(&e.detail_at(f0)) > 0.99, "{scn}/{}: detail outside event box", e.id);
            // S3 has sensor noise and a moving background, so thresholds are relative there.
            let noisy = if gt.camera_moving { 6.0 } else { 0.0 };
            assert!(diff_in(&before, &first, &b0) > 3.0 + noisy, "{scn}/{}: nothing appears at frame {f0}", e.id);
            assert!(diff_in(&last, &after, &e.bbox_at(f1)) > 3.0 + noisy, "{scn}/{}: nothing disappears after frame {f1}", e.id);
        }
    }
}

#[test]
fn golden_ground_truth_guards_against_generator_drift() {
    let s1 = gen::build("s1", 0).unwrap();
    let toast = s1.gt().events.iter().find(|e| e.id == "toast").unwrap();
    assert_eq!(toast.frames, [1020, 1034]);
    assert_eq!(toast.bbox_px, [1640, 1008, 1896, 1056]);
    assert_eq!(toast.attrs["text"], "ERR-YUAU");
    let g1 = gen::build("g1", 0).unwrap();
    let flash = g1.gt().events.iter().find(|e| e.id == "flash_error").unwrap();
    assert_eq!(flash.frames, [878, 892]);
    assert_eq!(flash.attrs["text"], "ERR-WF4K");
}

#[test]
fn text_is_drawn_at_the_requested_cap_height() {
    let mut img = Rgb::new(200, 60);
    let bb = gen::text(&mut img, 10, 20, 12.0, [255, 255, 255], "ERH");
    assert!((bb.h() - 12).abs() <= 1, "cap height {} px, wanted 12", bb.h());
    assert!((bb.y0 - 20).abs() <= 1, "cap top at {}, wanted 20", bb.y0);
}

/// Static camera, end to end on encoded video: encode determinism, detection and payloads.
#[test]
#[ignore = "slow (30 s): analysis on a generated 1080p clip; run with `cargo test --release -- --ignored`"]
fn s1_end_to_end() {
    let dir = tmp("s1");
    let gt = gen::generate("s1", 1, &dir).unwrap();
    let mp4 = dir.join(&gt.video.file);
    let hash = sha256_file(&mp4).unwrap();
    let dir2 = tmp("s1b");
    gen::generate("s1", 1, &dir2).unwrap();
    assert_eq!(hash, sha256_file(&dir2.join(&gt.video.file)).unwrap(), "encoded video is not bit-exact across runs");
    assert_eq!(serde_json::to_string(&GroundTruth::load(&dir.join("s1_1.gt.json")).unwrap()).unwrap(), serde_json::to_string(&gt).unwrap());

    let src = video::probe(&mp4).unwrap();
    assert_eq!((src.width, src.height, src.frames()), (1920, 1080, 1200));
    assert!(src.key[0] && src.key.iter().filter(|k| **k).count() >= 10, "key-frame flags missing");

    let mut be = CpuBackend;
    let (out, _) = retina::analyze(&mut be, &src, &AnalysisConfig::default(), &Params::default()).unwrap();
    let (again, _) = retina::analyze(&mut be, &src, &AnalysisConfig::default(), &Params::default()).unwrap();
    assert_eq!(serde_json::to_string(&out.events).unwrap(), serde_json::to_string(&again.events).unwrap(), "analysis is not deterministic");
    assert!(out.frames.iter().all(|f| f.mode == Mode::Static), "static UI must stay in static mode");

    // The toast is found at the right frame and place.
    let toast = gt.events.iter().find(|e| e.id == "toast").unwrap();
    let tb = Rect::from_arr(toast.bbox_px);
    let det =
        out.events.iter().filter(|d| d.bbox.iou(&tb) > 0.3).min_by_key(|d| (d.f_start as i64 - toast.frames[0] as i64).abs()).expect("toast not detected");
    assert!((det.f_start as i64 - toast.frames[0] as i64).abs() <= 1, "onset off by {} frames", det.f_start as i64 - toast.frames[0] as i64);
    assert!((det.f_end as i64 - toast.frames[1] as i64 - 1).abs() <= 2, "offset off: {} vs {}", det.f_end, toast.frames[1] + 1);

    // The payload fits the budget and carries a native-resolution crop that contains the text.
    for p in Profile::ALL {
        let mut o = CompileOpts::new(6000, p);
        o.images_only = true;
        let pay = compile(&src, &out.frames, &out.events, &out.anomalies, be.flow_backend(), &o);
        assert!(pay.tokens <= 6000, "{}: {} tokens over budget", p.name(), pay.tokens);
        assert!(pay.images.iter().any(|i| i.kind == ImageKind::Context), "{}: no context keyframe", p.name());
        let hit = pay
            .images
            .iter()
            .any(|i| toast.active(i.frame) && i.roi.map(|r| r.contains_frac(&toast.detail_at(i.frame)) >= 0.9).unwrap_or(false) && i.scale > 0.99);
        assert!(hit || p == Profile::Fixed, "{}: no native crop of the toast text", p.name());
        let full = compile(&src, &out.frames, &out.events, &out.anomalies, be.flow_backend(), &CompileOpts::new(6000, p));
        assert!(full.tokens <= 6000 && full.timeline.is_some());
    }

    // Export: the seek path and the select path return the same frames.
    let few: Vec<u32> = vec![0, 119, 120, 121, toast.frames[0], 1199];
    let many: Vec<u32> = (0..30).map(|i| i * 40).chain(few.iter().copied()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let (a, b) = (video::fetch_frames(&src, &few).unwrap(), video::fetch_frames(&src, &many).unwrap());
    for (i, f) in few.iter().enumerate() {
        let j = many.iter().position(|x| x == f).unwrap();
        assert!(a[i].data == b[j].data, "frame {f}: seek and select disagree");
    }
    // And the exported frame really is the one with the toast.
    let reqs = [
        retina::backend::ExportRequest { frame: toast.frames[0], roi: Some(tb), out_w: tb.w() as u32, out_h: tb.h() as u32 },
        retina::backend::ExportRequest { frame: toast.frames[0] - 1, roi: Some(tb), out_w: tb.w() as u32, out_h: tb.h() as u32 },
    ];
    let crops = be.export(&src, &reqs).unwrap();
    let red = |im: &Rgb| im.data.chunks_exact(3).filter(|p| p[0] > 150 && p[1] < 100).count() as f64 / (im.w * im.h) as f64;
    assert!(red(&crops[0]) > 0.6 && red(&crops[1]) < 0.05, "export is not frame-exact");

    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
}

/// Moving camera, end to end: the pan is recognised and the fast mover is found.
#[test]
#[ignore = "slow (30 s): analysis on a generated 1080p clip; run with `cargo test --release -- --ignored`"]
fn s3_end_to_end() {
    let dir = tmp("s3");
    let gt = gen::generate("s3", 1, &dir).unwrap();
    let src = video::probe(&dir.join(&gt.video.file)).unwrap();
    let mut be = CpuBackend;
    let (out, timing) = retina::analyze(&mut be, &src, &AnalysisConfig::default(), &Params::default()).unwrap();
    assert!(timing.frames_moving as f64 > 0.95 * src.frames() as f64, "pan not recognised: {} of {} frames moving", timing.frames_moving, src.frames());
    let mover = gt.events.iter().find(|e| e.id == "mover").unwrap();
    let mb = Rect::from_arr(mover.bbox_px);
    let det = out.events.iter().find(|d| d.f_start <= mover.frames[1] && d.f_end > mover.frames[0] && d.bbox.intersect(&mb).area() > 0);
    assert!(det.is_some(), "mover not detected during the pan");
    // Without motion compensation the same clip is treated as static.
    let (_, t4) = retina::analyze(&mut be, &src, &AnalysisConfig { no_motion_comp: true, ..Default::default() }, &Params::default()).unwrap();
    assert_eq!(t4.frames_moving, 0);
    let _ = std::fs::remove_dir_all(dir);
}

/// Gameplay capture: a scrolling scene with a slower far layer and a screen-space HUD. Guards
/// the layered motion estimate: the camera never drops to static mode, the HUD error text and
/// the pop-in get native crops inside their frames, and false events stay bounded.
#[test]
#[ignore = "slow (30 s): analysis on a generated 1080p clip; run with `cargo test --release -- --ignored`"]
fn g1_end_to_end() {
    let dir = tmp("g1");
    let gt = gen::generate("g1", 0, &dir).unwrap();
    let src = video::probe(&dir.join(&gt.video.file)).unwrap();
    let mut be = CpuBackend;
    let (out, timing) = retina::analyze(&mut be, &src, &AnalysisConfig::default(), &Params::default()).unwrap();
    assert!(timing.frames_moving as f64 > 0.98 * src.frames() as f64, "parallax scroll left moving mode: {} of {} frames", timing.frames_moving, src.frames());
    let mut o = CompileOpts::new(6000, Profile::Pixel);
    o.images_only = true;
    let pay = compile(&src, &out.frames, &out.events, &out.anomalies, be.flow_backend(), &o);
    for id in ["flash_error", "pop_in", "missing_texture"] {
        let e = gt.events.iter().find(|e| e.id == id).unwrap();
        let hit =
            pay.images.iter().any(|i| e.active(i.frame) && i.roi.map(|r| r.contains_frac(&e.detail_at(i.frame)) >= 0.9).unwrap_or(false) && i.scale > 0.99);
        assert!(hit, "{id}: no native crop inside frames {:?}", e.frames);
    }
    // Events that touch nothing the generator declared. Before the layered estimate: 75.
    let declared = |d: &retina::events::Event| {
        gt.events.iter().any(|e| {
            d.f_start <= e.frames[1] + 2
                && d.f_end + 2 > e.frames[0]
                && d.bbox.intersect(&e.bbox_at(d.crop_frame.clamp(e.frames[0], e.frames[1])).pad(16)).area() > 0
        })
    };
    let unmatched = out.events.iter().filter(|d| !declared(d)).count();
    assert!(unmatched <= 15, "{unmatched} undeclared events in 20 s of gameplay");
    let _ = std::fs::remove_dir_all(dir);
}
