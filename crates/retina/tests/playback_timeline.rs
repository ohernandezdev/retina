//! Self-contained media regressions. Uses only Retina and bundled fixtures.
mod common;
use common::*;
use retina::media::{
    audio,
    encode::{EncodeOpts, H264Writer},
    mp4::Mp4,
    mux::{self, OutTrack},
};
use retina::util::Rgb;

fn picture(rate: u32, duration: u32, n: usize) -> OutTrack {
    let mut enc = H264Writer::new(64, 48, 25., &EncodeOpts { qp: 20, keyint: 25, screen: false, bt709: false }).unwrap();
    for _ in 0..n {
        enc.push_rgb(&Rgb::new(64, 48)).unwrap();
    }
    let mut v = enc.into_track().unwrap();
    v.timescale = rate;
    for s in &mut v.samples {
        s.duration = duration;
    }
    v
}

#[test]
fn each_edit_is_exact_on_the_media_clock() {
    let dir = tmp("playback_timeline", "clock");
    let (a, b) = (dir.join("a.mp4"), dir.join("b.mp4"));
    let mut v = picture(25, 1, 8);
    v.edits = vec![(mux::ticks(0.3), 0)];
    mux::write(&a, &[v], &[]).unwrap();
    let mut args = vec!["concat"];
    args.extend([s(&a); 100]);
    args.extend(["-o", s(&b), "--json"]);
    let j = json(&args);
    assert_eq!(j["frames"], 800);
    let m = Mp4::open(&b).unwrap();
    let t = m.video().unwrap();
    let rounded: u64 = t.edits.iter().map(|e| (e.duration * t.timescale as u64 + m.movie_timescale as u64 / 2) / m.movie_timescale as u64).sum();
    assert_eq!(rounded, 30 * t.timescale as u64);
    assert_eq!(json(&["info", s(&b), "--json"])["duration_s"], 30.);
}

#[test]
fn qa_detects_cumulative_reader_drift() {
    let dir = tmp("playback_timeline", "qa");
    let a = dir.join("loop.mp4");
    let mut v = picture(25, 1, 80);
    v.edits = (0..10).map(|k| (mux::ticks(0.3), 8 * k)).collect();
    mux::write(&a, &[v], &[]).unwrap();
    let (_, j) = json_any(&["qa", s(&a), "--json"]);
    assert!(j["issues"].as_array().unwrap().iter().any(|i| i["kind"] == "edit_clock_drift"), "{j}");
}

#[test]
fn hidden_reference_cannot_enter_next_edit() {
    let dir = tmp("playback_timeline", "hidden");
    let (a, b) = (dir.join("ten.mp4"), dir.join("twenty.mp4"));
    let mut v = picture(25, 1, 11);
    v.samples[9].cto = 2;
    v.samples[10].cto = -1;
    v.edits = vec![(mux::ticks(0.4), 0)];
    mux::write(&a, &[v], &[]).unwrap();
    let (_, j) = json_any(&["concat", s(&a), s(&a), "-o", s(&b), "--json"]);
    assert_eq!(j["frames"], 20, "{j}");
}

