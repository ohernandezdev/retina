//! Burnt overlays follow the output frames through a held picture, Matroska and
//! WebM keep their display shape, and text the font cannot draw is refused.
mod common;
use common::*;
use retina::media::mp4::Mp4;
use std::path::{Path, PathBuf};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn write(p: &Path, text: &str) {
    std::fs::write(p, text).unwrap();
}

/// Mean absolute luma difference over rows `y0..y1` and columns `x0..x1` of two `w`-wide frames.
fn region_diff(a: &[u8], b: &[u8], w: usize, (x0, x1): (usize, usize), (y0, y1): (usize, usize)) -> f64 {
    let mut sum = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            sum += a[y * w + x].abs_diff(b[y * w + x]) as u64;
        }
    }
    sum as f64 / ((x1 - x0) * (y1 - y0)) as f64
}

/// The presentation times of a video's frames, from its first one.
fn times(p: &Path) -> Vec<f64> {
    let src = retina::video::probe(p).unwrap();
    src.pts.iter().map(|t| t - src.pts[0]).collect()
}

/// A real Chrome screen recording (canvas.captureStream + MediaRecorder VP9) holds one picture
/// from 0.975 s to 4.021 s. A subtitle shown only from 1.6 to 3.3 s must be on every output
/// frame of that time and on no other (onset and expiry inside the hold); a watermark is on
/// every frame.
#[test]
fn a_subtitle_inside_a_held_picture_is_burnt_on_every_frame_of_its_time() {
    let d = tmp("overlay_geometry", "held");
    let src = fixture("chrome_static_hold.webm");
    let srt = d.join("c.srt");
    write(&srt, "1\n00:00:01,600 --> 00:00:03,300\nImportant information\n");
    let plain = d.join("plain.mp4");
    let burnt = d.join("burnt.mp4");
    let marked = d.join("marked.mp4");
    json(&["convert", s(&src), "-o", s(&plain), "--json"]);
    json(&["burn", s(&src), "--watermark", "R17", "--position", "tl", "-o", s(&marked), "--json"]);
    let j = json(&["burn", s(&src), "--srt", s(&srt), "--watermark", "R17", "--position", "tl", "-o", s(&burnt), "--json"]);
    assert_eq!(j["subtitles"], 1);
    let (a, b) = (frames_luma(&burnt), frames_luma(&plain));
    let t = times(&burnt);
    assert_eq!(a.len(), b.len());
    assert_eq!(a.len(), t.len());
    let (w, h) = (640, 360);
    let inside: Vec<usize> = (0..t.len()).filter(|&i| (1.6..3.3).contains(&t[i])).collect();
    let captioned: Vec<usize> = (0..a.len()).filter(|&i| region_diff(&a[i], &b[i], w, (0, w), (250, h)) > 3.0).collect();
    // The picture is held from 0.975 to 4.021 s: frames before 1.6 and after 3.3 s show it too.
    let held_after: Vec<usize> = (0..t.len()).filter(|&i| (3.3..4.0).contains(&t[i])).collect();
    assert!(inside.len() >= 15 && held_after.len() >= 6, "frames inside the cue {inside:?}, after it in the hold {held_after:?}");
    assert_eq!(captioned, inside, "frames with the caption, against the frames of its time (times {t:?})");
    // The watermark is drawn once on every frame, also where the caption comes and goes in
    // the hold (a frame drawn again starts from the picture without overlays).
    let m = frames_luma(&marked);
    for i in 0..a.len() {
        assert!(region_diff(&a[i], &b[i], w, (14, 44), (14, 40)) > 3.0, "frame {i} at {:.3} s has no watermark", t[i]);
        assert!(region_diff(&a[i], &m[i], w, (14, 44), (14, 40)) < 1.0, "frame {i} at {:.3} s: the watermark differs from a watermark alone", t[i]);
    }
}

