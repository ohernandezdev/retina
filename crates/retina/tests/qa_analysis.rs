mod common;

use common::{encode_av, json, run, s, tmp};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

const W: usize = 192;
const H: usize = 108;
const FPS: u32 = 24;

fn analyze(path: &Path) -> Value {
    let out = path.with_extension("analysis");
    json(&["analyze", s(path), "--scan", "full", "--profile", "general", "--out", s(&out), "--json"])
}

fn gray(x: usize, y: usize) -> u8 {
    (45 + (31 * (x / 8) + 71 * (y / 7) + 3 * x + 7 * y) % 147) as u8
}

fn draw(x: usize, y: usize, scale: f32, shift: f32) -> u8 {
    let sx = ((x as f32 - W as f32 / 2.0 - shift) / scale + 58.0).floor() as i32;
    let sy = ((y as f32 - H as f32 / 2.0) / scale + 34.0).floor() as i32;
    if (0..116).contains(&sx) && (0..68).contains(&sy) {
        return (34 + (17 * (sx / 8).pow(2) + 71 * (sy / 9) + 13 * (sx / 23) * (sy / 11)) % 189) as u8;
    }
    gray(x, y)
}

#[test]
fn qa_and_analyze_find_localized_cuts_and_blends() {
    let dir = tmp("qa-analysis", "continuity");
    for (name, transition, scale, shift) in [("scale-cut", "cut", 0.72, 0.0), ("scale-blend", "blend", 0.72, 0.0), ("position-cut", "cut", 1.0, 14.0)] {
        let path = dir.join(format!("{name}.mp4"));
        encode_av(
            &path,
            W,
            H,
            FPS,
            72,
            |f, img| {
                let mix = if transition == "blend" { (f as i32 - 24).clamp(0, 10) } else { i32::from(f >= 24) * 10 };
                for (i, pixel) in img.data.chunks_exact_mut(3).enumerate() {
                    let a = i32::from(draw(i % W, i / W, 1.0, 0.0));
                    let b = i32::from(draw(i % W, i / W, scale, shift));
                    pixel.fill(((a * (10 - mix) + b * mix) / 10) as u8);
                }
            },
            None,
        );
        let qa = json(&["qa", s(&path), "--json", "--no-audio"]);
        let q = qa["issues"].as_array().unwrap().iter().find(|i| i["kind"] == "visual_discontinuity").unwrap();
        let text = run(&["qa", s(&path), "--no-audio"]);
        let text = String::from_utf8_lossy(&text.stdout);
        assert!(text.starts_with("WARN"));
        assert!(text.contains("visual_discontinuity"));
        let a = analyze(&path);
        assert!(a["summary"].as_str().unwrap().contains("localized visual discontinuity"));
        assert!(!a["summary"].as_str().unwrap().starts_with("No change detected"));
        let cases = a["visual_discontinuities"].as_array().unwrap();
        assert_eq!(cases.len(), 1, "{cases:?}");
        assert_eq!(cases[0]["transition"], transition);
        assert_eq!(cases[0]["start_s"], q["start_s"]);
        assert_eq!(cases[0]["end_s"], q["end_s"]);
        assert!((0.95..=1.1).contains(&q["start_s"].as_f64().unwrap()));
        assert!(q["end_s"].as_f64().unwrap() < 1.55);
    }
}

