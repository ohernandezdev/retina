//! The default selector on synthetic luma frames: no video file, no ffmpeg.

use retina::backend::VideoSource;
use retina::fast::{select, Content, Scan, Scanner};
use retina::product::{parse_crop, parse_window};
use retina::profile::{ImageKind, Profile};
use retina::util::Rect;

const W: usize = 320;
const H: usize = 240;

/// Flat grey on the right; a fixed fine texture on the left 40 % of the picture.
fn background() -> Vec<u8> {
    let mut y = vec![60u8; W * H];
    for py in 0..H {
        for px in 0..W * 2 / 5 {
            y[py * W + px] = 60 + ((px * 7 + py * 13) % 5) as u8 * 20;
        }
    }
    y
}

fn rect(y: &mut [u8], x0: usize, y0: usize, w: usize, h: usize, f: impl Fn(usize, usize) -> u8) {
    for py in y0..y0 + h {
        for px in x0..x0 + w {
            y[py * W + px] = f(px, py);
        }
    }
}

fn scan(frames: u32, immunity: bool, key: impl Fn(u32) -> bool, draw: impl Fn(u32, &mut Vec<u8>)) -> Scan {
    let mut sc = Scanner::new(W, H, 30.0, W as u32, H as u32);
    sc.key_immunity = immunity;
    for f in 0..frames {
        let mut y = background();
        draw(f, &mut y);
        sc.push(&y, key(f));
    }
    sc.finish()
}

/// What a re-coded key frame does: every textured pixel shifts by a few grey levels, and stays
/// shifted until the next key frame.
fn gop_shift(f: u32, y: &mut [u8]) {
    let gop = (f / 30) as usize;
    if gop == 0 {
        return;
    }
    for py in 0..H {
        for px in 0..W * 2 / 5 {
            let d = ((px * 31 + py * 17 + gop * 101) % 41) as i32 - 20;
            y[py * W + px] = (y[py * W + px] as i32 + d).clamp(0, 255) as u8;
        }
    }
}

#[test]
fn key_frames_are_not_reported_as_changes() {
    // A real change on an ordinary frame (45..47) and one that starts exactly on a key frame (60..62).
    let draw = |f: u32, y: &mut Vec<u8>| {
        gop_shift(f, y);
        if (45..=47).contains(&f) {
            rect(y, 200, 40, 40, 24, |_, _| 200);
        }
        if (60..=62).contains(&f) {
            rect(y, 240, 160, 40, 24, |_, _| 200);
        }
    };
    let key = |f: u32| f % 30 == 0;
    let with = scan(120, true, key, draw);
    assert_eq!(with.regions.len(), 2, "{:?}", with.regions);
    assert_eq!((with.regions[0].f_start, with.regions[0].f_strong_end), (45, 47));
    assert!(with.regions[0].bbox.contains_frac(&Rect::new(200, 40, 240, 64)) > 0.99);
    assert_eq!((with.regions[1].f_start, with.regions[1].f_strong_end), (60, 62), "a real change on a key frame must survive");
    assert!(with.regions[1].bbox.contains_frac(&Rect::new(240, 160, 280, 184)) > 0.99);

    // Without the immunity the same frames yield a large false region at every key frame.
    let without = scan(120, false, key, draw);
    let textured = Rect::new(0, 0, (W * 2 / 5) as i32, H as i32);
    let false_regions: Vec<_> = without.regions.iter().filter(|r| r.f_start % 30 == 0 && textured.contains_frac(&r.union) > 0.9).collect();
    assert!(false_regions.len() >= 2, "the fixture does not provoke the artefact: {:?}", without.regions);
    assert!(with.regions.iter().all(|r| textured.intersect(&r.union).area() == 0));
}

