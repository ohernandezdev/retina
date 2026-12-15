//! Every edit that cannot copy a whole audio track writes one exact sample timeline
//! once, as FLAC (lossless, played by Chromium, Firefox and Safari); re-encoded pictures keep
//! their display shape.
mod common;
use common::*;
use retina::media::{
    audio::{self, Pcm},
    encode::{EncodeOpts, H264Writer},
    mp4::Mp4,
    mux,
};
use retina::util::Rgb;
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// A one-picture H.264 video lasting `samples` 48 kHz samples.
fn card(samples: u32) -> mux::OutTrack {
    let mut enc = H264Writer::new(64, 48, 25., &EncodeOpts::default()).unwrap();
    enc.push_rgb(&Rgb::new(64, 48)).unwrap();
    let mut v = enc.into_track().unwrap();
    v.timescale = 48000;
    v.samples[0].duration = samples;
    v
}

/// A short tone burst at `[a, b)` seconds in `seconds` of silence, at `rate` Hz.
fn burst(seconds: f64, rate: u32, a: f64, b: f64) -> Pcm {
    let n = (seconds * rate as f64).round() as usize;
    let samples = (0..n)
        .map(|i| {
            let t = i as f64 / rate as f64;
            if t >= a && t < b {
                sine(t, 997., 0.4)
            } else {
                0.
            }
        })
        .collect();
    Pcm { channel_mask: 0, rate, channels: 1, samples, codec: "pcm".into() }
}

fn close(a: &[f32], b: &[f32], what: &str) {
    assert_eq!(a.len(), b.len(), "{what}: length");
    let worst = a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max);
    assert!(worst <= 1. / 32768. + 1e-6, "{what}: differs by {worst}");
}

/// the default join of AAC clips was 16-bit `ipcm`, which Firefox plays as silence.
#[test]
fn default_aac_join_is_lossless_and_browser_playable() {
    let dir = tmp("audio_edits", "join");
    let (src, joined) = (fixture("hevc_open_gop.mp4"), dir.join("joined.mp4"));
    let j = json(&["concat", s(&src), s(&src), "-o", s(&joined), "--json"]);
    assert_eq!((j["audio_mode"].as_str(), j["audio"]["codec"].as_str()), (Some("flac"), Some("flac")), "{j}");
    let one = audio::decode_file(&src).unwrap().unwrap();
    let two = audio::decode_file(&joined).unwrap().unwrap();
    assert_eq!((two.rate, two.channels, two.frames()), (one.rate, one.channels, 192_000));
    let half = 96_000 * one.channels;
    close(&two.samples[..half], &one.samples[..half], "first clip");
    close(&two.samples[half..], &one.samples[..half], "second clip");
}

/// a muted clip before an AAC cut became an empty edit that
/// libavformat 63 and Chromium resolved by dropping the cut's only sound.
#[test]
fn leading_mute_keeps_the_last_sound() {
    let dir = tmp("audio_edits", "mute");
    let [cut, mute, joined] = ["cut", "mute", "joined"].map(|p| dir.join(format!("{p}.mp4")));
    json(&["trim", s(&fixture("hevc_open_gop.mp4")), "--end-frame", "1", "-o", s(&cut), "--json"]);
    json(&["mux", s(&cut), "--strip-audio", "-o", s(&mute), "--json"]);
    let j = json(&["concat", s(&mute), s(&cut), "-o", s(&joined), "--json"]);
    assert_eq!(j["audio_mode"], "flac", "{j}");
    let m = Mp4::open(&joined).unwrap();
    assert!(m.audio().unwrap().edits.iter().all(|e| e.media_time >= 0), "the silence is samples, not an empty edit: {:?}", m.audio().unwrap().edits);
    let c = audio::decode_file(&cut).unwrap().unwrap();
    let p = audio::decode_file(&joined).unwrap().unwrap();
    assert_eq!(p.frames(), 2 * c.frames());
    let half = c.samples.len();
    assert!(p.samples[..half].iter().all(|&x| x == 0.));
    close(&p.samples[half..], &c.samples, "the cut after the mute");
}