/// The same with the cue entirely between two output frames of the hold: nothing is drawn,
/// and the frames on either side are the plain picture.
#[test]
fn a_subtitle_between_two_frames_of_a_hold_shows_on_none() {
    let d = tmp("overlay_geometry", "between");
    let src = fixture("chrome_static_hold.webm");
    let plain = d.join("plain.mp4");
    json(&["convert", s(&src), "-o", s(&plain), "--json"]);
    let t = times(&plain);
    // A cue from just after one frame of the hold to just before the next (beyond the 1.5 ms
    // that frame times are allowed to be off by).
    let k = (0..t.len()).find(|&i| t[i] > 2.0).unwrap();
    let (a_ms, b_ms) = ((t[k - 1] * 1000.0).floor() as u32 + 5, (t[k] * 1000.0).floor() as u32 - 5);
    assert!(a_ms < b_ms);
    let srt = d.join("c.srt");
    write(&srt, &format!("1\n00:00:{:02},{:03} --> 00:00:{:02},{:03}\nNever seen\n", a_ms / 1000, a_ms % 1000, b_ms / 1000, b_ms % 1000));
    let burnt = d.join("burnt.mp4");
    json(&["burn", s(&src), "--srt", s(&srt), "-o", s(&burnt), "--json"]);
    let (a, b) = (frames_luma(&burnt), frames_luma(&plain));
    for i in 0..a.len() {
        assert!(region_diff(&a[i], &b[i], 640, (0, 640), (250, 360)) < 1.0, "frame {i} shows a cue that is not on at its time");
    }
}

/// The stated pixel shape of each Matroska/WebM fixture: an FFmpeg-scaled VP9 WebM
/// (DisplayWidth 128 for 96×72 coded), an x264 MKV with `setsar=64/45` (DisplayUnit 3, 256:135),
/// the same MKV with its display fields voided (the shape then comes from the SPS), and with a
/// display ratio of 256:180 that overrides the SPS (16:15, as FFmpeg reads it).
const SHAPES: [(&str, (u32, u32), u32, u32); 4] = [
    ("vp9_scaled_4x3.webm", (4, 3), 128, 72),
    ("h264_sar64x45.mkv", (64, 45), 90, 48),
    ("h264_sar64x45_sps_only.mkv", (64, 45), 90, 48),
    ("h264_display16x15.mkv", (16, 15), 68, 48),
];

fn shape_of(p: &Path) -> ((u32, u32), f64) {
    let m = Mp4::open(p).unwrap();
    let v = m.video().unwrap();
    (v.entry().pixel_aspect(), v.tkhd_w)
}

