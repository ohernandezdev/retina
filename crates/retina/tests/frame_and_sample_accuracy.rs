//! Frame numbers select their frames
//! however close together the frames are, silence after sound is real silence for
//! every reader, surround sound keeps its front pair when it becomes stereo, the
//! sound and the picture of a join share one clock, and other cases (the
//! montage planner, half-open windows, the budget `info` prints, silences placed to the
//! sample, WebM and its MP4 copy as one stream).
//!
//! Everything goes through Retina itself; no external program runs. Where another reader
//! matters (FFmpeg honours an empty edit only at the start of a track; its stereo
//! downmix of 5.1), the test asserts the property that reader needs and the number it gives,
//! which were measured with FFmpeg 8.0.1 when the fix was made.

mod common;

use common::*;
use retina::media::audio::{self, Pcm};
use retina::media::decode::Video;
use retina::media::encode::{EncodeOpts, H264Writer};
use retina::media::mp4::{Kind, Mp4};
use retina::media::mux::{self, OutSample, OutTrack, Src, MOVIE_TIMESCALE};
use retina::util::Rgb;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn t(name: &str) -> PathBuf {
    tmp("frame_and_sample_accuracy", name)
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

/// Milliseconds as ticks of the movie clock.
fn ms(millis: u64) -> u64 {
    millis * (MOVIE_TIMESCALE as u64 / 1000)
}

/// The sound of a file as Retina decodes it: (rate, channels, interleaved samples).
fn sound_of(path: &Path) -> Pcm {
    audio::decode_file(path).unwrap().unwrap_or_else(|| panic!("{} has no audio", path.display()))
}

fn rms_db(x: &[f32]) -> f64 {
    let e = x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64;
    if e <= 1e-20 {
        -200.0
    } else {
        10.0 * e.log10()
    }
}

/// One channel of `[a, b)` seconds.
fn channel(p: &Pcm, ch: usize, a: f64, b: f64) -> Vec<f32> {
    let (i, j) = ((a * p.rate as f64) as usize, ((b * p.rate as f64) as usize).min(p.frames()));
    (i..j).map(|k| p.samples[k * p.channels + ch]).collect()
}

// ---- frame numbers on frames closer together than a millisecond ----

/// 160×96, ten frames of the moving bar at 0, 20, 40, 40.4, 60.4 ms and so on: frame 3
/// starts 0.4 ms after frame 2.
fn close_vfr(path: &Path) -> Vec<Vec<u8>> {
    let mut enc = H264Writer::new(160, 96, 50.0, &EncodeOpts { qp: 14, keyint: 0, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(160, 96);
    let mut pictures = vec![];
    for k in 0..10 {
        bar(k * 3, &mut img);
        pictures.push(img.luma());
        enc.push_rgb(&img).unwrap();
    }
    let mut track = enc.into_track().unwrap();
    assert_eq!(track.timescale, 50_000);
    track.samples[2].duration = 20;
    mux::write(path, &[track], &[]).unwrap();
    let v = Video::open(path).unwrap();
    let at: Vec<i64> = v.pts.iter().map(|p| (p * 1e6).round() as i64).collect();
    assert_eq!(at[..5], [0, 20_000, 40_000, 40_400, 60_400], "the fixture's frame times, microseconds");
    pictures
}

fn frames_of(v: &Value) -> Vec<u64> {
    v.as_array().unwrap().iter().map(|x| x["frame"].as_u64().unwrap_or_else(|| x.as_u64().unwrap())).collect()
}

#[test]
fn frame_numbers_select_their_frames_however_close_the_frames_are() {
    let dir = t("close_vfr");
    let video = dir.join("close.mp4");
    let pictures = close_vfr(&video);
    let shows = |file: &Path| -> Vec<usize> { frames_luma(file).iter().map(|l| which(l, &pictures)).collect() };

    // A frame number is that frame, also when the next one starts within the half
    // millisecond that a printed time is matched with.
    let one = json(&["inspect", s(&video), "--frame", "2", "--out", s(&dir.join("one")), "--json"]);
    assert_eq!(frames_of(&one["images"]), vec![2], "inspect --frame 2: {one}");
    let (_, _, px) = png_luma(&dir.join("one").join(one["images"][0]["file"].as_str().unwrap()));
    assert_eq!(which(&px, &pictures), 2, "inspect --frame 2 exported another picture");
    for (range, want) in [("2..3", vec![2]), ("3..4", vec![3]), ("1..4", vec![1, 2, 3])] {
        let i = json(&["inspect", s(&video), "--frames", range, "--out", s(&dir.join("range")), "--json"]);
        assert_eq!(frames_of(&i["images"]), want, "inspect --frames {range}: {i}");
        let st = json(&["inspect", s(&video), "--frames", range, "--stats-only", "--per-frame", "--json"]);
        assert_eq!(frames_of(&st["frames"]["frame"]), want, "inspect --frames {range} --stats-only: {st}");
        let sh = json(&["sheet", s(&video), "--frames", range, "--out", s(&dir.join("sheet.png")), "--json"]);
        assert_eq!(frames_of(&sh["tiles"]), want, "sheet --frames {range}: {sh}");
    }

    // A cut by frame numbers holds those frames: as many as asked for, and those pictures.
    for (a, b) in [(0usize, 3usize), (2, 3), (3, 4), (2, 4), (0, 10), (3, 10)] {
        let cut = dir.join(format!("cut_{a}_{b}.mp4"));
        let c = json(&["trim", s(&video), "--start-frame", &a.to_string(), "--end-frame", &b.to_string(), "-o", s(&cut), "--json"]);
        assert_eq!(c["frames"].as_u64(), Some((b - a) as u64), "trim {a}..{b} reports {c}");
        assert_eq!(shows(&cut), (a..b).collect::<Vec<_>>(), "trim {a}..{b} shows other frames than it was asked for");
        // The cut lasts as long as its frames do in the source (its last one until the next).
        let want = Video::open(&video).unwrap();
        let end = want.pts.get(b).copied().unwrap_or(want.pts[9] + 0.02);
        let m = Mp4::open(&cut).unwrap();
        let v = m.video().unwrap();
        let ticks: u64 = v.edits.iter().map(|e| e.duration).sum();
        assert_eq!(m.movie_timescale, MOVIE_TIMESCALE);
        assert!((ticks as f64 / MOVIE_TIMESCALE as f64 - (end - want.pts[a])).abs() < 2e-6, "trim {a}..{b}: {ticks} ticks for {} s", end - want.pts[a]);
    }
}

fn png_luma(path: &Path) -> (usize, usize, Vec<u8>) {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut r = dec.read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).unwrap();
    let (w, h) = (info.width as usize, info.height as usize);
    let img = Rgb { w, h, data: buf[..w * h * 3].to_vec() };
    (w, h, img.luma())
}

#[test]
fn a_cut_finer_than_the_timeline_is_made_whole_or_refused_never_written_short() {
    // Frame 1 lasts a tenth of a tick of the movie clock. Cut alone it is given one tick and
    // shows that frame and no other. A cut that must end between frame 1 and frame 2 has no
    // place on the timeline that shows the one without the other: it is refused, and no file
    // that reports success with a frame missing is left.
    let dir = t("too_fine");
    let video = dir.join("fine.mp4");
    let mut enc = H264Writer::new(160, 96, 50.0, &EncodeOpts { qp: 14, keyint: 0, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(160, 96);
    let mut pictures = vec![];
    for k in 0..4 {
        bar(k * 5, &mut img);
        pictures.push(img.luma());
        enc.push_rgb(&img).unwrap();
    }
    let mut track = enc.into_track().unwrap();
    track.timescale = 7_200_000;
    track.samples.iter_mut().for_each(|s| s.duration = 144_000);
    track.samples[1].duration = 1;
    mux::write(&video, &[track], &[]).unwrap();
    let cut = dir.join("short.mp4");
    let (code, v) = json_any(&["trim", s(&video), "--start-frame", "0", "--end-frame", "2", "-o", s(&cut), "--json"]);
    assert_eq!(code, Some(1), "{v}");
    assert!(v["error"].as_str().is_some_and(|e| e.contains("1 frames instead of the 2 asked for")), "{v}");
    assert!(!cut.exists(), "a cut with a frame missing was left behind");
    for (a, b) in [(1usize, 2usize), (1, 3), (2, 4), (0, 4)] {
        let cut = dir.join("cut.mp4");
        let c = json(&["trim", s(&video), "--start-frame", &a.to_string(), "--end-frame", &b.to_string(), "-o", s(&cut), "--json"]);
        assert_eq!(c["frames"].as_u64(), Some((b - a) as u64), "{c}");
        let shows: Vec<usize> = frames_luma(&cut).iter().map(|l| which(l, &pictures)).collect();
        assert_eq!(shows, (a..b).collect::<Vec<_>>(), "trim {a}..{b}");
    }
}

// ---- a cut keeps every sample of its sound ----

#[test]
fn cuts_and_joins_keep_every_sample_of_their_sound() {
    let dir = t("samples");
    let src = dir.join("src.mp4");
    // 24 fps: a frame is 2000 samples of 48 kHz sound, and 41.667 ms.
    encode_av(&src, 160, 96, 24, 48, bar, Some(&sound(2.0, |t| sine(t, 440.0, 0.3))));
    let one = dir.join("one.mp4");
    json(&["trim", s(&src), "--start-frame", "7", "--end-frame", "8", "-o", s(&one), "--json"]);
    assert_eq!(sound_of(&one).frames(), 2000, "one 24 fps frame of sound");
    let two = dir.join("two.mp4");
    json(&["trim", s(&src), "--start-frame", "7", "--end-frame", "9", "-o", s(&two), "--json"]);
    assert_eq!(sound_of(&two).frames(), 4000, "two frames");
    let joined = dir.join("joined.mp4");
    let j = json(&["concat", s(&one), s(&one), s(&two), "-o", s(&joined), "--json"]);
    assert_eq!(sound_of(&joined).frames(), 8000, "four frames joined: {j}");
    assert_eq!(j["frames"], 4);
}

// ---- silence after sound ----

/// 2 s, 192×108, 24 fps, with a 440 Hz tone: the bundled HEVC + AAC clip, or the same length
/// of H.264 + Opus.
fn audible(dir: &Path, codec: &str) -> PathBuf {
    if codec == "aac" {
        return fixture("hevc_open_gop.mp4");
    }
    let p = dir.join("opus.mp4");
    encode_av(&p, 192, 108, 24, 48, bar, Some(&sound(2.0, |t| sine(t, 440.0, 0.25))));
    p
}

#[test]
fn a_clip_without_sound_is_real_silence_wherever_it_is_joined() {
    for codec in ["aac", "opus"] {
        let dir = t(&format!("silence_{codec}"));
        let a = audible(&dir, codec);
        let quiet = dir.join("quiet.mp4");
        json(&["mux", s(&a), "--strip-audio", "-o", s(&quiet), "--json"]);
        // (name, clips, where the silence is, where the sound is)
        let cases: [(&str, Vec<&Path>, (f64, f64), Vec<(f64, f64)>); 3] = [
            ("outro", vec![&a, &quiet], (2.0, 4.0), vec![(0.0, 2.0)]),
            ("middle", vec![&a, &quiet, &a], (2.0, 4.0), vec![(0.0, 2.0), (4.0, 6.0)]),
            ("intro", vec![&quiet, &a], (0.0, 2.0), vec![(2.0, 4.0)]),
        ];
        for (name, clips, gap, loud) in cases {
            let out = dir.join(format!("{name}.mp4"));
            let mut args = vec!["concat"];
            args.extend(clips.iter().map(|c| s(c)));
            args.extend(["-o", s(&out), "--json"]);
            let j = json(&args);
            let what = format!("{codec} {name}: {j}");
            // Every join writes the sound once, silence included, as lossless FLAC.
            assert_eq!(j["audio_mode"], "flac", "{what}");
            assert_eq!(j["audio"]["codec"], "flac", "{what}");

            // An empty edit is a delay: readers honour it at the start of a track only, and
            // FFmpeg replays or skips media on a later one (it played the tone again, at
            // -21 dBFS, through the silent clip). After the first sound, silence must be
            // media: with these files FFmpeg 8.0.1 measures -inf dBFS inside the gap and the
            // tone on time on both sides.
            let m = Mp4::open(&out).unwrap();
            let at = m.tracks.iter().find(|t| t.kind == Kind::Audio).unwrap();
            let first_media = at.edits.iter().position(|e| e.media_time >= 0).expect("an audio edit with media");
            let late_gaps: Vec<_> = at.edits[first_media..].iter().filter(|e| e.media_time < 0).collect();
            assert!(late_gaps.is_empty(), "{what}: an empty edit after sound, which FFmpeg does not play as silence: {late_gaps:?}");
            // The track plays for as long as the picture.
            let ticks: u64 = at.edits.iter().map(|e| e.duration).sum();
            assert_eq!(ticks, ms(2000) * clips.len() as u64, "{what}: audio edits");

            // Retina's own reader: digital silence inside the gap, the tone on both sides.
            let p = sound_of(&out);
            assert_eq!(p.frames(), 96_000 * clips.len(), "{what}");
            let inside = channel(&p, 0, gap.0 + 0.1, gap.1 - 0.1);
            assert!(rms_db(&inside) < -80.0, "{what}: {} dBFS inside the silent clip", rms_db(&inside));
            for &(x, y) in &loud {
                let tone = channel(&p, 0, x + 0.1, y - 0.1);
                assert!(rms_db(&tone) > -30.0, "{what}: {} dBFS where the tone plays", rms_db(&tone));
            }
            let listed = json(&["audio", s(&out), "--json"]);
            let sil = &listed["audio"]["silences"];
            assert_eq!(sil.as_array().map(|x| x.len()), Some(1), "{what}: {sil}");
            assert!((f(&sil[0][0]) - gap.0).abs() < 0.03 && (f(&sil[0][1]) - gap.1).abs() < 0.03, "{what}: {sil}");
        }
    }
}

#[test]
fn silence_packets_decode_to_silence_and_only_exist_for_codecs_that_have_them() {
    let dir = t("silence_packets");
    // AAC-LC from the fixture, Opus from Retina's encoder: a packet each, which decodes to
    // nothing when it follows the track's own packets.
    for codec in ["aac", "opus"] {
        let a = audible(&dir, codec);
        let m = Mp4::open(&a).unwrap();
        let at = m.audio().unwrap();
        let sil = audio::silence_for(at).unwrap_or_else(|| panic!("no silent packet for {codec}"));
        assert_eq!(sil.duration, if codec == "aac" { 1024 } else { 960 });
        assert!(sil.packet.len() <= 16, "{codec}: {} bytes", sil.packet.len());
    }
    // Vorbis and PCM have none: silence in such a track is encoded with the sound.
    let m = Mp4::open(&fixture("vp8_vorbis.webm")).unwrap();
    assert!(audio::silence_for(m.audio().unwrap()).is_none());
}

// ---- surround sound into stereo ----

/// A 2 s video with 5.1 PCM sound (WAVE order): 500 Hz at half scale on the front left, the
/// same inverted on the front right, nothing elsewhere.
fn surround_clip(path: &Path) {
    let mut enc = H264Writer::new(160, 96, 24.0, &EncodeOpts { qp: 20, keyint: 24, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(160, 96);
    for k in 0..48 {
        bar(k, &mut img);
        enc.push_rgb(&img).unwrap();
    }
    let video = enc.into_track().unwrap();
    let block = |from: usize| -> Vec<u8> {
        (from..from + 4800)
            .flat_map(|i| {
                let x = (sine(i as f64 / 48_000.0, 500.0, 0.5) * 32767.0).round() as i16;
                [x, -x, 0, 0, 0, 0]
            })
            .flat_map(|v| v.to_le_bytes())
            .collect()
    };
    let samples = (0..20)
        .map(|k| {
            let b = block(k * 4800);
            OutSample { size: b.len() as u32, src: Src::Mem(b), duration: 4800, cto: 0, sync: true }
        })
        .collect();
    let sound = OutTrack {
        kind: Kind::Audio,
        timescale: 48_000,
        entry: mux::audio_entry(b"sowt", 6, 48_000, 16, &[(b"chan", &[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 63, 0, 0, 0, 0])]),
        samples,
        edits: vec![],
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    };
    mux::write(path, &[video, sound], &[]).unwrap();
}

#[test]
fn surround_sound_keeps_its_front_pair_when_it_becomes_stereo() {
    let dir = t("surround");
    let six = dir.join("six.mp4");
    surround_clip(&six);
    let src = json(&["audio", s(&six), "--json"]);
    assert_eq!(src["audio"]["channels"], 6, "{src}");
    // A second clip with another kind of sound: the join encodes both to Opus stereo.
    let other = dir.join("other.mp4");
    encode_av(&other, 160, 96, 24, 48, bar, Some(&sound(2.0, |t| sine(t, 440.0, 0.25))));
    let out = dir.join("joined.mp4");
    let j = json(&["concat", s(&six), s(&other), "-o", s(&out), "--json"]);
    assert_eq!((j["audio_mode"].as_str(), j["audio"]["channels"].as_u64()), (Some("flac"), Some(2)), "{j}");

    // Front left and right stay left and right, 3 dB-down centre and surrounds and no LFE,
    // scaled by 1 / (1 + 2 * 0.7071): 0.5 / sqrt(2) * 0.4142 is -16.69 dBFS on each side,
    // what FFmpeg's `aformat=channel_layouts=stereo` gives. The two sides stay in opposite
    // phase: their mix is silence, which is what averaging the six channels made of all of it.
    let p = sound_of(&out);
    assert_eq!(p.channels, 2);
    let (l, r) = (channel(&p, 0, 0.2, 1.8), channel(&p, 1, 0.2, 1.8));
    for (side, x) in [("left", &l), ("right", &r)] {
        assert!((rms_db(x) + 16.69).abs() < 0.5, "{side}: {} dBFS, expected -16.69", rms_db(x));
    }
    let mix: Vec<f32> = l.iter().zip(&r).map(|(a, b)| (a + b) / 2.0).collect();
    assert!(rms_db(&mix) < -40.0, "the sides are no longer in opposite phase: their mix is {} dBFS", rms_db(&mix));

    // What was done to the six channels is said.
    let notes = j["notes"].to_string();
    assert!(notes.contains("5.1") && notes.contains("mixed down to stereo"), "the downmix is not said: {notes}");

    // The same through `audio --mono`.
    let wav = dir.join("mono.wav");
    json(&["audio", s(&six), "--wav", s(&wav), "--mono", "--json"]);
    assert!(rms_db(&sound_of(&wav).samples) < -40.0, "FL = -FR mixed to mono is silence");
}

#[test]
fn downmix_follows_the_layout_and_says_what_it_did() {
    let frame = |c: usize, on: usize| -> Pcm {
        Pcm {
            channel_mask: match c {
                6 => 0x3f,
                8 => 0x63f,
                _ => 0,
            },
            rate: 48_000,
            channels: c,
            samples: (0..c).map(|k| if k == on { 1.0 } else { 0.0 }).collect(),
            codec: String::new(),
        }
    };
    let g = 1.0 / (1.0 + 2.0 * std::f32::consts::FRAC_1_SQRT_2);
    let c = std::f32::consts::FRAC_1_SQRT_2 * g;
    // 5.1 in WAVE order: FL FR FC LFE BL BR.
    let want = [[g, 0.0], [0.0, g], [c, c], [0.0, 0.0], [c, 0.0], [0.0, c]];
    for (ch, w) in want.iter().enumerate() {
        let got = audio::remix(&frame(6, ch), 2).samples;
        assert!((got[0] - w[0]).abs() < 1e-6 && (got[1] - w[1]).abs() < 1e-6, "5.1 channel {ch}: {got:?}, expected {w:?}");
    }
    // Every channel at full scale cannot clip.
    let full = Pcm { channel_mask: 0x63f, rate: 48_000, channels: 8, samples: vec![1.0; 8], codec: String::new() };
    assert!(audio::remix(&full, 2).samples.iter().all(|x| *x <= 1.0 + 1e-6));
    // Unknown positions retain the first pair and include the remaining channels.
    let right = audio::remix(&frame(4, 1), 2);
    assert!(right.samples[0] == 0. && right.samples[1] > 0.);
    assert!(audio::remix(&frame(4, 3), 2).samples.iter().all(|x| *x > 0.));
    assert!(audio::downmix_note(&frame(4, 0), false).unwrap().contains("unknown"));
    assert!(audio::downmix_note(&full, false).unwrap().contains("7.1"));
    assert!(audio::downmix_note(&frame(2, 0), false).is_none() && audio::downmix_note(&frame(1, 0), false).is_none());
    // Mono and stereo are what they were.
    let st = Pcm { channel_mask: 0, rate: 48_000, channels: 2, samples: vec![0.5, -0.25], codec: String::new() };
    assert_eq!(audio::remix(&st, 1).samples, vec![0.125]);
    assert_eq!(audio::remix(&audio::remix(&st, 1), 2).samples, vec![0.125, 0.125]);
}

// ---- one clock for sound and picture ----

/// 7 frames at 24 fps (291.667 ms, not a whole number of milliseconds) with a click at the
/// start of its sound, `channels` channels.
fn click_clip(path: &Path, channels: usize) {
    let n = 14_000;
    let mono: Vec<f32> = (0..n).map(|i| if i < 240 { sine(i as f64 / 48_000.0, 3000.0, 0.8) } else { 0.0 }).collect();
    let pcm =
        Pcm { channel_mask: 0, rate: 48_000, channels, samples: mono.iter().flat_map(|&x| std::iter::repeat_n(x, channels)).collect(), codec: "pcm".into() };
    encode_av(path, 160, 96, 24, 7, bar, Some(&pcm));
}

#[test]
fn a_hundred_joins_keep_the_sound_on_the_picture() {
    let dir = t("drift");
    // Mono and stereo Opus are not the same kind of track: the join decodes and encodes the
    // sound, clip by clip.
    let (a, b) = (dir.join("a.mp4"), dir.join("b.mp4"));
    click_clip(&a, 1);
    click_clip(&b, 2);
    let out = dir.join("long.mp4");
    let mut args = vec!["concat"];
    for _ in 0..50 {
        args.extend([s(&a), s(&b)]);
    }
    args.extend(["-o", s(&out), "--json"]);
    let j = json(&args);
    assert_eq!((j["audio_mode"].as_str(), j["frames"].as_u64()), (Some("flac"), Some(700)), "{j}");

    // The two tracks end together: within one sample.
    let m = Mp4::open(&out).unwrap();
    let len = |kind: Kind| m.tracks.iter().find(|t| t.kind == kind).unwrap().edits.iter().map(|e| e.duration).sum::<u64>() as f64 / m.movie_timescale as f64;
    let (video_s, audio_s) = (len(Kind::Video), len(Kind::Audio));
    assert!((video_s - audio_s).abs() <= 1.0 / 48_000.0, "after 100 clips the video lasts {video_s} s and the sound {audio_s} s");
    assert!((video_s - 700.0 / 24.0).abs() < 1e-4, "100 clips of 7 frames at 24 fps last {video_s} s");

    // Every clip's click is where its first frame is: the last one as much as the first.
    let v = Video::open(&out).unwrap();
    let p = sound_of(&out);
    let mono: Vec<f32> = p.samples.chunks_exact(p.channels).map(|f| f[0]).collect();
    for clip in [0usize, 1, 50, 99] {
        let start = ((v.pts[clip * 7] - v.pts[0]) * 48_000.0).round() as i64;
        // The click: the first sample above a tenth of full scale near the clip's start.
        let (lo, hi) = ((start - 6000).max(0) as usize, (start + 6000) as usize);
        let onset = (lo..hi.min(mono.len())).find(|&i| mono[i].abs() > 0.1).unwrap_or_else(|| panic!("clip {}: no click near {start}", clip + 1)) as i64;
        // One Opus frame is 960 samples; the click is found to a few samples.
        assert!(
            (onset - start).abs() <= 48,
            "clip {}: its click is at sample {onset}, its first frame at {start}: {} ms apart",
            clip + 1,
            (onset - start) as f64 / 48.0
        );
    }
}

#[test]
fn a_hundred_webm_clips_join_with_sound_as_long_as_the_picture() {
    // The bundled VP8 + Vorbis clip: 48 frames whose millisecond timestamps add up to
    // 1999.667 ms. Vorbis cannot be copied into MP4, so the sound is encoded.
    let dir = t("drift_webm");
    let clip = fixture("vp8_vorbis.webm");
    let out = dir.join("long.mp4");
    let mut args = vec!["concat"];
    args.extend(std::iter::repeat_n(s(&clip), 100));
    args.extend(["-o", s(&out), "--json"]);
    let j = json(&args);
    assert_eq!(j["frames"], 4800, "{j}");
    let m = Mp4::open(&out).unwrap();
    let len = |kind: Kind| m.tracks.iter().find(|t| t.kind == kind).unwrap().edits.iter().map(|e| e.duration).sum::<u64>() as f64 / m.movie_timescale as f64;
    assert!((len(Kind::Video) - len(Kind::Audio)).abs() <= 1.0 / 48_000.0, "video {} s, sound {} s", len(Kind::Video), len(Kind::Audio));
    // Where the last clip's picture starts, to the sample, its sound is the first clip's.
    let v = Video::open(&out).unwrap();
    let p = sound_of(&out);
    let start = ((v.pts[99 * 48] - v.pts[0]) * 48_000.0).round() as usize;
    let (first, last) = (&p.samples[4800..24_000], &p.samples[start + 4800..start + 24_000]);
    let diff: Vec<f32> = first.iter().zip(last).map(|(a, b)| a - b).collect();
    assert!(rms_db(&diff) < rms_db(first) - 20.0, "the last clip's sound is {} dB under the first clip's when laid on it", rms_db(first) - rms_db(&diff));
}

// ---- a montage that fits the hold allowance ----

/// 64×48 frames whose columns spell `id` in binary (4 px a bit).
fn stripes(id: usize) -> retina::media::frame::Yuv {
    let mut y = retina::media::frame::Yuv::new(64, 48);
    for i in 0..y.y.len() {
        y.y[i] = if (id >> ((i % 64) / 4)) & 1 == 1 { 220 } else { 30 };
    }
    y
}

fn striped_take(frames: usize) -> OutTrack {
    let mut w = H264Writer::new(64, 48, 50.0, &EncodeOpts { qp: 16, keyint: 0, screen: false, bt709: false }).unwrap();
    for k in 0..frames {
        w.push_at(&stripes(k), k as f64 / 50.0).unwrap();
    }
    w.into_track().unwrap()
}

#[test]
fn a_montage_that_returns_to_one_long_take_is_decoded_not_refused() {
    // One 600-frame take in a single group of pictures, cut into 24 half seconds, with a
    // 10-frame insert (a group of its own) after each: 840 frames, 48 edits.
    let dir = t("montage");
    let p = dir.join("montage.mp4");
    let mut vt = striped_take(600);
    let ts = vt.timescale as i64;
    for _ in 0..24 {
        let insert = striped_take(10);
        assert_eq!(vt.entry, insert.entry);
        vt.samples.extend(insert.samples);
    }
    vt.edits = (0..24i64).flat_map(|i| [(ms(500), i * ts / 2), (ms(200), 12 * ts + i * ts / 5)]).collect();
    mux::write(&p, &[vt], &[]).unwrap();
    let v = Video::open(&p).unwrap();
    assert_eq!(v.frames(), 840);
    let want: Vec<usize> = (0..840).collect();
    let mut got = vec![];
    let id = |pl: &retina::media::frame::Planes| (0..16).map(|b| ((pl.y[24 * pl.sy + b * 4 + 2] > 128) as usize) << b).sum::<usize>();
    let n = v
        .decode(&want, 64 * 48 * 3, |_, pl| id(pl), |i, x| got.push((i, x)))
        .unwrap_or_else(|e| panic!("an 840-frame montage of 64x48 frames was refused: {e:#}"));
    assert_eq!(n, 840);
    for (k, (i, x)) in got.into_iter().enumerate() {
        // 25 frames of the take, then the 10 of an insert (numbered from 0).
        let expect = if k % 35 < 25 { k / 35 * 25 + k % 35 } else { k % 35 - 25 };
        assert_eq!((i, x), (k, expect), "frame {k} shows picture {x}");
    }
    // Whatever the number of decoder threads.
    for threads in ["1", "3", "16"] {
        let o = std::process::Command::new(BIN).args(["qa", s(&p), "--no-audio", "--json"]).env("RETINA_THREADS", threads).output().unwrap();
        let qa: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{threads} threads: {e}: {}", String::from_utf8_lossy(&o.stderr)));
        assert_eq!(qa["video"]["frames_decoded"], 840, "{threads} threads: {qa}");
    }
}

// ---- one convention for where a range ends ----

#[test]
fn windows_frame_ranges_and_cuts_end_in_the_same_place() {
    let dir = t("half_open");
    let video = dir.join("v.mp4");
    encode_av(&video, 160, 96, 25, 50, bar, None);
    // Frames 5 and 6 are 0.20..0.28 s. Said in frames or in seconds, to inspect, sheet or
    // trim, that is the same two frames, and what one command prints the others take.
    let by_frames = json(&["inspect", s(&video), "--frames", "5..7", "--stats-only", "--json"]);
    let w = &by_frames["window"];
    assert_eq!((w["frame_range"].clone(), f(&w["start_s"]), f(&w["end_s"])), (serde_json::json!([5, 7]), 0.2, 0.28), "{by_frames}");
    let window = format!("{}..{}", w["start_s"], w["end_s"]);
    let by_time = json(&["inspect", s(&video), "--window", &window, "--stats-only", "--json"]);
    assert_eq!(by_time["window"]["frame_range"], serde_json::json!([5, 7]), "inspect --window {window} --stats-only: {by_time}");
    let images = json(&["inspect", s(&video), "--window", &window, "--out", s(&dir.join("i")), "--json"]);
    assert_eq!((frames_of(&images["images"]), images["window"]["frame_range"].clone()), (vec![5, 6], serde_json::json!([5, 7])), "{images}");
    let sheet = json(&["sheet", s(&video), "--window", &window, "--out", s(&dir.join("s.png")), "--json"]);
    assert_eq!((frames_of(&sheet["tiles"]), sheet["window"]["frame_range"].clone()), (vec![5, 6], serde_json::json!([5, 7])), "{sheet}");
    let sheet = json(&["sheet", s(&video), "--frames", "5..7", "--out", s(&dir.join("s.png")), "--json"]);
    assert_eq!((f(&sheet["window"]["start_s"]), f(&sheet["window"]["end_s"])), (0.2, 0.28), "{sheet}");
    let cut = json(&["trim", s(&video), "--start", &w["start_s"].to_string(), "--end", &w["end_s"].to_string(), "-o", s(&dir.join("cut.mp4")), "--json"]);
    assert_eq!((cut["frame_range"].clone(), f(&cut["start_s"]), f(&cut["end_s"])), (serde_json::json!([5, 7]), 0.2, 0.28), "{cut}");

    // The end of the video is the end of the last frame; a window of no length is the frame
    // on screen then.
    let all = json(&["inspect", s(&video), "--window", "0..2", "--stats-only", "--json"]);
    assert_eq!((all["window"]["frame_range"].clone(), f(&all["window"]["end_s"])), (serde_json::json!([0, 50]), 2.0), "{all}");
    let tail = json(&["inspect", s(&video), "--frames", "48..50", "--stats-only", "--json"]);
    assert_eq!(f(&tail["window"]["end_s"]), 2.0, "{tail}");
    let moment = json(&["inspect", s(&video), "--window", "0.21..0.21", "--out", s(&dir.join("m")), "--json"]);
    assert_eq!(frames_of(&moment["images"]), vec![5], "{moment}");
}

// ---- what `info` says about the budget ----

#[test]
fn info_says_where_its_budget_comes_from_and_refuses_what_analyze_refuses() {
    let dir = t("info_budget");
    let video = dir.join("v.mp4");
    encode_av(&video, 160, 96, 25, 50, bar, None);
    let i = json(&["info", s(&video), "--json"]);
    let tk = &i["tokens"];
    assert_eq!(
        (tk["retina_budget"].as_u64(), tk["retina_budget_source"].as_str(), tk["retina_budget_min"].as_u64()),
        (Some(800), Some("default"), Some(800)),
        "{i}"
    );
    let basis = tk["retina_budget_basis"].as_str().unwrap();
    assert!(basis.contains("held to the cost of one frame per second") && basis.contains("raises it"), "{basis}");
    assert!(tk["retina_budget_is"].as_str().unwrap().contains("starts with"), "{i}");
    let i = json(&["info", s(&video), "--budget-tokens", "8000", "--json"]);
    assert_eq!((i["tokens"]["retina_budget"].as_u64(), i["tokens"]["retina_budget_source"].as_str()), (Some(8000), Some("given")), "{i}");
    // A budget `analyze` refuses is not printed as one it would use.
    let (code, v) = json_any(&["info", s(&video), "--budget-tokens", "799", "--json"]);
    assert_eq!(code, Some(1), "{v}");
    assert!(v["error"].as_str().is_some_and(|e| e.contains("at least 800")), "{v}");
    let (code, a) = json_any(&["analyze", s(&video), "--budget-tokens", "799", "--out", s(&dir.join("a")), "--json"]);
    assert_eq!((code, a["error"].as_str()), (Some(1), v["error"].as_str()), "info and analyze say the same");
    let text = String::from_utf8(run(&["info", s(&video)]).stdout).unwrap();
    assert!(text.contains("starting budget 800") && text.contains("budget: default"), "{text}");
}

// ---- a silence of exactly the shortest length, wherever it starts ----

#[test]
fn a_300_ms_gap_is_a_silence_whatever_its_phase() {
    let dir = t("gap_phase");
    // 14,400 zero samples in a 1 kHz tone. Counted in 10 ms windows, a gap that starts
    // between two window boundaries has only 29 whole quiet windows.
    for start in [13_440usize, 13_441, 13_488, 13_680, 13_871, 13_919, 13_920] {
        let mut p = sound(4.0, |t| sine(t, 1000.0, 0.5));
        p.samples[start..start + 14_400].fill(0.0);
        let wav = dir.join(format!("g{start}.wav"));
        audio::write_wav(&p, &wav).unwrap();
        let a = json(&["audio", s(&wav), "--json"]);
        let sil = &a["audio"]["silences"];
        assert_eq!(sil.as_array().map(|x| x.len()), Some(1), "a gap from sample {start}: {sil}");
        let (from, to) = (start as f64 / 48_000.0, (start + 14_400) as f64 / 48_000.0);
        assert!((f(&sil[0][0]) - from).abs() <= 0.0011 && (f(&sil[0][1]) - to).abs() <= 0.0011, "a gap {from}..{to} s is listed as {sil}");
        assert_eq!(a["audio"]["silent_pct"], 7.5, "{a}");
    }
    // One sample short of 300 ms is not one.
    let mut p = sound(4.0, |t| sine(t, 1000.0, 0.5));
    p.samples[13_500..13_500 + 14_380].fill(0.0);
    let wav = dir.join("short.wav");
    audio::write_wav(&p, &wav).unwrap();
    let a = json(&["audio", s(&wav), "--json"]);
    assert_eq!(a["audio"]["silences"].as_array().map(|x| x.len()), Some(0), "{a}");
}

// ---- a WebM and Retina's MP4 copy of it are the same stream ----

#[test]
fn a_webm_joins_with_its_own_silent_mp4_copy() {
    let dir = t("vp8_copy");
    let webm = fixture("vp8_vorbis.webm");
    let copy = dir.join("copy.mp4");
    json(&["mux", s(&webm), "--strip-audio", "-o", s(&copy), "--json"]);
    for (name, clips) in [("copy_first", [&copy, &webm]), ("webm_first", [&webm, &copy])] {
        let out = dir.join(format!("{name}.mp4"));
        let j = json(&["concat", s(clips[0]), s(clips[1]), "-o", s(&out), "--json"]);
        assert_eq!((j["frames"].as_u64(), j["codec"].as_str(), j["audio_mode"].as_str()), (Some(96), Some("vp8"), Some("flac")), "{name}: {j}");
        let p = sound_of(&out);
        let (quiet, tone) = if name == "copy_first" { ((0.1, 1.9), (2.1, 3.9)) } else { ((2.1, 3.9), (0.1, 1.9)) };
        assert!(rms_db(&channel(&p, 0, quiet.0, quiet.1)) < -60.0 && rms_db(&channel(&p, 0, tone.0, tone.1)) > -30.0, "{name}");
    }
    // Clips that do differ are still refused, and the message says in what.
    let other = dir.join("other.mp4");
    encode_av(&other, 192, 108, 24, 12, bar, None);
    let (code, v) = json_any(&["concat", s(&copy), s(&other), "-o", s(&dir.join("no.mp4")), "--json"]);
    assert_eq!(code, Some(1), "{v}");
    assert!(v["error"].as_str().is_some_and(|e| e.contains("the codec differs")), "{v}");
}
