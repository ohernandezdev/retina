//! VFR presentation and reader timing regressions, using only Retina.
mod common;
use common::*;
use retina::media::{
    audio,
    encode::{EncodeOpts, H264Writer},
    mp4::Mp4,
    mux::{self, OutTrack},
};
use retina::util::Rgb;
use std::path::Path;

fn picture(deltas: &[u32]) -> OutTrack {
    let mut enc = H264Writer::new(64, 48, 25., &EncodeOpts { qp: 20, keyint: 100, screen: false, bt709: false }).unwrap();
    for _ in deltas {
        enc.push_rgb(&Rgb::new(64, 48)).unwrap();
    }
    let mut v = enc.into_track().unwrap();
    v.timescale = 1000;
    for (s, &d) in v.samples.iter_mut().zip(deltas) {
        s.duration = d;
    }
    v
}

// Same decode and presentation clocks as a 25 Hz recording with 25 missing
// frames after picture 8. The reference at 1.40 decodes before picture 8.
fn freeze(path: &Path) {
    let mut d = vec![40; 75];
    d[10] = 1040;
    let mut v = picture(&d);
    for s in &mut v.samples {
        s.cto = 80;
    }
    for (s, offset) in v.samples[7..11].iter_mut().zip([1200, 80, 0, 1040]) {
        s.cto = offset;
    }
    v.edits = vec![(mux::ticks(4.), 80)];
    let marker = sound(4., |t| if (0.5..1.2).contains(&t) { sine(t, 1177., 0.5) } else { 0. });
    mux::write(path, &[v, audio::opus_track(&marker, 128000).unwrap()], &[]).unwrap();
}

#[test]
fn split_keeps_audio_under_freeze() {
    let dir = tmp("vfr_timing", "split");
    let [a, l, r, b, c] = ["a", "l", "r", "b", "c"].map(|n| dir.join(format!("{n}.mp4")));
    freeze(&a);
    let j = json(&["trim", s(&a), "--end-frame", "9", "-o", s(&l), "--json"]);
    assert_eq!(j["end_s"], 1.36);
    assert_eq!(json(&["info", s(&l), "--json"])["duration_s"], 1.36);
    assert_eq!(json(&["trim", s(&a), "--end", "1.36", "-o", s(&l), "--json"])["end_s"], 1.36);
    assert_eq!(json(&["trim", s(&a), "--start-frame", "9", "-o", s(&r), "--json"])["start_s"], 1.36);
    assert_eq!(json(&["concat", s(&l), s(&r), "-o", s(&b), "--json"])["duration_s"], 4.);
    assert_eq!(json(&["convert", s(&b), "--fps", "25", "-o", s(&c), "--json"])["frames"], 100);
    for path in [b, c] {
        let p = audio::decode_file(&path).unwrap().unwrap();
        assert_eq!(p.frames(), 192000);
        assert!(p.samples[30000..50000].iter().map(|x| x * x).sum::<f32>() > 1000.);
    }
}

#[test]
fn reader_starts_second_edit_at_four_seconds() {
    let dir = tmp("vfr_timing", "anchor");
    let [a, r, b] = ["a", "r", "b"].map(|n| dir.join(format!("{n}.mp4")));
    freeze(&a);
    json(&["trim", s(&a), "--start-frame", "9", "-o", s(&r), "--json"]);
    json(&["concat", s(&a), s(&r), "-o", s(&b), "--json"]);
    let m = Mp4::open(&b).unwrap();
    let v = m.video().unwrap();
    // MOV readers restart DTS at the first included packet in decode order,
    // then subtract a single track-wide composition delay.
    let delay = |i: usize| {
        let e = &v.edits[i];
        let first = v.samples.iter().find(|s| s.cts >= e.media_time && s.cts < e.media_time + e.duration as i64).unwrap();
        e.media_time - first.dts
    };
    assert_eq!(v.timescale, m.movie_timescale);
    assert_eq!(v.edits[0].duration as i64 + delay(1) - delay(0), mux::ticks(4.) as i64);
}