#[test]
fn matroska_and_webm_keep_their_display_shape_through_every_edit() {
    let d = tmp("overlay_geometry", "shape");
    for (name, sar, dw, dh) in SHAPES {
        let src = fixture(name);
        let (got, _) = shape_of(&src);
        assert_eq!(got, sar, "{name}: pixel aspect ratio read");
        let coded_w = Mp4::open(&src).unwrap().video().unwrap().entry().width as f64;
        let shown = coded_w * sar.0 as f64 / sar.1 as f64;
        // Rendered to square pixels at the displayed size.
        for (cmd, extra) in [("convert", vec![]), ("burn", vec!["--watermark", "R17"])] {
            let out = d.join(format!("{name}.{cmd}.mp4"));
            let mut args = vec![cmd, s(&src)];
            args.extend(extra);
            args.extend(["-o", s(&out), "--json"]);
            let j = json(&args);
            assert_eq!((j["width"].as_u64().unwrap() as u32, j["height"].as_u64().unwrap() as u32), (dw, dh), "{name} {cmd}");
            assert_eq!(shape_of(&out).0, (1, 1), "{name} {cmd}: square pixels out");
        }
        // Cut from the second frame (the H.264 cuts are encoded again) and whole (copied):
        // the same pixel shape, in `pasp` and the stream, and the displayed track width.
        for (tag, args) in [("cut", vec!["--start-frame", "1"]), ("whole", vec![])] {
            let out = d.join(format!("{name}.{tag}.mp4"));
            let mut a = vec!["trim", s(&src)];
            a.extend(args);
            a.extend(["-o", s(&out), "--json"]);
            json(&a);
            let (got, tkhd) = shape_of(&out);
            assert_eq!(got, sar, "{name} {tag}: pixel aspect ratio written");
            assert!((tkhd - shown).abs() <= 1.0, "{name} {tag}: track width {tkhd}, displayed {shown}");
            let m = Mp4::open(&out).unwrap();
            let e = m.video().unwrap().entry();
            assert!(e.raw.windows(4).any(|w| w == b"pasp"), "{name} {tag}: no pasp box");
            // An H.264 stream states the same ratio in its parameters (copied, or encoded again
            // with it), also where the container overrides the source's SPS.
            if e.codec == "h264" {
                let mut sars: Vec<(u32, u32)> = vec![];
                let cfg = retina::media::h264::parse_avcc(&e.config).unwrap();
                sars.extend(cfg.sps.iter().map(|s| retina::media::h264::parse_sps(s).unwrap().sar));
                // avc3: the parameter sets travel in the key frames.
                let v = m.video().unwrap();
                let mut f = std::fs::File::open(&out).unwrap();
                for smp in v.samples.iter().filter(|s| s.sync) {
                    use std::io::{Read, Seek, SeekFrom};
                    let mut b = vec![0u8; smp.size as usize];
                    f.seek(SeekFrom::Start(smp.offset)).unwrap();
                    f.read_exact(&mut b).unwrap();
                    let mut i = 0;
                    while i + 4 <= b.len() {
                        let n = u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as usize;
                        let nal = &b[i + 4..(i + 4 + n).min(b.len())];
                        if nal.first().is_some_and(|h| h & 0x1F == 7) {
                            sars.push(retina::media::h264::parse_sps(nal).unwrap().sar);
                        }
                        i += 4 + n;
                    }
                }
                assert!(!sars.is_empty(), "{name} {tag}: no SPS");
                let expect = if tag == "whole" && name == "h264_display16x15.mkv" { (64, 45) } else { sar };
                for s in sars {
                    assert_eq!(retina::media::mp4::bounded_ratio(s.0.max(1), s.1.max(1), 65_535), expect, "{name} {tag}: SPS ratio");
                }
            }
        }
        // A join with itself keeps the shape.
        let joined = d.join(format!("{name}.join.mp4"));
        json(&["concat", s(&src), s(&src), "-o", s(&joined), "--json"]);
        assert_eq!(shape_of(&joined).0, sar, "{name}: joined");
    }
    // A join with a square-pixel clip of the same coded size is refused, naming both shapes.
    let square = d.join("square.mp4");
    encode_av(&square, 64, 48, 10, 10, bar, None);
    let (code, j) = json_any(&["concat", s(&fixture("h264_sar64x45.mkv")), s(&square), "-o", s(&d.join("mixed.mp4")), "--json"]);
    assert_eq!(code, Some(1));
    let e = j["error"].as_str().unwrap();
    assert!(e.contains("pixel aspect ratio of 1:1") && e.contains("64:45"), "{e}");
}

/// A small CFR H.264 video to burn text into.
fn clip(d: &Path) -> PathBuf {
    let p = d.join("in.mp4");
    encode_av(&p, 192, 108, 10, 20, bar, None);
    p
}