#[test]
fn the_evidence_frame_is_the_sharp_one() {
    // A panel arrives blurred (flat, frames 20..22) and then shows its content (stripes, 23..40).
    let s = scan(
        60,
        true,
        |_| false,
        |f, y| {
            if (20..=22).contains(&f) {
                rect(y, 200, 80, 64, 48, |_, _| 190);
            } else if (23..=40).contains(&f) {
                rect(y, 200, 80, 64, 48, |px, _| if px % 4 < 2 { 230 } else { 150 });
            }
        },
    );
    let r = s.regions.iter().find(|r| r.f_start == 20).expect("panel not detected");
    assert!((23..=27).contains(&r.frame), "evidence frame {} is not one of the sharp ones", r.frame);
    // The strongest difference is on the first, flat frame: that is what a plain differencer sends.
    assert!(r.bbox.contains_frac(&Rect::new(200, 80, 264, 128)) > 0.99);
}

#[test]
fn a_flash_ends_on_its_last_frame_and_leaves_no_second_event() {
    // White stripes on a mid-grey box for 3 frames: the stripes linger in the background model.
    let s = scan(
        90,
        true,
        |_| false,
        |f, y| {
            if (30..=32).contains(&f) {
                rect(y, 180, 100, 96, 40, |px, _| if px % 16 < 6 { 255 } else { 120 });
            }
        },
    );
    assert_eq!(s.regions.len(), 1, "{:?}", s.regions);
    let r = &s.regions[0];
    assert_eq!((r.f_start, r.f_strong_end), (30, 32));
    assert!(r.f_end >= 32);
    assert!(s.repeats.is_empty() && s.globals.is_empty());
}

#[test]
fn picture_wide_change_and_repeated_frames_are_measured() {
    // A cut at frame 40; a narrow bar that moves every frame except 70..73.
    let s = scan(
        100,
        true,
        |_| false,
        |f, y| {
            if f >= 40 {
                y.iter_mut().for_each(|v| *v = 255 - *v);
            }
            let step = if f < 70 {
                f
            } else if f <= 73 {
                69
            } else {
                f - 4
            } as usize;
            rect(y, (step * 3) % 280, 0, 24, H, |_, _| 128);
        },
    );
    assert_eq!(s.globals.len(), 1, "{:?}", s.globals);
    // The cut is on frame 40; on frame 41 the new picture has settled and the background
    // restarts from it, so frame 42 is compared with the new picture.
    assert_eq!((s.globals[0].f_start, s.globals[0].f_end, s.globals[0].settled), (40, 41, 42));
    assert!(s.active_frac[42..60].iter().all(|a| *a < 0.5), "still blind after the cut");
    assert_eq!(s.repeats.len(), 1, "{:?}", s.repeats);
    assert_eq!((s.repeats[0].f_start, s.repeats[0].frames), (70, 4));
    assert_eq!(s.frames, 100);
    assert_eq!(s.sharp.len(), 100);
}

fn source(frames: usize) -> VideoSource {
    VideoSource {
        path: "x.mp4".into(),
        width: 1920,
        height: 1080,
        fps: 30.0,
        end_s: None,
        pts: (0..frames).map(|f| f as f64 / 30.0).collect(),
        key: vec![false; frames],
    }
}