/// past 648 samples a short WAV became Opus, and browsers skipped its opening twice.
#[test]
fn the_opening_survives_at_every_length() {
    let dir = tmp("audio_edits", "opening");
    let (src, wav, out) = (dir.join("src.mp4"), dir.join("pulse.wav"), dir.join("out.mp4"));
    audio::write_wav(&burst(1., 48000, 0.001, 0.004), &wav).unwrap();
    let pulse = audio::decode_file(&wav).unwrap().unwrap();
    for n in [312, 648, 649, 960, 4800, 48000] {
        mux::write(&src, &[card(n)], &[]).unwrap();
        let j = json(&["mux", s(&src), "--audio", s(&wav), "-o", s(&out), "--json"]);
        assert_eq!(j["audio_mode"], "flac", "{n}: {j}");
        let p = audio::decode_file(&out).unwrap().unwrap();
        assert!(p.samples == pulse.samples[..n as usize], "{n}: the pulse is not sample for sample");
    }
}

/// sound after the end of the video was kept in the file (50 ms of extra source), and
/// Firefox played it.
#[test]
fn sound_after_the_cut_is_not_in_the_file() {
    let dir = tmp("audio_edits", "after");
    let (src, wav, out) = (dir.join("src.mp4"), dir.join("after.wav"), dir.join("out.mp4"));
    audio::write_wav(&burst(2., 48000, 1.020, 1.033), &wav).unwrap();
    mux::write(&src, &[card(48000)], &[]).unwrap();
    json(&["mux", s(&src), "--audio", s(&wav), "-o", s(&out), "--json"]);
    let m = Mp4::open(&out).unwrap();
    let t = m.audio().unwrap();
    let media: u64 = t.samples.iter().map(|s| s.duration as u64).sum();
    assert!(media <= t.timescale as u64, "{media} samples of media for a 1 s video at {} Hz", t.timescale);
    let p = audio::decode_file(&out).unwrap().unwrap();
    assert_eq!(p.frames(), 48000);
    assert!(p.samples.iter().all(|&x| x == 0.));
}

/// rates above 65535 Hz were clamped to 65535 in the sample entry; a re-extract then
/// decoded 655 silent samples of a 960-sample 96 kHz burst.
#[test]
fn high_rates_keep_their_rate_and_tail() {
    let dir = tmp("audio_edits", "rate");
    let (src, out, back) = (dir.join("src.mp4"), dir.join("out.mp4"), dir.join("back.wav"));
    mux::write(&src, &[card(48000)], &[]).unwrap();
    for rate in [88_200, 96_000, 192_000] {
        let wav = dir.join(format!("{rate}.wav"));
        audio::write_wav(&burst(0.01, rate, 0.0075, 0.0095), &wav).unwrap();
        let want = audio::decode_file(&wav).unwrap().unwrap();
        let j = json(&["mux", s(&src), "--audio", s(&wav), "-o", s(&out), "--json"]);
        assert_eq!((j["audio_mode"].as_str(), j["audio"]["sample_rate"].as_u64()), (Some("flac"), Some(rate as u64)), "{j}");
        let m = Mp4::open(&out).unwrap();
        assert_eq!((m.audio().unwrap().timescale, m.audio().unwrap().entry().sample_rate), (rate, rate));
        let a = json(&["audio", s(&out), "--wav", s(&back), "--json"]);
        assert_eq!(a["audio"]["sample_rate"].as_u64(), Some(rate as u64), "{a}");
        let p = audio::decode_file(&back).unwrap().unwrap();
        assert_eq!(p.rate, rate);
        assert!(p.samples == want.samples, "{rate} Hz: the burst is not sample for sample");
    }
    // Opus and PCM on request: 48 kHz, said so. 10 ms is too short for Opus in MP4 (FFmpeg
    // decodes none of it): FLAC instead, with a note.
    let long = dir.join("long96000.wav");
    audio::write_wav(&burst(0.5, 96_000, 0.1, 0.2), &long).unwrap();
    for (wav, mode, got) in [(&long, "opus", "opus"), (&long, "pcm", "pcm"), (&dir.join("96000.wav"), "opus", "flac")] {
        let j = json(&["mux", s(&src), "--audio", s(wav), "--audio-mode", mode, "-o", s(&out), "--json"]);
        assert_eq!((j["audio_mode"].as_str(), j["audio"]["sample_rate"].as_u64()), (Some(got), Some(48_000)), "{j}");
        assert!(got == mode || j["notes"].to_string().contains("too short for Opus"), "{j}");
    }
}

fn pictures(w: usize, h: usize, n: usize) -> mux::OutTrack {
    let mut enc = H264Writer::new(w, h, 25., &EncodeOpts::default()).unwrap();
    for i in 0..n {
        let mut img = Rgb::new(w, h);
        fill(&mut img, (i * 4) % (w - 8), 0, 8, h, [235, 235, 235]);
        enc.push_rgb(&img).unwrap();
    }
    enc.into_track().unwrap()
}

