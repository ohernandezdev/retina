//! Retina 0.6 appearance detector on synthetic luma frames: lighting shifts, camera motion and
//! churning texture must not be reported as appearances; a small plate that appears inside
//! them must be, on the frame it is fully there. No video file, no FFmpeg.

use retina::fast::{Scan, Scanner, Tuning};
use retina::util::Rect;

const W: usize = 320;
const H: usize = 240;

/// Deterministic texture of a scene larger than the frame, so that the camera can move over it.
fn world(x: i32, y: i32) -> u8 {
    let (x, y) = (x.rem_euclid(4096) as u32, y.rem_euclid(4096) as u32);
    let h = (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) % 61;
    // Smooth blobs plus fine grain: like foliage, gravel or a crowd seen from afar.
    let blob = ((x / 9 + y / 7) % 5) * 22;
    (40 + blob + h) as u8
}

/// The frame seen with the camera at `(cx, cy)` and the exposure offset `gain`.
fn frame(cx: i32, cy: i32, gain: i32) -> Vec<u8> {
    let mut y = vec![0u8; W * H];
    for py in 0..H {
        for px in 0..W {
            y[py * W + px] = (world(px as i32 + cx, py as i32 + cy) as i32 + gain).clamp(0, 255) as u8;
        }
    }
    y
}

/// A dark plate with light "glyphs": what a toast or an error line looks like.
fn plate(y: &mut [u8], x0: usize, y0: usize, w: usize, h: usize) {
    for py in y0..y0 + h {
        for px in x0..x0 + w {
            let glyph = (px - x0) % 7 < 3 && (py - y0) > 2 && (py - y0) < h - 2;
            y[py * W + px] = if glyph { 230 } else { 18 };
        }
    }
}

fn run(frames: u32, draw: impl Fn(u32) -> Vec<u8>) -> Scan {
    let mut sc = Scanner::new(W, H, 30.0, W as u32, H as u32);
    sc.tuning = Tuning::default();
    for f in 0..frames {
        sc.push(&draw(f), false);
    }
    sc.finish()
}

/// The best appearance overlapping `r` (analysis = native pixels here).
fn best_at(s: &Scan, r: Rect) -> Option<&retina::fast::Region> {
    s.onsets.iter().filter(|o| o.bbox.intersect(&r).area() > 0).max_by(|a, b| a.score.total_cmp(&b.score))
}

#[test]
fn a_lighting_shift_is_not_an_appearance() {
    // Still camera; the exposure ramps up by 40 grey levels over a second and then jumps down
    // by 30 on one frame (auto-exposure catching up).
    let s = run(90, |f| {
        let gain = if f < 30 {
            0
        } else if f < 60 {
            (f as i32 - 30) * 4 / 3
        } else {
            10
        };
        frame(0, 0, gain)
    });
    assert!(s.onsets.is_empty(), "exposure changes reported as appearances: {:?}", s.onsets);
}

#[test]
fn a_plate_that_appears_on_an_exposure_jump_is_found_on_its_frame() {
    // Auto-exposure adapting fast: +20 grey levels per frame on frames 40, 41 and 42; the
    // plate appears on frame 40 itself.
    let p = Rect::new(120, 100, 200, 116);
    let s = run(90, |f| {
        let mut y = frame(0, 0, 20 * (f as i32 - 39).clamp(0, 3));
        if (40..=46).contains(&f) {
            plate(&mut y, 120, 100, 80, 16);
        }
        y
    });
    let o = best_at(&s, p).unwrap_or_else(|| panic!("plate not found: {:?}", s.onsets));
    assert!((40..=46).contains(&o.frame), "evidence frame {} outside the plate's frames", o.frame);
    // A screen overlay does not follow the scene's exposure, so while the exposure still
    // jumps its edge cells do not hold: the box can be one cell short. The crop margin covers it.
    assert!(o.bbox.pad(8).contains_frac(&p) > 0.99, "box {:?} does not hold the plate", o.bbox);
    // It is the best appearance of the video.
    assert!(s.onsets.iter().all(|x| x.score <= o.score));
}

#[test]
fn camera_motion_is_not_an_appearance_and_a_plate_inside_it_is() {
    // A hand-held pan: 3 px per frame to the right, a little vertical wobble.
    let cam = |f: u32| (3 * f as i32, ((f as f32 * 0.4).sin() * 4.0) as i32);
    let quiet = run(90, |f| {
        let (cx, cy) = cam(f);
        frame(cx, cy, 0)
    });
    // Nothing appears: the pan is explained, and what enters at the edge is not new.
    let inner = Rect::new(24, 24, W as i32 - 24, H as i32 - 24);
    let strong: Vec<_> = quiet.onsets.iter().filter(|o| o.bbox.intersect(&inner).area() > 0 && o.peak > 20.0).collect();
    assert!(strong.len() <= 1, "camera motion produced appearances: {strong:?}");
    // The same pan with a plate (screen-space, like a HUD toast) for five frames.
    let p = Rect::new(100, 150, 190, 166);
    let s = run(90, |f| {
        let (cx, cy) = cam(f);
        let mut y = frame(cx, cy, 0);
        if (50..=54).contains(&f) {
            plate(&mut y, 100, 150, 90, 16);
        }
        y
    });
    let o = best_at(&s, p).unwrap_or_else(|| panic!("plate under camera motion not found: {:?}", s.onsets));
    assert!((50..=54).contains(&o.frame), "evidence frame {}", o.frame);
    // The cells on the plate's border are half plate, half moving background: they do not
    // hold, so the box can be one cell short on each side. The crop's margin covers that.
    assert!(o.bbox.pad(8).contains_frac(&p) > 0.99, "box {:?}", o.bbox);
    let rank = s.onsets.iter().filter(|x| x.score > o.score).count();
    assert!(rank == 0, "the plate ranks {rank} under camera motion: {:?}", s.onsets);
    // It ends where it disappears.
    assert!((53..=56).contains(&o.f_end), "end {}", o.f_end);
}

