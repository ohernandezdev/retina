//! Reader regressions that can be checked from the sample tables alone.
mod common;
use common::*;
use retina::media::{
    audio,
    encode::{EncodeOpts, H264Writer},
    mp4::Mp4,
    mux,
};
use retina::util::Rgb;

#[test]
fn excluded_picture_cannot_play_during_a_hold() {
    let dir = tmp("sample_tables", "hold");
    let [src, cut, joined] = ["src", "cut", "joined"].map(|p| dir.join(format!("{p}.mp4")));
    let mut enc = H264Writer::new(64, 48, 25., &EncodeOpts::default()).unwrap();
    for i in 0..12 {
        let mut img = Rgb::new(64, 48);
        for pixel in img.data.chunks_exact_mut(3) {
            pixel[usize::from(i >= 7)] = 255;
        }
        enc.push_rgb(&img).unwrap();
    }
    let mut v = enc.into_track().unwrap();
    v.samples[10].duration += v.timescale;
    mux::write(&src, &[v], &[]).unwrap();
    json(&["trim", s(&src), "--start-frame", "7", "-o", s(&cut), "--json"]);
    json(&["concat", s(&cut), s(&cut), "-o", s(&joined), "--json"]);
    // Even readers ignoring every edit must see only the green pictures.
    let m = Mp4::open(&joined).unwrap();
    assert_eq!(m.video().unwrap().samples.len(), 10);
    assert!(frames_luma(&joined).iter().all(|y| y[0] > 100));
    assert_eq!(retina::video::probe(&joined).unwrap().pts[5], 1.2);
}

#[test]
fn aac_restarts_share_one_priming_interval() {
    let dir = tmp("sample_tables", "aac");
    let (cut, joined) = (dir.join("cut.mp4"), dir.join("joined.mp4"));
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hevc_open_gop.mp4");
    json(&["trim", s(&src), "--start-frame", "4", "--end-frame", "8", "-o", s(&cut), "--json"]);
    json(&["concat", s(&cut), s(&cut), s(&cut), "-o", s(&joined), "--json"]);
    let m = Mp4::open(&joined).unwrap();
    assert_eq!(m.audio().unwrap().edits.len(), 1);
    let p = audio::decode_file(&joined).unwrap().unwrap();
    assert_eq!(p.frames(), 24000);
    for start in [0, 8000, 16000] {
        assert!(p.samples[start..start + 240].iter().any(|v| v.abs() > 0.04));
    }
}

#[test]
fn protected_pcm_cannot_revert_to_a_discarded_packet() {
    let dir = tmp("sample_tables", "short");
    let [src, cut, joined] = ["src", "cut", "joined"].map(|p| dir.join(format!("{p}.mp4")));
    let v = card(80);
    let a = audio::opus_track(&sound(1., |t| sine(t, 997., 0.5)), 128000).unwrap();
    mux::write(&src, &[v, a], &[]).unwrap();
    json(&["trim", s(&src), "--start-frame", "0", "-o", s(&cut), "--json"]);
    let j = json(&["concat", s(&cut), s(&cut), "-o", s(&joined), "--json"]);
    assert_eq!(j["audio_mode"], "flac");
    let p = audio::decode_file(&joined).unwrap().unwrap();
    assert_eq!(p.frames(), 160);
    assert!(p.samples.iter().any(|v| v.abs() > 0.04));
}

fn card(samples: u32) -> mux::OutTrack {
    let mut enc = H264Writer::new(64, 48, 25., &EncodeOpts::default()).unwrap();
    enc.push_rgb(&Rgb::new(64, 48)).unwrap();
    let mut v = enc.into_track().unwrap();
    v.timescale = 48000;
    v.samples[0].duration = samples;
    v
}

#[test]
fn wav_replacement_respects_the_opus_preskip_threshold() {
    let dir = tmp("sample_tables", "preskip");
    let (src, wav, out) = (dir.join("src.mp4"), dir.join("tone.wav"), dir.join("out.mp4"));
    audio::write_wav(&sound(1., |t| sine(t, 997., 0.4)), &wav).unwrap();
    for n in [240, 312, 313, 648, 649] {
        mux::write(&src, &[card(n)], &[]).unwrap();
        let j = json(&["mux", s(&src), "--audio", s(&wav), "-o", s(&out), "--json"]);
        assert_eq!(j["audio_mode"], "flac");
        let p = audio::decode_file(&out).unwrap().unwrap();
        assert_eq!(p.frames(), n as usize);
        assert!(p.samples.iter().any(|v| v.abs() > 0.1));
    }
}

