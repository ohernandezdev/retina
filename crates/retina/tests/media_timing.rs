//! Self-contained media regressions. Uses only Retina and bundled fixtures.
mod common;
use common::*;
use retina::media::{
    audio,
    decode::Video,
    encode::{EncodeOpts, H264Writer},
    mp4::{Kind, Mp4},
    mux::{self, OutSample, OutTrack, Src},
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
fn mixed_video_clocks_preserve_pts_and_end() {
    let dir = tmp("media_timing", "clock");
    let (a, b, out) = (dir.join("a.mp4"), dir.join("b.mp4"), dir.join("out.mp4"));
    for (ts, d, n, pairs) in [(30000, 1001, 900, 1), (60000, 1001, 45, 1), (30000, 1001, 150, 20), (60, 1, 60, 1)] {
        let coarse = if ts == 60 { 25 } else { 1000 };
        mux::write(&a, &[picture(coarse, coarse / 25, 25)], &[]).unwrap();
        mux::write(&b, &[picture(ts, d, n)], &[]).unwrap();
        let mut args = vec!["concat"];
        args.extend([s(&a), s(&b)].repeat(pairs));
        args.extend(["-o", s(&out), "--json"]);
        json(&args);
        let v = Video::open(&out).unwrap();
        let step = d as f64 / ts as f64;
        let len = 1. + n as f64 * step;
        assert_eq!(v.pts.len(), pairs * (25 + n));
        for (i, &p) in v.pts.iter().enumerate() {
            let k = i % (25 + n);
            let expected = (i / (25 + n)) as f64 * len + if k < 25 { k as f64 / 25. } else { 1. + (k - 25) as f64 * step };
            assert!((p - expected).abs() < 0.000002, "frame {i}: {p} vs {expected}");
        }
        let m = Mp4::open(&out).unwrap();
        let t = m.video().unwrap();
        let end = t.samples.iter().map(|s| s.duration as u64).sum::<u64>() as f64 / t.timescale as f64;
        assert!((end - pairs as f64 * len).abs() < 0.000002);
    }
}

#[test]
fn short_opus_packets_do_not_delay_the_last_gap() {
    let dir = tmp("media_timing", "tail");
    let (a, b, out) = (dir.join("a.mp4"), dir.join("b.mp4"), dir.join("out.mp4"));
    let mut track = audio::opus_track(&sound(1., |t| sine(t, 997., 0.5)), 128000).unwrap();
    track.samples.last_mut().unwrap().duration = track.edits[0].1 as u32;
    mux::write(&a, &[picture(25, 1, 25), track], &[]).unwrap();
    mux::write(&b, &[picture(25, 1, 25)], &[]).unwrap();
    let mut args = vec!["concat"];
    args.extend([s(&a), s(&b)].repeat(30));
    args.extend(["-o", s(&out), "--json"]);
    assert_eq!(json(&args)["audio_mode"], "flac");
    let p = audio::decode_file(&out).unwrap().unwrap();
    assert_eq!(p.frames(), 60 * 48000);
    let peak = |i: usize| p.samples[i..i + 960].iter().copied().fold(0f32, f32::max);
    assert!(peak(59 * 48000 + 2400) < 0.001, "tone in final gap");
    assert!(peak(59 * 48000 - 2400) > 0.1);
    assert!(peak(59 * 48000 + 24000) < 0.001);
}

#[test]
fn short_aac_packets_do_not_delay_the_last_gap() {
    let dir = tmp("media_timing", "aac");
    let a = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hevc_open_gop.mp4");
    let (b, out) = (dir.join("silent.mp4"), dir.join("out.mp4"));
    json(&["mux", s(&a), "--strip-audio", "-o", s(&b), "--json"]);
    let mut args = vec!["concat"];
    args.extend([s(&a), s(&b)].repeat(30));
    args.extend(["-o", s(&out), "--json"]);
    assert_eq!(json(&args)["audio_mode"], "flac");
    let p = audio::decode_file(&out).unwrap().unwrap();
    let edge = 118 * 48000;
    assert_eq!(p.frames(), 120 * 48000);
    assert!(p.samples[edge + 2400..edge + 4800].iter().all(|x| x.abs() < 0.001), "AAC tone in final gap");
    assert!(p.samples[edge - 4800..edge - 2400].iter().any(|x| x.abs() > 0.05));
}

fn surround(mask: u32, n: u16, on: usize) -> OutTrack {
    let mut chan = [0u8; 16];
    chan[4..8].copy_from_slice(&65536u32.to_be_bytes());
    chan[8..12].copy_from_slice(&mask.to_be_bytes());
    let data: Vec<u8> = (0..44100)
        .flat_map(|i| {
            (0..n as usize).flat_map(move |ch| {
                let v = if ch == on { (sine(i as f64 / 44100., 500., 0.5) * 32767.) as i16 } else { 0 };
                v.to_le_bytes()
            })
        })
        .collect();
    OutTrack {
        kind: Kind::Audio,
        timescale: 44100,
        entry: mux::audio_entry(b"sowt", n, 44100, 16, &[(b"chan", &chan)]),
        samples: vec![OutSample { size: data.len() as u32, src: Src::Mem(data), duration: 44100, cto: 0, sync: true }],
        edits: vec![],
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    }
}

#[test]
fn mono_keeps_centres_and_warns_for_unknown_positions() {
    let dir = tmp("media_timing", "mono");
    let (a, out) = (dir.join("a.mov"), dir.join("out.wav"));
    for (mask, n, on, name, audible) in [
        (0xb, 3, 2, "2.1", false),
        (0xf, 4, 3, "3.1", false),
        (0xff, 8, 3, "7.1(wide)", false),
        (7, 3, 2, "3.0", true),
        (0x33, 4, 3, "quad", true),
        (0x10f, 5, 3, "4.1", false),
        (0x707, 6, 3, "6.0", true),
        (0x70f, 7, 4, "6.1", true),
        (0x63f, 8, 7, "7.1", true),
        (0, 6, 3, "unknown", true),
    ] {
        mux::write(&a, &[picture(25, 1, 25), surround(mask, n, on)], &[]).unwrap();
        let j = json(&["audio", s(&a), "--mono", "--wav", s(&out), "--rate", "16000", "--json"]);
        let p = audio::decode_file(&out).unwrap().unwrap();
        assert_eq!(p.samples.iter().any(|x| x.abs() > 0.02), audible, "{name}");
        assert!(j["notes"].to_string().contains(name), "{j}");
    }
}

#[test]
fn trailing_pcm_gap_is_filled_and_unsupported_audio_is_refused() {
    let dir = tmp("media_timing", "fallback");
    let (a, b, out) = (dir.join("a.mp4"), dir.join("b.mp4"), dir.join("out.mp4"));
    mux::write(&b, &[picture(25, 1, 25)], &[]).unwrap();
    let mut track = surround(0x707, 6, 3);
    mux::write(&a, &[picture(25, 1, 25), surround(0x707, 6, 3)], &[]).unwrap();
    let j = json(&["concat", s(&a), s(&b), "-o", s(&out), "--json"]);
    assert_eq!(j["audio_mode"], "flac");
    // Kept at 44.1 kHz; the 6.0 layout is not one FLAC implies, so it is mixed to stereo.
    let p = audio::decode_file(&out).unwrap().unwrap();
    assert_eq!((p.rate, p.channels, p.frames()), (44100, 2, 88200));
    assert!(p.samples[24000..48000].iter().any(|x| x.abs() > 0.02));
    assert!(p.samples[88200..].iter().all(|x| *x == 0.));
    std::fs::remove_file(&out).unwrap();
    track.entry = mux::audio_entry(b"ac-3", 6, 44100, 16, &[]);
    mux::write(&a, &[picture(25, 1, 25), track], &[]).unwrap();
    for files in [vec![s(&a), s(&b)], vec![s(&a), s(&b), s(&a)]] {
        let mut args = vec!["concat"];
        args.extend(files);
        args.extend(["-o", s(&out), "--json"]);
        let (status, j) = json_any(&args);
        assert_ne!(status, Some(0), "{j}");
        assert!(j.to_string().contains("--strip-audio"));
        assert!(!out.exists());
    }
}

#[test]
fn mov_pcm_cut_has_no_chunk_preroll() {
    let dir = tmp("media_timing", "sowt");
    let (a, b) = (dir.join("a.mov"), dir.join("b.mp4"));
    mux::write(&a, &[picture(50, 1, 50), surround(3, 2, 0)], &[]).unwrap();
    json(&["trim", s(&a), "--start-frame", "49", "-o", s(&b), "--json"]);
    let m = Mp4::open(&b).unwrap();
    let t = m.audio().unwrap();
    // The last 20 ms, sample for sample: no part of the 1 s PCM chunk before it.
    assert_eq!(t.codec(), "flac");
    assert_eq!(t.edits[0].media_time, 0);
    assert_eq!(t.samples.iter().map(|s| s.duration).sum::<u32>(), 882);
    let p = audio::decode_file(&b).unwrap().unwrap();
    assert_eq!(p.frames(), 882);
    let src = audio::decode_file(&a).unwrap().unwrap();
    assert!(p.samples == src.samples[src.samples.len() - 882 * 2..], "the cut is the source's last 882 frames");
}

#[test]
fn rounded_aac_packet_clock_has_enough_decoded_samples() {
    let dir = tmp("media_timing", "coarse_aac");
    let (a, b) = (dir.join("a.mp4"), dir.join("b.mp4"));
    let source = Mp4::open(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hevc_open_gop.mp4")).unwrap();
    let t = source.audio().unwrap();
    // 600 Hz timestamps rescaled to 48 kHz. The first two AAC packets
    // promise 2080 samples but the decoder returns only 2048.
    let samples = t
        .samples
        .iter()
        .zip([1040, 1040, 960, 1040, 1040])
        .map(|(s, duration)| OutSample { size: s.size, src: Src::File(0, s.offset), duration, cto: 0, sync: true })
        .collect();
    let track = OutTrack {
        kind: Kind::Audio,
        timescale: 48000,
        entry: t.entry().raw.clone(),
        samples,
        edits: vec![(mux::ticks(0.08), 1040)],
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    };
    mux::write(&a, &[picture(48000, 1040, 3), track], &[&source]).unwrap();
    json(&["trim", s(&a), "--end-frame", "1", "-o", s(&b), "--json"]);
    assert_eq!(audio::decode_file(&b).unwrap().unwrap().frames(), 1040);
}

#[test]
fn re_cut_of_fractional_pcm_tail_loses_less_than_one_sample() {
    let dir = tmp("media_timing", "pcm_tail");
    let [a, b, c] = ["a", "b", "c"].map(|n| dir.join(format!("{n}.mp4")));
    let tone = audio::opus_track(&sound(1., |t| sine(t, 1000., 0.3)), 128000).unwrap();
    mux::write(&a, &[picture(60000, 1001, 12), tone], &[]).unwrap();
    json(&["concat", s(&a), s(&a), s(&a), "--audio", "pcm", "-o", s(&b), "--json"]);
    json(&["trim", s(&b), "--start-frame", "32", "-o", s(&c), "--json"]);
    assert_eq!(audio::decode_file(&c).unwrap().unwrap().frames(), 3203);
}

#[test]
fn pcm_delay_shorter_than_the_last_packet_is_not_discard_padding() {
    let dir = tmp("media_timing", "delayed_pcm");
    let (a, b) = (dir.join("a.mov"), dir.join("b.mp4"));
    let mut t = surround(3, 2, 0);
    t.edits = vec![(mux::ticks(0.01), -1), (mux::ticks(0.02), 0)];
    mux::write(&a, &[picture(100, 1, 3), t], &[]).unwrap();
    json(&["trim", s(&a), "--end-frame", "3", "-o", s(&b), "--json"]);
    let m = Mp4::open(&b).unwrap();
    let t = m.audio().unwrap();
    assert_eq!(t.edits.len(), 1);
    assert_eq!(t.edits[0].media_time, 0);
    let p = audio::decode_file(&b).unwrap().unwrap();
    assert_eq!(p.frames(), 1323);
    assert!(p.samples[..441 * p.channels].iter().all(|&x| x == 0.));
    assert!(p.samples[441 * p.channels..].iter().any(|x| x.abs() > 0.2));
}