/// Append a `pasp` box (sample aspect ratio) to a visual sample entry.
fn with_pasp(entry: &[u8], n: u32, d: u32) -> Vec<u8> {
    let mut e = entry.to_vec();
    e.extend_from_slice(&16u32.to_be_bytes());
    e.extend_from_slice(b"pasp");
    e.extend_from_slice(&n.to_be_bytes());
    e.extend_from_slice(&d.to_be_bytes());
    let len = e.len() as u32;
    e[..4].copy_from_slice(&len.to_be_bytes());
    e
}

/// a re-encoded cut of turned phone footage stored its rotated size in `tkhd`, so
/// Chromium derived a sample aspect ratio of 81:256 from it and played 3413x1920.
#[test]
fn a_reencoded_turned_cut_keeps_its_shape() {
    let dir = tmp("audio_edits", "turned");
    let (src, cut) = (dir.join("phone.mp4"), dir.join("cut.mp4"));
    let mut v = pictures(64, 48, 10);
    v.rotation = 90;
    mux::write(&src, &[v], &[]).unwrap();
    // The cut starts after the only key frame: its pictures are rendered again.
    let j = json(&["trim", s(&src), "--start-frame", "1", "-o", s(&cut), "--json"]);
    assert_eq!(j["reencoded"], true, "{j}");
    let m = Mp4::open(&cut).unwrap();
    let t = m.video().unwrap();
    // The presentation size before the matrix: the coded picture.
    assert_eq!((t.rotation, t.tkhd_w, t.tkhd_h), (90, 64., 48.));
}

/// a re-encoded PAL cut lost its 64:45 pixels and played 720x576 instead of 1024x576.
#[test]
fn a_reencoded_cut_keeps_non_square_pixels() {
    let dir = tmp("audio_edits", "pal");
    let [src, square, cut, joined] = ["wide", "square", "cut", "joined"].map(|p| dir.join(format!("{p}.mp4")));
    let mut v = pictures(64, 48, 10);
    v.entry = with_pasp(&v.entry, 64, 45);
    v.width = 91;
    mux::write(&src, &[v], &[]).unwrap();
    let j = json(&["trim", s(&src), "--start-frame", "1", "-o", s(&cut), "--json"]);
    assert_eq!(j["reencoded"], true, "{j}");
    let m = Mp4::open(&cut).unwrap();
    let t = m.video().unwrap();
    assert!(t.entry().raw.windows(12).any(|w| w == [b'p', b'a', b's', b'p', 0, 0, 0, 64, 0, 0, 0, 45]), "no pasp 64:45");
    assert_eq!((t.tkhd_w, t.tkhd_h), (91., 48.));
    // Joins with other pixels are refused rather than stretched.
    mux::write(&square, &[pictures(64, 48, 10)], &[]).unwrap();
    let (code, e) = json_any(&["concat", s(&src), s(&square), "-o", s(&joined), "--json"]);
    assert_eq!(code, Some(1), "{e}");
    assert!(e["error"].as_str().unwrap().contains("pixel aspect ratio"), "{e}");
}

/// Agents read how each edit made its picture and its sound from two fields with fixed values.
#[test]
fn every_edit_reports_its_video_and_audio_mode() {
    let dir = tmp("audio_edits", "modes");
    let src = fixture("hevc_open_gop.mp4");
    let [cut, silent, conv, back, joined] = ["cut", "silent", "conv", "back", "joined"].map(|p| dir.join(format!("{p}.mp4")));
    let runs = [
        json(&["trim", s(&src), "--start", "0.5", "-o", s(&cut), "--json"]),
        json(&["mux", s(&src), "--strip-audio", "-o", s(&silent), "--json"]),
        json(&["trim", s(&silent), "--start", "0.5", "-o", s(&dir.join("quiet.mp4")), "--json"]),
        json(&["mux", s(&silent), "--audio", s(&src), "-o", s(&back), "--json"]),
        json(&["convert", s(&src), "--width", "96", "--audio", "opus", "-o", s(&conv), "--json"]),
        json(&["concat", s(&cut), s(&cut), "--audio", "pcm", "-o", s(&joined), "--json"]),
    ];
    let modes: Vec<(&str, &str)> = runs.iter().map(|j| (j["video_mode"].as_str().unwrap_or("?"), j["audio_mode"].as_str().unwrap_or("?"))).collect();
    assert_eq!(modes, [("copied", "flac"), ("copied", "none"), ("copied", "none"), ("copied", "copied"), ("reencoded", "opus"), ("copied", "pcm")], "{runs:?}");
}