#[test]
fn decoder_overlap_cannot_sound_in_gap() {
    let dir = tmp("playback_timeline", "gap");
    let (a, b, c) = (dir.join("a.mp4"), dir.join("b.mp4"), dir.join("c.mp4"));
    let tone = audio::opus_track(&sound(1., |t| sine(t, 997., 0.5)), 128000).unwrap();
    mux::write(&a, &[picture(25, 1, 3), tone], &[]).unwrap();
    mux::write(&b, &[picture(25, 1, 1)], &[]).unwrap();
    let j = json(&["concat", s(&a), s(&b), s(&a), "-o", s(&c), "--json"]);
    assert_eq!(j["audio_mode"], "flac");
    assert_eq!(j["audio"]["codec"], "flac");
    let m = Mp4::open(&c).unwrap();
    let at = m.audio().unwrap();
    assert_eq!(at.edits.len(), 1);
    assert_eq!(at.edits[0].duration, mux::ticks(0.28));
    let config = &at.entry().config;
    assert_eq!(at.edits[0].media_time, u16::from_be_bytes([config[2], config[3]]) as i64);
    let p = audio::decode_file(&c).unwrap().unwrap();
    assert_eq!(p.frames(), 13440);
    for range in [4800..5520, 7920..8640] {
        for window in p.samples[range].chunks(240) {
            assert!(window.iter().map(|x| x * x).sum::<f32>() / 240. > 0.03);
        }
    }
    for window in p.samples[5760..7680].chunks(240) {
        let power = window.iter().map(|x| x * x).sum::<f32>() / 240.;
        assert!(power <= 1e-9, "gap power {power}");
    }
    let j = json(&["concat", s(&a), s(&b), s(&a), "--audio", "pcm", "-o", s(&c), "--json"]);
    assert_eq!(j["audio_mode"], "pcm");
    let p = audio::decode_file(&c).unwrap().unwrap();
    assert!(p.samples[5760..7680].iter().all(|&x| x == 0.));
    assert!(p.samples[5759].abs() > 0.01 && p.samples[7681].abs() > 0.01);
}

#[test]
fn small_late_corrections_use_last_frame() {
    let dir = tmp("playback_timeline", "state");
    let a = dir.join("price.mp4");
    for (w, h) in [(12, 3), (12, 18), (8, 8)] {
        encode_av(
            &a,
            640,
            360,
            10,
            90,
            |f, img| {
                fill(img, 0, 0, 640, 360, [245; 3]);
                fill(img, 100, 100, if f < 30 { 60 } else { 180 }, 22, [10; 3]);
                if f >= 60 {
                    fill(img, 290, 100, w, h, [0; 3]);
                }
            },
            None,
        );
        let mut args = vec!["analyze", s(&a), "--out", s(&dir), "--json", "--brief", "--profile", "ui"];
        let j = json(&args);
        args.push("--final-state");
        let last = json(&args);
        assert_eq!(last["frame"], 89, "{last}");
        assert_eq!(j["final_state"]["frame"], 89, "{j}");
        if h == 3 {
            assert!(last["warning"].is_string() && j["final_state"]["warning"].is_string());
        }
    }
}

#[test]
fn coarse_first_reorder_delay_does_not_expose_the_next_clip_early() {
    let dir = tmp("playback_timeline", "reorder");
    let (a, b, c) = (dir.join("a.mp4"), dir.join("b.mp4"), dir.join("c.mp4"));
    for (path, rate, delay) in [(&a, 1000, 67), (&b, 90000, 6006)] {
        let mut v = picture(rate, rate / 25, 5);
        v.samples[1].duration += rate / 100;
        for packet in &mut v.samples {
            packet.cto = delay;
        }
        v.edits = vec![(mux::ticks(0.21), delay)];
        mux::write(path, &[v], &[]).unwrap();
    }
    let (_, j) = json_any(&["concat", s(&a), s(&b), "-o", s(&c), "--json"]);
    assert_eq!(j["frames"], 10, "{j}");
    let v = retina::media::decode::Video::open(&c).unwrap();
    assert!((v.pts[5] - 0.21).abs() < 1e-6);
}

#[test]
fn fractional_movie_ticks_carry_across_joins() {
    let dir = tmp("playback_timeline", "fraction");
    let (a, b) = (dir.join("a.mp4"), dir.join("b.mp4"));
    mux::write(&a, &[picture(12288, 505, 1)], &[]).unwrap();
    let mut args = vec!["concat"];
    args.extend([s(&a); 64]);
    args.extend(["-o", s(&b), "--json"]);
    json(&args);
    let m = Mp4::open(&b).unwrap();
    let total: u64 = m.video().unwrap().edits.iter().map(|e| e.duration).sum();
    assert_eq!(total, 505 * 64 * m.movie_timescale as u64 / 12288);
}