#[test]
fn selection_respects_the_budget_and_the_per_image_overhead() {
    // 1920×1080 source analysed at 320×240: six one-off changes at different places.
    let mut sc = Scanner::new(W, H, 30.0, 1920, 1080);
    for f in 0..150u32 {
        let mut y = background();
        for k in 0..6u32 {
            if (20 + 20 * k..23 + 20 * k).contains(&f) {
                rect(&mut y, 150 + 25 * k as usize, 30 + 30 * k as usize, 16, 16, |_, _| 220);
            }
        }
        sc.push(&y, false);
    }
    let s = sc.finish();
    assert_eq!(s.regions.len(), 6);
    let src = source(150);
    for content in [Content::Ui, Content::Gameplay, Content::General] {
        let sp = content.params();
        for (budget, overhead) in [(600u32, 0u32), (1500, 80), (4000, 80), (20000, 0)] {
            let p = select(&src, &s, Profile::Pixel, budget, overhead, &sp);
            let context = p.images.iter().filter(|i| i.kind == ImageKind::Context).count();
            let crops = p.images.iter().filter(|i| i.kind == ImageKind::DeltaCrop).count();
            assert_eq!(p.tokens, p.images.iter().map(|i| i.tokens).sum::<u32>());
            assert!(context >= 1 && context <= sp.max_context, "{content:?} {budget}: {context} context frames");
            if context > 1 || crops > 0 {
                assert!(p.tokens + overhead * p.images.len() as u32 <= budget, "{content:?}: {} tokens for budget {budget}", p.tokens);
            }
            // Crops are native: one output pixel per source pixel, inside the frame.
            for i in p.images.iter().filter(|i| i.kind == ImageKind::DeltaCrop) {
                let r = i.roi.unwrap();
                assert_eq!((i.out_w as i32, i.out_h as i32), (r.w(), r.h()));
                assert!(r.x0 >= 0 && r.y0 >= 0 && r.x1 <= 1920 && r.y1 <= 1080);
                assert!(i.event.is_some());
            }
            if budget >= 4000 {
                assert_eq!(crops, 6, "{content:?} {budget}: every change fits");
            }
        }
    }
    // More budget never buys fewer crops.
    let n = |b: u32| select(&src, &s, Profile::Pixel, b, 80, &Content::Ui.params()).images.iter().filter(|i| i.kind == ImageKind::DeltaCrop).count();
    assert!(n(1200) <= n(2000) && n(2000) <= n(4000));
}

#[test]
fn content_is_detected_from_the_amount_of_motion() {
    let still = scan(
        60,
        true,
        |_| false,
        |f, y| {
            if f == 30 {
                rect(y, 200, 40, 20, 20, |_, _| 220);
            }
        },
    );
    assert_eq!(Content::detect(&still), Content::Ui);
    // The whole picture scrolls: every frame differs from the previous one.
    let moving = scan(
        60,
        true,
        |_| false,
        |f, y| {
            for py in 0..H {
                for px in 0..W {
                    y[py * W + px] = (((px + 5 * f as usize) / 8 + py / 8) % 2 * 120 + 60) as u8;
                }
            }
        },
    );
    assert_eq!(Content::detect(&moving), Content::Gameplay);
    assert_eq!(Content::parse("auto"), Some(None));
    assert_eq!(Content::parse("gameplay"), Some(Some(Content::Gameplay)));
    assert_eq!(Content::parse("sports"), None);
}

#[test]
fn window_and_crop_arguments_parse_or_explain() {
    assert_eq!(parse_window("1.5..2.25").unwrap(), (1.5, 2.25));
    assert_eq!(parse_window("0..0").unwrap(), (0.0, 0.0));
    for bad in ["2..1", "1.5", "a..b", "-1..2", "1..inf"] {
        assert!(parse_window(bad).is_err(), "{bad} accepted");
    }
    assert_eq!(parse_crop("800, 400,320,160").unwrap(), [800, 400, 320, 160]);
    for bad in ["1,2,3", "1,2,0,4", "1,2,3,-4", "a,b,c,d", "1.5,2,3,4"] {
        assert!(parse_crop(bad).is_err(), "{bad} accepted");
    }
}

#[test]
fn a_change_right_after_a_cut_is_still_found() {
    // The picture inverts at frame 40; a box flashes ten frames later, for three frames.
    let s = scan(
        90,
        true,
        |_| false,
        |f, y| {
            if f >= 40 {
                y.iter_mut().for_each(|v| *v = 255 - *v);
            }
            if (50..=52).contains(&f) {
                rect(y, 220, 120, 40, 24, |_, _| 20);
            }
        },
    );
    let r = s.regions.iter().find(|r| r.bbox.contains_frac(&Rect::new(220, 120, 260, 144)) > 0.99).expect("the flash after the cut was not found");
    assert_eq!((r.f_start, r.f_strong_end), (50, 52));
    assert_eq!(s.regions.len(), 1, "{:?}", s.regions);
}