#[test]
fn caption_fades_and_unrelated_inset_blend_do_not_warn() {
    let dir = tmp("qa-analysis", "local-edits");
    for caption in [true, false] {
        let path = dir.join(format!("overlay-{caption}.mp4"));
        encode_av(
            &path,
            W,
            H,
            FPS,
            90,
            |f, img| {
                let mix = (f as i32 - 24).min(60 - f as i32).clamp(0, 9);
                for (i, pixel) in img.data.chunks_exact_mut(3).enumerate() {
                    let (x, y) = (i % W, i / W);
                    let a = i32::from(gray(x, y));
                    let b = if caption {
                        // Three block glyphs over a textured picture.
                        if (26..166).contains(&x) && (58..90).contains(&y) && (x % 41 < 12 || y % 16 < 5) {
                            242
                        } else {
                            a
                        }
                    } else if (36..154).contains(&x) && (18..90).contains(&y) {
                        20 + (71 * (x / 17) + 31 * (y / 5) + 19 * x + 3 * y) as i32 % 200
                    } else {
                        a
                    };
                    pixel.fill(((a * (9 - mix) + b * mix) / 9) as u8);
                }
            },
            None,
        );
        let qa = json(&["qa", s(&path), "--no-audio", "--json"]);
        assert_eq!(qa["status"], "PASS", "{qa}");
        let analysis = analyze(&path);
        assert!(analysis["visual_discontinuities"].is_null());
        assert_eq!(analysis["localized_transitions"].as_array().unwrap().len(), 2);
    }
}

#[test]
fn moving_zoom_and_unrelated_dissolve_do_not_warn() {
    let dir = tmp("qa-analysis", "continuity-controls");
    for (name, zoom) in [("zoom.mp4", Some(false)), ("short-zoom.mp4", Some(true)), ("dissolve.mp4", None)] {
        let path = dir.join(name);
        encode_av(
            &path,
            W,
            H,
            FPS,
            72,
            |f, img| {
                for (i, pixel) in img.data.chunks_exact_mut(3).enumerate() {
                    let (x, y) = (i % W, i / W);
                    let value = if let Some(short) = zoom {
                        let scale = if short {
                            let t = (f as f64 - 24.0).clamp(0.0, 10.0) / 10.0;
                            1.0 / (1.0 + 0.32 * t * t * (3.0 - 2.0 * t))
                        } else {
                            1.0 / (1.0 + f as f64 * 0.012)
                        };
                        let zx = (W as f64 / 2.0 + (x as f64 - W as f64 / 2.0) * scale).round() as usize;
                        let zy = (H as f64 / 2.0 + (y as f64 - H as f64 / 2.0) * scale).round() as usize;
                        draw(zx, zy, 1.0, 0.0)
                    } else {
                        let mix = (f as i32 - 24).clamp(0, 10);
                        let a = i32::from(draw(x, y, 1.0, 0.0));
                        let b = 25 + (31 * (x / 17) + 77 * (y / 4) + 13 * x + 5 * y) as i32 % 190;
                        ((a * (10 - mix) + b * mix) / 10) as u8
                    };
                    pixel.fill(value);
                }
            },
            None,
        );
        let qa = json(&["qa", s(&path), "--no-audio", "--json"]);
        assert!(qa["issues"].as_array().unwrap().iter().all(|i| i["kind"] != "visual_discontinuity"), "{qa}");
        assert!(analyze(&path)["visual_discontinuities"].is_null());
    }
}

#[test]
fn full_repeat_totals_match_and_held_card_has_no_warning_or_shots() {
    let dir = tmp("qa-analysis", "repeats");
    let path = dir.join("held.mp4");
    encode_av(&path, W, H, FPS, 72, |_, img| common::bar(4, img), None);
    let qa = json(&["qa", s(&path), "--no-audio", "--json", "--brief"]);
    assert_eq!(qa["status"], "PASS");
    assert_eq!(qa["repeated_frames"], 0);
    assert_eq!(analyze(&path)["shots"], serde_json::json!([]));

    let path = dir.join("repeats.mp4");
    encode_av(&path, W, H, FPS, 168, |f, img| common::bar(3 * (f - u32::from(f % 7 == 3)), img), None);
    let qa = json(&["qa", s(&path), "--no-audio", "--json", "--brief"]);
    assert_eq!(qa["status"], "WARN");
    assert!(qa["warn"].as_array().unwrap().iter().any(|i| i[0] == "judder"));
    let text = run(&["qa", s(&path), "--no-audio"]);
    assert!(text.status.success());
    assert!(String::from_utf8_lossy(&text.stdout).contains("judder"));
    let a = analyze(&path);
    assert_eq!(a["stutter_totals"]["frames"], qa["repeated_frames"]);
    assert_eq!(a["stutter_totals"]["runs"], qa["repeat_runs"]);
    assert!(qa["repeat_runs"].as_u64().unwrap() > 20);
    assert_eq!(a["stutters"].as_array().unwrap().len(), 20);
}

