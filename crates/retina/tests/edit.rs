//! Editing commands, end to end on small generated videos: `trim`, `concat`, `mux`,
//! `convert`, `burn`. No external program runs; outputs are checked frame by frame against
//! the pictures that were rendered.

mod common;

use common::*;
use retina::util::Rgb;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn t(name: &str) -> PathBuf {
    tmp("retina_edit", name)
}

/// 512×240, 30 fps, 4 s, a bar that says which frame it is (4 px a frame, never wrapping), a
/// 440 Hz tone (silent 1-2 s); the rendered pictures' luma is the truth.
fn source() -> &'static (PathBuf, Vec<Vec<u8>>) {
    static V: OnceLock<(PathBuf, Vec<Vec<u8>>)> = OnceLock::new();
    V.get_or_init(|| {
        let p = t("fixture").join("src.mp4");
        let mut pics = vec![];
        let snd = sound(4.0, |t| if (1.0..2.0).contains(&t) { 0.0 } else { sine(t, 440.0, 0.3) });
        encode_av(
            &p,
            512,
            240,
            30,
            120,
            |f, img| {
                bar(f, img);
                pics.push(img.luma());
            },
            Some(&snd),
        );
        (p, pics)
    })
}

/// Every decoded frame of `video` shows rendered pictures `first..first + n`, in order.
fn assert_frames(video: &Path, expect: &[usize]) {
    let pics = &source().1;
    let got = frames_luma(video);
    assert_eq!(got.len(), expect.len(), "{}: frame count", video.display());
    for (k, (g, &e)) in got.iter().zip(expect).enumerate() {
        let w = which(g, pics);
        assert_eq!(w, e, "{}: frame {k} shows picture {w}, wanted {e}", video.display());
        assert!(mean_diff(g, &pics[e]) < 1.5, "{}: frame {k} is not a clean copy ({:.2})", video.display(), mean_diff(g, &pics[e]));
    }
}

fn audio_of(v: &Value) -> Value {
    v["audio"].clone()
}

#[test]
fn trim_renders_hidden_references_and_copies_keyframe_cuts() {
    let out = t("trim").join("cut.mp4");
    // 1.5 s is half way into a GOP (key frames every second).
    let m = json(&["trim", s(&source().0), "--start", "1.5", "--end", "3.2", "-o", s(&out), "--json"]);
    assert_eq!(m["reencoded"], true);
    assert_eq!(m["frames"], 51);
    assert_eq!(m["hidden_lead_frames"], 0);
    assert_eq!(m["duration_s"].as_f64(), Some(1.7));
    assert_frames(&out, &(45..96).collect::<Vec<_>>());
    // The audio is cut with the picture: 1.7 s, and the silence that was at 1-2 s is at 0-0.5 s.
    let a = json(&["audio", s(&out), "--json"]);
    assert!((a["audio"]["duration_s"].as_f64().unwrap() - 1.7).abs() < 0.03, "{}", a["audio"]["duration_s"]);
    let sil = a["audio"]["silences"].as_array().unwrap();
    assert!(sil.len() == 1 && sil[0][0].as_f64().unwrap() < 0.02 && (sil[0][1].as_f64().unwrap() - 0.5).abs() < 0.05, "{sil:?}");
    // `clip` is the same command; --snap-keyframe starts on the key frame instead.
    let snap = t("trim").join("snap.mp4");
    let m = json(&["clip", s(&source().0), "--start", "1.5", "--end", "2.0", "--snap-keyframe", "-o", s(&snap), "--json"]);
    assert_eq!((m["start_s"].as_f64(), m["hidden_lead_frames"].as_u64()), (Some(1.0), Some(0)));
    assert_frames(&snap, &(30..60).collect::<Vec<_>>());
    assert_eq!(m["reencoded"], false);
    // The packets are byte-for-byte those of the source.
    let (a, b) = (retina::media::mp4::Mp4::open(&source().0).unwrap(), retina::media::mp4::Mp4::open(&snap).unwrap());
    let (va, vb) = (a.video().unwrap(), b.video().unwrap());
    assert_eq!(a.read_sample(&va.samples[30]).unwrap(), b.read_sample(&vb.samples[0]).unwrap());

    // Bad ranges are clean errors.
    let (code, e) = json_any(&["trim", s(&source().0), "--start", "3", "--end", "2", "-o", s(&snap), "--json"]);
    assert_eq!(code, Some(1));
    assert!(e["error"].as_str().unwrap().contains("--start"), "{e}");
    let (code, e) = json_any(&["trim", s(&source().0), "--start", "9", "-o", s(&snap), "--json"]);
    assert!(code == Some(1) && e["error"].as_str().unwrap().contains("no frame"), "{e}");
}