#[test]
fn convert_keeps_last_dwell() {
    let dir = tmp("vfr_timing", "card");
    let [a, b, c] = ["a", "b", "c"].map(|n| dir.join(format!("{n}.mp4")));
    let mut d = vec![40; 51];
    d[50] = 2000;
    mux::write(&a, &[picture(&d), audio::opus_track(&sound(4., |t| sine(t, 997., 0.5)), 128000).unwrap()], &[]).unwrap();
    assert_eq!(json(&["convert", s(&a), "-o", s(&c), "--json"])["duration_s"], 4.);
    assert_eq!(audio::decode_file(&c).unwrap().unwrap().frames(), 192000);
    json(&["trim", s(&a), "--start-frame", "50", "-o", s(&b), "--json"]);
    assert_eq!(json(&["convert", s(&b), "--fps", "25", "-o", s(&c), "--json"])["frames"], 50);
    assert_eq!(audio::decode_file(&c).unwrap().unwrap().frames(), 96000);
}

fn roundtrip(name: &str, rate: u32, deltas: &[u32], split: usize) {
    let dir = tmp("vfr_timing", name);
    let [a, l, r, b, c] = ["a", "l", "r", "b", "c"].map(|n| dir.join(format!("{n}.mp4")));
    let mut v = picture(deltas);
    v.timescale = rate;
    let duration = deltas.iter().sum::<u32>() as f64 / rate as f64;
    let tone = audio::opus_track(&sound(duration, |t| sine(t, 997., 0.5)), 128000).unwrap();
    mux::write(&a, &[v, tone], &[]).unwrap();
    let frame = split.to_string();
    let left = json(&["trim", s(&a), "--end-frame", &frame, "-o", s(&l), "--json"]);
    let right = json(&["trim", s(&a), "--start-frame", &frame, "-o", s(&r), "--json"]);
    assert_eq!(left["end_s"], right["start_s"]);
    assert_eq!(json(&["concat", s(&l), s(&r), "-o", s(&b), "--json"])["duration_s"], duration);
    let joined = retina::media::decode::Video::open(&b).unwrap();
    assert_eq!(joined.pts.len(), deltas.len());
    let mut ticks = 0;
    for (&p, d) in joined.pts.iter().zip(deltas) {
        assert!((p - ticks as f64 / rate as f64).abs() < 1e-6);
        ticks += d;
    }
    assert_eq!(json(&["convert", s(&b), "--fps", "50", "-o", s(&c), "--json"])["frames"], (duration * 50.).round() as u64);
    assert_eq!(audio::decode_file(&c).unwrap().unwrap().frames(), (duration * 48000.).round() as usize);
}
#[test]
fn opening_hold() {
    roundtrip("opening", 1000, &[2000, 40, 40, 40], 1);
}
#[test]
fn phone_24_to_60_hz() {
    roundtrip("phone", 600, &[25, 10, 20, 15, 10, 15, 25].repeat(10), 31);
}
#[test]
fn closing_hold() {
    roundtrip("closing", 1000, &[40, 40, 40, 2000], 3);
}

#[test]
fn aggregate_pcm_limit_precedes_decode() {
    let dir = tmp("vfr_timing", "limit");
    let [a, b] = ["a", "b"].map(|n| dir.join(format!("{n}.mp4")));
    let tone = audio::opus_track(&sound(0.1, |t| sine(t, 997., 0.5)), 128000).unwrap();
    mux::write(&a, &[picture(&[4000000; 3]), tone], &[]).unwrap();
    let (code, j) = json_any(&["concat", s(&a), s(&a), "--audio", "pcm", "-o", s(&b), "--json"]);
    assert_eq!(code, Some(1));
    // Under a tight address-space limit (`ulimit -v`) the memory check, which comes first,
    // refuses it; the sample limit itself is tested in edit.rs.
    let e = j["error"].as_str().unwrap();
    assert!(e.contains("joined audio is too long") || e.contains("not enough memory for the decoded audio"), "{j}");
    assert!(!b.exists());
}