#[test]
fn churning_texture_is_not_an_appearance_but_a_plate_next_to_it_is() {
    // A patch of "water": new random texture every frame on the left; a plate appears on the right.
    let p = Rect::new(200, 60, 280, 76);
    let s = run(90, |f| {
        let mut y = frame(0, 0, 0);
        for py in 40..200 {
            for px in 20..140 {
                y[py * W + px] = (60 + ((px * 131 + py * 71 + f as usize * 977) * 2_654_435_761 % 97)) as u8;
            }
        }
        if (30..=35).contains(&f) {
            plate(&mut y, 200, 60, 80, 16);
        }
        y
    });
    let water = Rect::new(20, 40, 140, 200);
    let o = best_at(&s, p).unwrap_or_else(|| panic!("plate not found: {:?}", s.onsets));
    let water_best = s.onsets.iter().filter(|x| x.bbox.intersect(&water).area() > 0).map(|x| x.score).fold(0.0, f32::max);
    assert!(o.score > 2.0 * water_best, "churn {water_best} competes with the plate {}", o.score);
}

#[test]
fn a_fade_in_is_shown_at_full_strength() {
    // Half opacity on the first frame, full from the second.
    let p = Rect::new(120, 100, 200, 116);
    let s = run(60, |f| {
        let base = frame(0, 0, 0);
        let mut y = base.clone();
        if (20..=27).contains(&f) {
            plate(&mut y, 120, 100, 80, 16);
            if f == 20 {
                for (v, b) in y.iter_mut().zip(&base) {
                    *v = ((*v as u16 + *b as u16) / 2) as u8;
                }
            }
        }
        y
    });
    let o = best_at(&s, p).unwrap_or_else(|| panic!("plate not found: {:?}", s.onsets));
    assert_eq!(o.f_start, 20);
    assert_eq!(o.frame, 21, "the evidence frame should be the first at full opacity");
}

#[test]
fn version_0_5_settings_have_no_appearance_detector() {
    let mut sc = Scanner::new(W, H, 30.0, W as u32, H as u32);
    sc.tuning = Tuning::v05();
    for f in 0..40u32 {
        let mut y = frame(0, 0, 0);
        if f >= 20 {
            plate(&mut y, 120, 100, 80, 16);
        }
        sc.push(&y, false);
    }
    let s = sc.finish();
    assert!(s.onsets.is_empty());
    assert!(!s.regions.is_empty());
}

#[test]
fn a_faint_overlay_during_an_exposure_jump_is_found() {
    // A translucent light toast (+35 grey levels) appears while the exposure jumps by 20 per
    // frame. Without the frame's brightness offset the whole picture would look new and the
    // toast would not stand out from it.
    let p = Rect::new(120, 100, 200, 124);
    let s = run(90, |f| {
        let mut y = frame(0, 0, 20 * (f as i32 - 39).clamp(0, 3));
        if (40..=46).contains(&f) {
            for py in 100..124 {
                for px in 120..200 {
                    y[py * W + px] = y[py * W + px].saturating_add(35);
                }
            }
        }
        y
    });
    let o = best_at(&s, p).unwrap_or_else(|| panic!("faint overlay not found: {:?}", s.onsets));
    assert!((40..=46).contains(&o.frame), "evidence frame {}", o.frame);
}

#[test]
fn an_appearance_in_a_place_that_was_busy_ranks_below_one_from_calm() {
    // Two identical plates appear on frame 40. Next to each one, small things keep appearing
    // for half a second, as often at both places (same rarity over the video): before the left
    // plate, after the right one. The left plate comes out of a busy spot, the right one out
    // of calm.
    let (left, right) = (Rect::new(40, 100, 120, 116), Rect::new(200, 100, 280, 116));
    let s = run(90, |f| {
        let mut y = frame(0, 0, 0);
        if (24..40).contains(&f) && f % 3 == 0 {
            plate(&mut y, 44 + (f as usize % 5) * 4, 120, 24, 10);
        }
        if (56..72).contains(&f) && f % 3 == 0 {
            plate(&mut y, 204 + (f as usize % 5) * 4, 120, 24, 10);
        }
        if (40..=46).contains(&f) {
            plate(&mut y, 40, 100, 80, 16);
            plate(&mut y, 200, 100, 80, 16);
        }
        y
    });
    let (l, r) = (best_at(&s, left).expect("left plate"), best_at(&s, right).expect("right plate"));
    assert!(r.score > 1.5 * l.score, "calm {} vs busy {}", r.score, l.score);
}