#[test]
fn text_the_font_cannot_draw_is_refused_with_its_code_point() {
    let d = tmp("overlay_geometry", "glyphs");
    let input = clip(&d);
    let out = d.join("out.mp4");
    let srt = d.join("zh.srt");
    write(&srt, "1\n00:00:00,100 --> 00:00:00,900\nHello\n\n2\n00:00:01,000 --> 00:00:01,800\n你好世界\n");
    let (code, j) = json_any(&["burn", s(&input), "--srt", s(&srt), "-o", s(&out), "--json"]);
    assert_eq!(code, Some(1), "{j}");
    let u = &j["unsupported"];
    assert_eq!(u["kind"], "glyph", "{j}");
    assert_eq!(u["code_point"], "U+4F60");
    assert_eq!(u["character"], "你");
    assert_eq!(u["in"], "subtitle");
    assert_eq!(u["cue"], 2);
    assert_eq!(u["cue_start_s"], 1.0);
    assert!(j["error"].as_str().unwrap().contains("U+4F60"), "{j}");
    assert!(!out.exists(), "nothing is written");
    // A watermark in Chinese, and right-to-left text the font partly has.
    let (code, j) = json_any(&["burn", s(&input), "--watermark", "版权 R17", "-o", s(&out), "--json"]);
    assert_eq!((code, &j["unsupported"]["code_point"], &j["unsupported"]["in"]), (Some(1), &"U+7248".into(), &"watermark".into()), "{j}");
    let ar = d.join("ar.srt");
    write(&ar, "1\n00:00:00,100 --> 00:00:00,900\nسلام\n");
    let (code, j) = json_any(&["burn", s(&input), "--srt", s(&ar), "-o", s(&out), "--json"]);
    assert_eq!((code, &j["unsupported"]["code_point"]), (Some(1), &"U+0633".into()), "{j}");
    assert!(!out.exists());
    // Marks that must sit on their letter: a decomposed accent, and Lao (the font has both).
    for (text, cp) in [("Cafe\u{301}", "U+0301"), ("ສະບາຍດີ", "U+0EAA")] {
        let f = d.join("marks.srt");
        write(&f, &format!("1\n00:00:00,100 --> 00:00:00,900\n{text}\n"));
        let (code, j) = json_any(&["burn", s(&input), "--srt", s(&f), "-o", s(&out), "--json"]);
        assert_eq!((code, &j["unsupported"]["code_point"]), (Some(1), &cp.into()), "{j}");
    }
    // The precomposed letter is drawn.
    let f = d.join("nfc.srt");
    write(&f, "1\n00:00:00,100 --> 00:00:00,900\nCaf\u{e9}\n");
    json(&["burn", s(&input), "--srt", s(&f), "-o", s(&out), "--json"]);
    // The cue is named by its number in the file, whatever was skipped before it (a cue of no
    // length, a cue of invisible marks only).
    let skip = d.join("skip.srt");
    write(&skip, "1\n00:00:00,500 --> 00:00:00,500\nNothing\n\n2\n00:00:01,000 --> 00:00:01,500\n\u{200B}\n\n3\n00:00:01,600 --> 00:00:01,900\n世界\n");
    let (code, j) = json_any(&["burn", s(&input), "--srt", s(&skip), "-o", s(&out), "--json"]);
    assert_eq!((code, &j["unsupported"]["cue"], &j["unsupported"]["cue_start_s"]), (Some(1), &3.into(), &1.6.into()), "{j}");
}

/// An SRT file that is not UTF-8 is read as Windows-1252: its curly quotes, dash and euro sign
/// are those characters, not C1 controls that the font's Mac Roman table draws as other letters.
#[test]
fn a_windows_1252_subtitle_draws_its_own_characters() {
    let d = tmp("overlay_geometry", "cp1252");
    let input = clip(&d);
    let legacy = d.join("legacy.srt");
    std::fs::write(&legacy, b"1\n00:00:00,000 --> 00:00:02,000\nIt\x92s \x93quoted\x94 \x96 \x80 5\n").unwrap();
    let utf8 = d.join("utf8.srt");
    write(&utf8, "1\n00:00:00,000 --> 00:00:02,000\nIt\u{2019}s \u{201C}quoted\u{201D} \u{2013} \u{20AC} 5\n");
    let (a, b) = (d.join("legacy.mp4"), d.join("utf8.mp4"));
    json(&["burn", s(&input), "--srt", s(&legacy), "-o", s(&a), "--json"]);
    json(&["burn", s(&input), "--srt", s(&utf8), "-o", s(&b), "--json"]);
    assert_eq!(frames_luma(&a), frames_luma(&b));
}