#[test]
fn probe_reads_a_real_png_and_rejects_a_truncated_one() {
    let dir = tmp("qa-analysis", "png");
    let path = dir.join("still.png");
    let write = || {
        let mut png = png::Encoder::new(std::fs::File::create(&path).unwrap(), 32, 24);
        png.set_color(png::ColorType::Rgba);
        png.write_header().unwrap().write_image_data(&[180; 32 * 24 * 4]).unwrap();
    };
    write();
    let args = [
        "probe",
        "-v",
        "error",
        "-count_frames",
        "-show_entries",
        "stream=codec_name,width,height,pix_fmt,nb_read_frames:format=format_name",
        "-of",
        "json",
        s(&path),
    ];
    let p = json(&args);
    assert_eq!(p["streams"][0], serde_json::json!({"codec_name":"png","width":32,"height":24,"pix_fmt":"rgba","nb_read_frames":"1"}));
    assert_eq!(p["format"]["format_name"], "png_pipe");
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(40).unwrap();
    assert!(!run(&args).status.success());
}

#[test]
fn qa_decodes_lossless_ffv1_masters_and_refuses_unsupported_or_corrupt_input() {
    let dir = tmp("qa-analysis", "ffv1");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for (name, depth, hash) in [
        ("ffv1-v1.mkv", 8, "1b5920609498f95cdbe38a4a63c0df32777479fe342bd597aafa818ceb0137b4"),
        ("ffv1-v3.mkv", 10, "bc2fc2bceb00537ece8430e7fa53959445e14881e08fbfe0dbf48de35ade8f02"),
    ] {
        let input = fixtures.join(name);
        let qa = json(&["qa", s(&input), "--no-audio", "--json"]);
        assert_eq!(qa["status"], "PASS");
        assert_eq!(qa["video"]["codec"], "ffv1");
        assert_eq!(qa["video"]["frames_decoded"], 4);
        let mut video = retina::media::decode::Video::open(&input).unwrap();
        assert_eq!(video.info.bit_depth, depth);
        video.hi_ok = true;
        let mut decoded = Sha256::new();
        let check = video
            .decode(
                &[0, 1, 2, 3],
                32 * 24 * 3,
                |_, p| {
                    if let Some(hi) = p.hi {
                        assert_eq!(hi.depth, depth);
                        [hi.y, hi.u, hi.v].into_iter().flatten().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()
                    } else {
                        assert_eq!(depth, 8);
                        [p.y, p.u, p.v].concat()
                    }
                },
                |_, bytes| decoded.update(bytes),
            )
            .unwrap();
        assert_eq!(check, 4);
        assert_eq!(format!("{:x}", decoded.finalize()), hash);
    }

    let rgb = fixtures.join("ffv1-rgb.mkv");
    let (exit, report) = common::json_any(&["qa", s(&rgb), "--no-audio", "--json"]);
    assert_eq!(exit, Some(1));
    assert_eq!(report["unsupported"]["detected"], "FFV1 pixel layout");

    let input = fixtures.join("ffv1-v3.mkv");
    let source = retina::media::decode::Video::open(&input).unwrap();
    let packet = source.track().samples[1];
    let mut bytes = std::fs::read(input).unwrap();
    bytes[(packet.offset + u64::from(packet.size) / 2) as usize] ^= 0x80;
    let damaged = dir.join("corrupt.mkv");
    std::fs::write(&damaged, bytes).unwrap();
    let (exit, report) = common::json_any(&["qa", s(&damaged), "--no-audio", "--json"]);
    assert_ne!(exit, Some(0), "{report}");
    assert!(report["error"].as_str().is_some_and(|e| e.contains("CRC")) || report["status"] == "FAIL", "{report}");
}