#[test]
fn reordered_tail_covers_edit_even_when_last_packet_displays_earlier() {
    let dir = tmp("vfr_timing", "tail");
    let [a, l] = ["a", "l"].map(|n| dir.join(format!("{n}.mp4")));
    let mut v = picture(&[40, 40, 40, 40, 80, 40]);
    // Decode times 0,40,80,120,160,240. The last picture of the cut at
    // 200 ms is decoded second. Its 80 ms hold resides outside the cut.
    for (s, offset) in v.samples.iter_mut().zip([80, 160, 40, 40, 120, 80]) {
        s.cto = offset;
    }
    v.edits = vec![(mux::ticks(0.28), 80)];
    mux::write(&a, &[v], &[]).unwrap();
    json(&["trim", s(&a), "--end-frame", "4", "-o", s(&l), "--json"]);
    assert_eq!(json(&["info", s(&l), "--json"])["duration_s"], 0.20);
}

#[test]
fn trim_across_freeze_join_realigns_each_edit() {
    let dir = tmp("vfr_timing", "nested");
    let [a, b, c] = ["a", "b", "c"].map(|n| dir.join(format!("{n}.mp4")));
    freeze(&a);
    json(&["concat", s(&a), s(&a), "-o", s(&b), "--json"]);
    json(&["trim", s(&b), "--start-frame", "9", "-o", s(&c), "--json"]);
    let m = Mp4::open(&c).unwrap();
    let v = m.video().unwrap();
    let delays: Vec<_> = v
        .edits
        .iter()
        .map(|e| {
            let first = v.samples.iter().find(|s| (e.media_time..e.media_time + e.duration as i64).contains(&s.cts)).unwrap();
            e.media_time - first.dts
        })
        .collect();
    // One edit, with the copied run's own decode delay (80 ms): no restart at the former
    // second edit. The 66 pictures before the copied GOP are encoded again (smart cut).
    assert_eq!(delays, [mux::ticks(0.08) as i64]);
    assert_eq!(v.samples.len(), 141);
    assert_eq!(v.samples[66].cts - v.edits[0].media_time, mux::ticks(2.64) as i64);
}

#[test]
fn fractional_sample_is_not_a_silent_edit() {
    let dir = tmp("vfr_timing", "fraction");
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|n| dir.join(format!("{n}.mp4")));
    let mut v = picture(&[1001; 6]);
    v.timescale = 60000;
    mux::write(&a, &[v, audio::opus_track(&sound(1., |t| sine(t, 997., 0.5)), 128000).unwrap()], &[]).unwrap();
    json(&["trim", s(&a), "--end-frame", "3", "-o", s(&b), "--json"]);
    json(&["mux", s(&b), "--strip-audio", "-o", s(&c), "--json"]);
    json(&["concat", s(&b), s(&b), s(&b), s(&b), s(&c), "-o", s(&d), "--json"]);
    let p = audio::decode_file(&d).unwrap().unwrap();
    let edge = 7207 * p.channels;
    assert!(p.samples[edge - 96..edge + 96].iter().map(|x| x * x).sum::<f32>() > 5.);
}

#[test]
fn partial_final_period_survives_conversion_and_audio_cut() {
    let dir = tmp("vfr_timing", "partial");
    let [a, b, c, d, e] = ["a", "b", "c", "d", "e"].map(|n| dir.join(format!("{n}.mp4")));
    let tone = audio::opus_track(&sound(1., |t| sine(t, 1000., 0.4)), 128000).unwrap();
    mux::write(&a, &[picture(&[45]), tone], &[]).unwrap();
    let j = json(&["convert", s(&a), "--fps", "25", "-o", s(&b), "--json"]);
    assert_eq!(j["duration_s"], 0.045);
    assert_eq!(j["frames"], 2);
    let j = json(&["trim", s(&b), "--start-frame", "1", "-o", s(&c), "--json"]);
    assert_eq!(j["audio_mode"], "flac");
    json(&["mux", s(&c), "--strip-audio", "-o", s(&d), "--json"]);
    json(&["concat", s(&c), s(&d), s(&c), "-o", s(&e), "--json"]);
    let p = audio::decode_file(&e).unwrap().unwrap();
    assert_eq!(p.frames(), 720);
    let powers: Vec<_> = p.samples.chunks_exact(240 * p.channels).map(|c| c.iter().map(|x| x * x).sum::<f32>()).collect();
    assert!(powers[0] > 10. && powers[1] == 0. && powers[2] > 10., "{powers:?}");
}