#[test]
fn text_in_a_covered_script_is_drawn_and_invisible_marks_are_left_out() {
    let d = tmp("overlay_geometry", "covered");
    let input = clip(&d);
    let burn = |text: &str, name: &str| {
        let srt = d.join(format!("{name}.srt"));
        write(&srt, &format!("1\n00:00:00,000 --> 00:00:02,000\n{text}\n"));
        let out = d.join(format!("{name}.mp4"));
        json(&["burn", s(&input), "--srt", s(&srt), "-o", s(&out), "--json"]);
        frames_luma(&out)
    };
    // Cyrillic, Greek and Armenian: each text gives its own picture (boxes would all match).
    let ru = burn("Привет, мир", "ru");
    let ru2 = burn("Пока, друзья", "ru2");
    let el = burn("Γειά σου κόσμε", "el");
    let hy = burn("Բարեւ աշխարհ", "hy");
    let plain = d.join("plain.mp4");
    json(&["convert", s(&input), "-o", s(&plain), "--json"]);
    let p = frames_luma(&plain);
    let cap = |f: &Vec<Vec<u8>>, g: &Vec<Vec<u8>>| region_diff(&f[5], &g[5], 192, (0, 192), (60, 108));
    for (n, f) in [("ru", &ru), ("ru2", &ru2), ("el", &el), ("hy", &hy)] {
        assert!(cap(f, &p) > 2.0, "{n}: no subtitle drawn");
    }
    assert!(cap(&ru, &ru2) > 1.0 && cap(&ru, &el) > 1.0 && cap(&el, &hy) > 1.0, "different texts draw the same picture");
    // A zero-width space and a left-to-right mark are not drawn as boxes: the same picture.
    let zw = burn("Hello\u{200B} world\u{200E}", "zw");
    let latin = burn("Hello world", "latin");
    assert_eq!(zw, latin);
    // A C1 control in a UTF-8 file is not drawn as the letter the font's Mac Roman table has.
    assert_eq!(burn("Hello\u{92} world", "c1"), latin);
    // A tab still separates words.
    assert_eq!(burn("Hello\tworld", "tab"), latin);
}

/// A real Chrome recording whose Web Audio source was suspended for 1.5 s while the picture
/// went on: the decoded sound is placed back to back, and the JSON says so.
#[test]
fn a_jump_in_the_audio_timestamps_is_reported() {
    let d = tmp("overlay_geometry", "gap");
    let out = d.join("gap.mp4");
    let j = json(&["convert", s(&fixture("mediarecorder_audio_gap.webm")), "-o", s(&out), "--json"]);
    let notes: Vec<&str> = j["notes"].as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect();
    let gap = notes.iter().find(|n| n.contains("jumps")).unwrap_or_else(|| panic!("no note of the jump: {notes:?}"));
    assert!(gap.contains("jumps 1.523 s ahead at 1.027 s") && gap.contains("early"), "{gap}");
    // The jump is placed on the presentation clock: a cut that ends before it has no note.
    let j = json(&["trim", s(&fixture("mediarecorder_audio_gap.webm")), "--start", "0.96", "--end", "1.0", "-o", s(&d.join("before.mp4")), "--json"]);
    assert!(!j["notes"].as_array().into_iter().flatten().any(|n| n.as_str().unwrap().contains("jumps")), "{j}");
    // An ordinary recording has no such note.
    let j = json(&["convert", s(&fixture("mediarecorder_vp9_opus.webm")), "-o", s(&d.join("plain.mp4")), "--json"]);
    assert!(!j["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("jumps")), "{j}");
}