#[test]
fn concat_joins_trimmed_clips_frame_exactly_with_their_audio() {
    let d = t("concat");
    let (a, b, c, out) = (d.join("a.mp4"), d.join("b.mp4"), d.join("c.mp4"), d.join("abc.mp4"));
    json(&["trim", s(&source().0), "--start", "0.5", "--end", "1.2", "-o", s(&a), "--json"]);
    json(&["trim", s(&source().0), "--start", "2.4", "--end", "3.0", "-o", s(&b), "--json"]);
    json(&["trim", s(&source().0), "--start", "3.5", "-o", s(&c), "--json"]);
    let m = json(&["concat", s(&a), s(&b), s(&c), "-o", s(&out), "--json"]);
    assert_eq!(m["reencoded"], false);
    let expect: Vec<usize> = (15..36).chain(72..90).chain(105..120).collect();
    assert_eq!(m["frames"], expect.len());
    assert_frames(&out, &expect);
    let au = audio_of(&json(&["audio", s(&out), "--json"]));
    assert!((au["duration_s"].as_f64().unwrap() - expect.len() as f64 / 30.0).abs() < 0.05, "{au}");
    // Clips with other video parameters are refused with a hint.
    let small = d.join("small.mp4");
    json(&["convert", s(&a), "--width", "160", "-o", s(&small), "--json"]);
    let (code, e) = json_any(&["concat", s(&a), s(&small), "-o", s(&d.join("bad.mp4")), "--json"]);
    assert_eq!(code, Some(1));
    assert!(e["error"].as_str().unwrap().contains("retina convert"), "{e}");
}

#[test]
fn mux_strips_adds_and_replaces_audio() {
    let d = t("mux");
    let (silent, wav, withwav, back) = (d.join("silent.mp4"), d.join("tone.wav"), d.join("wav.mp4"), d.join("back.mp4"));
    let m = json(&["mux", s(&source().0), "--strip-audio", "-o", s(&silent), "--json"]);
    assert!(m["audio"].is_null());
    assert_frames(&silent, &(0..120).collect::<Vec<_>>());
    // A 6 s WAV on a 4 s video: cut to the video and written as lossless FLAC.
    retina::media::audio::write_wav(&sound(6.0, |t| sine(t, 300.0, 0.4)), &wav).unwrap();
    let m = json(&["mux", s(&silent), "--audio", s(&wav), "-o", s(&withwav), "--json"]);
    assert_eq!(m["audio_mode"], "flac");
    assert_eq!(m["audio"]["codec"], "flac");
    assert!(m["notes"].to_string().contains("cut to the video"));
    let au = audio_of(&json(&["audio", s(&withwav), "--json"]));
    assert!((au["duration_s"].as_f64().unwrap() - 4.0).abs() < 0.03 && au["silences"].as_array().unwrap().is_empty(), "{au}");
    // Audio from another MP4 is copied, packets untouched.
    let m = json(&["mux", s(&silent), "--audio", s(&source().0), "-o", s(&back), "--json"]);
    assert_eq!(m["audio_mode"], "copied");
    let au = audio_of(&json(&["audio", s(&back), "--json"]));
    assert!(au["silences"].as_array().unwrap().len() == 1, "{au}");
    let (code, e) = json_any(&["mux", s(&silent), "-o", s(&back), "--json"]);
    assert!(code == Some(1) && e["error"].as_str().unwrap().contains("nothing to do"), "{e}");
}

