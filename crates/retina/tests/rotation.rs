//! Phone videos: the MP4 track matrix (`tkhd`) turns the coded picture by 90, 180 or 270
//! degrees. Retina reports it (`rotation_deg`) and every frame it hands out is upright.
//!
//! The expected corners match FFmpeg's auto-rotation of the same files (checked when this
//! test was written: `ffmpeg -i rot90.mp4 -frames:v 1 f.png` puts the red corner top right).

mod common;

use common::*;
use retina::media::encode::{EncodeOpts, H264Writer};
use retina::util::Rgb;
use std::path::{Path, PathBuf};

const RED: [u8; 3] = [230, 30, 30];
const BLUE: [u8; 3] = [30, 30, 230];

/// A 320x180 coded picture (red block top left, blue bottom right) in an MP4 whose track
/// matrix rotates it by `deg` clockwise; 2 s at 10 fps with a 440 Hz tone.
fn rotated(dir: &Path, deg: i32) -> PathBuf {
    let (w, h) = (320usize, 180usize);
    let mut enc = H264Writer::new(w, h, 10.0, &EncodeOpts { qp: 18, keyint: 10, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(w, h);
    for _ in 0..20 {
        fill(&mut img, 0, 0, w, h, [90, 90, 90]);
        fill(&mut img, 0, 0, 60, 40, RED);
        fill(&mut img, w - 40, h - 30, 40, 30, BLUE);
        enc.push_rgb(&img).unwrap();
    }
    let mut t = enc.into_track().unwrap();
    t.rotation = deg;
    let a = retina::media::audio::opus_track(&sound(2.0, |t| sine(t, 440.0, 0.2)), 64_000).unwrap();
    let p = dir.join(format!("rot{deg}.mp4"));
    retina::media::mux::write(&p, &[t, a], &[]).unwrap();
    p
}

/// Bounding box (x0, y0, x1, y1) of the pixels close to `c`.
fn bbox(img: &Rgb, c: [u8; 3]) -> (usize, usize, usize, usize) {
    let mut b = (usize::MAX, usize::MAX, 0, 0);
    for y in 0..img.h {
        for x in 0..img.w {
            let p = &img.data[(y * img.w + x) * 3..];
            if (0..3).all(|k| (p[k] as i32 - c[k] as i32).abs() < 60) {
                b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
            }
        }
    }
    assert!(b.0 != usize::MAX, "colour {c:?} not found");
    b
}

/// Which corner a box is in: "tl", "tr", "bl" or "br".
fn corner(img: &Rgb, b: (usize, usize, usize, usize)) -> &'static str {
    let (cx, cy) = ((b.0 + b.2) / 2, (b.1 + b.3) / 2);
    match (cx < img.w / 2, cy < img.h / 2) {
        (true, true) => "tl",
        (false, true) => "tr",
        (true, false) => "bl",
        (false, false) => "br",
    }
}

fn first_frame(p: &Path) -> Rgb {
    let src = retina::video::probe(p).unwrap();
    retina::video::fetch_frames(&src, &[0]).unwrap().remove(0)
}

/// (rotation, displayed width, height, red corner, blue corner).
const CASES: [(i32, u64, u64, &str, &str); 4] =
    [(0, 320, 180, "tl", "br"), (90, 180, 320, "tr", "bl"), (180, 320, 180, "br", "tl"), (270, 180, 320, "bl", "tr")];

#[test]
fn info_reports_rotation_deg_and_frames_come_out_upright() {
    let dir = tmp("rotation", "upright");
    for (deg, w, h, red, blue) in CASES {
        let p = rotated(&dir, deg);
        let m = json(&["info", s(&p), "--json"]);
        assert_eq!((m["rotation_deg"].as_i64(), m["width"].as_u64(), m["height"].as_u64()), (Some(deg as i64), Some(w), Some(h)), "{deg}: {m}");
        let img = first_frame(&p);
        assert_eq!((img.w as u64, img.h as u64), (w, h), "{deg}");
        // The red block is 60x40 in the coded picture: 40x60 once turned a quarter.
        let rb = bbox(&img, RED);
        let (rw, rh) = (rb.2 - rb.0 + 1, rb.3 - rb.1 + 1);
        assert_eq!(if deg % 180 == 0 { (rw, rh) } else { (rh, rw) }, (60, 40), "{deg}: red block {rb:?}");
        assert_eq!((corner(&img, rb), corner(&img, bbox(&img, BLUE))), (red, blue), "{deg}");
    }
}

#[test]
fn analyze_sheet_convert_burn_and_trim_keep_phone_videos_upright() {
    let dir = tmp("rotation", "commands");
    for (deg, w, h, red, blue) in CASES.into_iter().filter(|c| c.0 == 90 || c.0 == 270) {
        let p = rotated(&dir, deg);
        let an = dir.join(format!("an{deg}"));
        let m = json(&["analyze", s(&p), "--out", s(&an), "--json"]);
        assert_eq!((m["video"]["width"].as_u64(), m["video"]["height"].as_u64()), (Some(w), Some(h)), "{deg}: analyze");
        let sheet = dir.join(format!("sheet{deg}.png"));
        let sh = json(&["sheet", s(&p), "--out", s(&sheet), "--json"]);
        assert!(sheet.exists(), "{sh}");
        // Tiles of a portrait video are portrait.
        let (tw, th) = (sh["size"][0].as_f64().unwrap() / sh["cols"].as_f64().unwrap(), sh["size"][1].as_f64().unwrap() / sh["rows"].as_f64().unwrap());
        assert!(th > tw * 1.5, "{deg}: tiles {tw}x{th}");

        // convert: an upright MP4 with no rotation left in it.
        let conv = dir.join(format!("conv{deg}.mp4"));
        let c = json(&["convert", s(&p), "--out", s(&conv), "--json"]);
        assert_eq!((c["width"].as_u64(), c["height"].as_u64(), c["rotation_deg"].as_i64()), (Some(w), Some(h), Some(0)), "{deg}: {c}");
        let img = first_frame(&conv);
        assert_eq!((corner(&img, bbox(&img, RED)), corner(&img, bbox(&img, BLUE))), (red, blue), "{deg}: convert");

        // burn: subtitles at the bottom of the upright picture, watermark where asked.
        let srt = dir.join("s.srt");
        std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:02,000\nUPRIGHT\n").unwrap();
        let burned = dir.join(format!("burn{deg}.mp4"));
        let b = json(&["burn", s(&p), "--srt", s(&srt), "--watermark", "WM", "--position", "center", "--out", s(&burned), "--json"]);
        assert_eq!((b["width"].as_u64(), b["height"].as_u64(), b["rotation_deg"].as_i64()), (Some(w), Some(h), Some(0)), "{deg}: {b}");
        let bi = first_frame(&burned);
        let diff_rows = |y0: usize, y1: usize| {
            let (a, c) = (bi.luma(), img.luma());
            (y0..y1).flat_map(|y| (0..bi.w).map(move |x| y * bi.w + x)).map(|i| a[i].abs_diff(c[i]) as f64).sum::<f64>() / ((y1 - y0) * bi.w) as f64
        };
        let hh = bi.h;
        assert!(diff_rows(hh * 80 / 100, hh * 95 / 100) > 8.0, "{deg}: no subtitle near the bottom");
        assert!(diff_rows(0, hh * 15 / 100) < 2.0, "{deg}: the top changed");
        assert_eq!(corner(&bi, bbox(&bi, RED)), red, "{deg}: burn");

        // trim: packets copied, the rotation kept.
        let cut = dir.join(format!("cut{deg}.mp4"));
        let t = json(&["trim", s(&p), "--start", "0.5", "--end", "1.5", "--out", s(&cut), "--json"]);
        assert_eq!((t["width"].as_u64(), t["height"].as_u64(), t["rotation_deg"].as_i64()), (Some(w), Some(h), Some(deg as i64)), "{deg}: {t}");
        let img = first_frame(&cut);
        assert_eq!(corner(&img, bbox(&img, RED)), red, "{deg}: trim");
    }
}