#[test]
fn materialized_short_silence_survives_auto_join() {
    let dir = tmp("sample_tables", "silence");
    let [tone, mute, pcm, joined] = ["tone", "mute", "pcm", "joined"].map(|p| dir.join(format!("{p}.mp4")));
    let a = audio::opus_track(&sound(1., |t| sine(t, 997., 0.4)), 128000).unwrap();
    mux::write(&tone, &[card(160), a], &[]).unwrap();
    mux::write(&mute, &[card(160)], &[]).unwrap();
    json(&["concat", s(&tone), s(&mute), s(&tone), "--audio", "pcm", "-o", s(&pcm), "--json"]);
    json(&["concat", s(&pcm), s(&pcm), "-o", s(&joined), "--json"]);
    let p = audio::decode_file(&joined).unwrap().unwrap();
    assert_eq!(p.frames(), 960);
    for burst in p.samples.chunks_exact(480) {
        assert!(burst[..160].iter().any(|v| v.abs() > 0.1));
        assert!(burst[160..320].iter().all(|v| *v == 0.));
        assert!(burst[320..].iter().any(|v| v.abs() > 0.1));
    }
}

#[test]
fn conversion_rounds_a_half_tick_up() {
    let dir = tmp("sample_tables", "half_tick");
    let (src, out) = (dir.join("source.mp4"), dir.join("out.mp4"));
    let mut v = card(1);
    v.timescale = mux::MOVIE_TIMESCALE;
    v.samples[0].duration = 180205;
    mux::write(&src, &[v], &[]).unwrap();
    json(&["convert", s(&src), "--fps", "25", "--speed", "2", "-o", s(&out), "--json"]);
    let m = Mp4::open(&out).unwrap();
    let v = m.video().unwrap();
    assert_eq!(v.timescale, mux::MOVIE_TIMESCALE);
    assert_eq!(v.samples.iter().map(|s| s.duration).sum::<u32>(), 90103);
}

#[test]
fn guarded_retrim_preserves_first_twenty_ms() {
    let dir = tmp("sample_tables", "guard");
    let [tone, mute, joined, cut] = ["tone", "mute", "joined", "cut"].map(|p| dir.join(format!("{p}.mp4")));
    let a = audio::opus_track(&sound(1., |t| sine(t, 997., 0.4)), 128000).unwrap();
    mux::write(&tone, &[card(960), a], &[]).unwrap();
    mux::write(&mute, &[card(960)], &[]).unwrap();
    let mut args = vec!["concat"];
    args.extend([s(&tone); 16]);
    args.extend([s(&mute), "-o", s(&joined), "--json"]);
    json(&args);
    json(&["trim", s(&joined), "--start-frame", "7", "--end-frame", "8", "-o", s(&cut), "--json"]);
    let p = audio::decode_file(&joined).unwrap().unwrap();
    let q = audio::decode_file(&cut).unwrap().unwrap();
    assert_eq!(q.frames(), 960);
    for (x, y) in q.samples.iter().zip(&p.samples[7 * 960..]) {
        assert!((x - y).abs() < 0.00005);
    }
}

#[test]
fn leading_mute_before_an_aac_cut_cannot_discard_the_tail() {
    let dir = tmp("sample_tables", "delay");
    let [cut, mute, joined] = ["cut", "mute", "joined"].map(|p| dir.join(format!("{p}.mp4")));
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hevc_open_gop.mp4");
    json(&["trim", s(&src), "--start-frame", "1", "--end-frame", "2", "-o", s(&cut), "--json"]);
    json(&["mux", s(&cut), "--strip-audio", "-o", s(&mute), "--json"]);
    json(&["concat", s(&mute), s(&cut), "-o", s(&joined), "--json"]);
    let m = Mp4::open(&joined).unwrap();
    assert_eq!(m.audio().unwrap().edits.len(), 1);
    let p = audio::decode_file(&joined).unwrap().unwrap();
    assert_eq!(p.frames(), 4000);
    assert!(p.samples[..2000].iter().all(|v| *v == 0.));
    assert!(p.samples[3800..].iter().any(|v| v.abs() > 0.04));
}