#[test]
fn convert_resizes_retimes_and_writes_gif_and_webp() {
    let d = t("convert");
    let small = d.join("small.mp4");
    let m = json(&["convert", s(&source().0), "--width", "256", "-o", s(&small), "--json"]);
    assert_eq!((m["width"].as_u64(), m["height"].as_u64(), m["frames"].as_u64()), (Some(256), Some(120), Some(120)));
    assert_eq!(m["audio_mode"], "copied");
    assert_eq!(m["reencoded"], true);
    // Twice as fast at 15 fps: 2 s, every fourth source frame; the audio is dropped.
    let fast = d.join("fast.mp4");
    let m = json(&["convert", s(&source().0), "--speed", "2", "--fps", "15", "-o", s(&fast), "--json"]);
    assert_eq!((m["frames"].as_u64(), m["duration_s"].as_f64()), (Some(30), Some(2.0)));
    assert_eq!(m["audio_mode"], "none");
    assert!(m["notes"].to_string().contains("dropped"), "{m}");
    assert!(m["audio"].is_null());
    assert_frames(&fast, &(0..30).map(|k| k * 4).collect::<Vec<_>>());
    // Animations: real GIF and WebP files of the asked size.
    let gif = d.join("a.gif");
    let m = json(&["convert", s(&source().0), "--width", "256", "--fps", "10", "-o", s(&gif), "--json"]);
    assert_eq!((m["format"].as_str(), m["frames"].as_u64()), (Some("gif"), Some(40)));
    let b = std::fs::read(&gif).unwrap();
    assert_eq!(&b[0..6], b"GIF89a");
    assert_eq!((u16::from_le_bytes([b[6], b[7]]), u16::from_le_bytes([b[8], b[9]])), (256, 120));
    let webp = d.join("a.webp");
    let m = json(&["convert", s(&source().0), "-o", s(&webp), "--json"]);
    assert_eq!((m["format"].as_str(), m["width"].as_u64(), m["fps"].as_f64()), (Some("webp"), Some(512), Some(15.0)));
    let b = std::fs::read(&webp).unwrap();
    assert!(&b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" && b.windows(4).any(|w| w == b"ANIM"), "not an animated WebP");
    let (code, e) = json_any(&["convert", s(&source().0), "-o", s(&d.join("x.avi")), "--json"]);
    assert!(code == Some(1) && e["error"].as_str().unwrap().contains(".mp4, .gif or .webp"), "{e}");
}

/// How many pixels of a region differ by more than 40 grey levels between two frames.
fn changed(a: &Rgb, b: &Rgb, x0: usize, y0: usize, w: usize, h: usize) -> usize {
    let r = retina::util::Rect::new(x0 as i32, y0 as i32, (x0 + w) as i32, (y0 + h) as i32);
    a.crop(&r).luma().iter().zip(b.crop(&r).luma()).filter(|(p, q)| p.abs_diff(*q) > 40).count()
}

#[test]
fn burn_draws_subtitles_during_their_cue_and_a_watermark_throughout() {
    let d = t("burn");
    let srt = d.join("subs.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\n<i>Hello</i> agent\n\n2\n00:00:03,000 --> 00:00:03,500\nSecond line\n").unwrap();
    let out = d.join("subbed.mp4");
    let m = json(&["burn", s(&source().0), "--srt", s(&srt), "--watermark", "RETINA", "--position", "tl", "-o", s(&out), "--json"]);
    assert_eq!((m["subtitles"].as_u64(), m["frames"].as_u64(), m["audio_mode"].as_str()), (Some(2), Some(120), Some("copied")));
    let src = retina::video::probe(&out).unwrap();
    let orig = retina::video::probe(&source().0).unwrap();
    let get = |s: &retina::backend::VideoSource, f: u32| retina::video::fetch_frames(s, &[f]).unwrap().pop().unwrap();
    // The subtitle box sits at the bottom centre: dark box, white text, only during the cue.
    let (sub, before) = (get(&src, 45), get(&src, 15));
    let (o45, o15) = (get(&orig, 45), get(&orig, 15));
    assert!(changed(&sub, &o45, 0, 180, 512, 60) > 60, "no subtitle at 1.5 s: {}", changed(&sub, &o45, 0, 180, 512, 60));
    assert!(changed(&before, &o15, 0, 180, 512, 60) < 5, "a subtitle outside its cue");
    // The watermark is at the top left on every frame.
    for f in [5, 60, 110] {
        let n = changed(&get(&src, f), &get(&orig, f), 0, 0, 120, 40);
        assert!(n > 30, "no watermark at frame {f}: {n}");
    }
    // Elsewhere the picture is the source's.
    assert!(changed(&sub, &o45, 0, 60, 512, 100) < 5);
    let (code, e) = json_any(&["burn", s(&source().0), "-o", s(&out), "--json"]);
    assert!(code == Some(1) && e["error"].as_str().unwrap().contains("nothing to burn"), "{e}");
}

#[test]
fn srt_parsing_handles_tags_crlf_and_webvtt_times() {
    let cues = retina::edit::parse_srt(
        "\u{feff}1\r\n00:00:01,500 --> 00:00:02,250\r\n<b>Bold</b> {\\an8}text\r\nline two\r\n\r\n2\r\n00:01:00.000 --> 00:01:01.000\r\nvtt style\r\n",
    )
    .unwrap();
    assert_eq!(cues.len(), 2);
    assert_eq!((cues[0].start, cues[0].end), (1.5, 2.25));
    assert_eq!(cues[0].text, "Bold text\nline two");
    assert_eq!(cues[1].start, 60.0);
    assert!(retina::edit::parse_srt("nothing here").is_err());
}