#[test]
fn nested_fractional_clock_keeps_each_join() {
    let dir = tmp("vfr_timing", "rescale");
    let [a, b, c] = ["a", "b", "c"].map(|n| dir.join(format!("{n}.mp4")));
    let mut v = picture(&[512, 513, 512, 513, 512, 513, 512, 513, 512, 513, 512, 513]);
    v.timescale = 12288;
    v.samples[9].cto = 1025;
    v.samples[10].cto = -513;
    v.samples[11].cto = -512;
    v.edits = vec![(360411, 0)];
    mux::write(&a, &[v], &[]).unwrap();
    json(&["concat", s(&a), s(&a), "-o", s(&b), "--json"]);
    json(&["concat", s(&b), s(&b), s(&b), "-o", s(&c), "--json"]);
    let m = Mp4::open(&b).unwrap();
    let length: u64 = m.video().unwrap().edits.iter().map(|e| e.duration).sum();
    let v = retina::media::decode::Video::open(&c).unwrap();
    assert_eq!(mux::ticks(v.pts[48]), length * 2);
}

#[test]
fn conversion_snap_is_independent_of_edit_sums() {
    // At 1.52 s the second picture of edit 19 lies exactly on the
    // inclusive 1.5 ms snap boundary. Summing the edits in seconds
    // used to select the first picture instead.
    let dir = tmp("vfr_timing", "snap");
    let [a, b, c] = ["a", "b", "c"].map(|n| dir.join(format!("{n}.mp4")));
    let mut enc = H264Writer::new(64, 48, 50., &EncodeOpts { qp: 16, keyint: 25, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(64, 48);
    for i in 0..5 {
        bar(i, &mut img);
        enc.push_rgb(&img).unwrap();
    }
    let mut v = enc.into_track().unwrap();
    v.timescale = mux::MOVIE_TIMESCALE;
    for (s, d) in v.samples.iter_mut().zip([14400, 14400, 14400, 14400, 2460]) {
        s.duration = d;
    }
    mux::write(&a, &[v], &[]).unwrap();
    let mut args = vec!["concat"];
    args.extend([s(&a); 19]);
    args.extend(["-o", s(&b), "--json"]);
    json(&args);
    json(&["convert", s(&b), "--fps", "25", "-o", s(&c), "--json"]);
    let source = frames_luma(&a);
    assert_eq!(which(&frames_luma(&c)[38], &source), 1);
}

#[test]
fn actual_missing_sample_still_requests_silence() {
    let dir = tmp("vfr_timing", "sample");
    let [a, b] = ["a", "b"].map(|n| dir.join(format!("{n}.mp4")));
    let tone = audio::opus_track(&sound(4799. / 48000., |t| sine(t, 1000., 0.4)), 128000).unwrap();
    mux::write(&a, &[picture(&[100]), tone], &[]).unwrap();
    let j = json(&["concat", s(&a), s(&a), "-o", s(&b), "--json"]);
    assert_eq!(j["audio_mode"], "flac", "{j}");
    // The sample each clip lacks stays silent; the sound before it is kept.
    let p = audio::decode_file(&b).unwrap().unwrap();
    assert_eq!(p.frames(), 9600);
    for end in [4800, 9600] {
        assert_eq!(p.samples[end - 1], 0., "{end}");
        assert!(p.samples[end - 100..end - 1].iter().any(|x| x.abs() > 0.1), "{end}");
    }
}

#[test]
fn single_frame_at_exact_seam_uses_following_edit_end() {
    let dir = tmp("vfr_timing", "single");
    let [a, b] = ["a", "b"].map(|n| dir.join(format!("{n}.mp4")));
    let mut v = picture(&[1001]);
    v.timescale = 60000;
    mux::write(&a, &[v], &[]).unwrap();
    json(&["concat", s(&a), s(&a), s(&a), s(&a), "-o", s(&b), "--json"]);
    assert_eq!(json(&["info", s(&b), "--json"])["duration_s"], 0.067);
}
