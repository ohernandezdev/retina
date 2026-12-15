//! WebM/Matroska and the codecs beyond H.264 (HEVC, VP8, VP9, AV1), checked against FFmpeg.
//!
//! The fixtures in `tests/fixtures` were made once with FFmpeg (see the README there); the
//! expected checksums and pixel grids below are FFmpeg's own decode of them. Nothing here runs
//! an external program.

mod common;

use common::*;
use retina::media::decode::Video;
use retina::media::mp4::{Kind, Mp4};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// Every frame decoded, as tight 8-bit 4:2:0 planes in display order.
fn decode_all(p: &Path) -> (Video, Vec<(usize, usize, Vec<u8>, Vec<u8>, Vec<u8>)>) {
    let v = Video::open(p).unwrap_or_else(|e| panic!("open {}: {e:#}", p.display()));
    let want: Vec<usize> = (0..v.frames()).collect();
    let mut out = vec![];
    v.decode(
        &want,
        1,
        |_, p| {
            let (cw, ch) = (p.w.div_ceil(2), p.h.div_ceil(2));
            let rows = |b: &[u8], s: usize, w: usize, h: usize| (0..h).flat_map(|r| b[r * s..r * s + w].to_vec()).collect::<Vec<u8>>();
            (p.w, p.h, rows(p.y, p.sy, p.w, p.h), rows(p.u, p.suv, cw, ch), rows(p.v, p.suv, cw, ch))
        },
        |_, f| out.push(f),
    )
    .unwrap();
    (v, out)
}

fn sha(frames: &[(usize, usize, Vec<u8>, Vec<u8>, Vec<u8>)]) -> String {
    let mut h = Sha256::new();
    for f in frames {
        h.update(&f.2);
        h.update(&f.3);
        h.update(&f.4);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// FFmpeg's decode of every frame (`-pix_fmt yuv420p -f hash -hash sha256`).
const EXACT: [(&str, &str, usize, &str); 5] = [
    ("av1_opus.webm", "av1", 48, "d394aef6122e7eaf7814f564520b929bd5f7b4734661cfb7178ce264b4feee0f"),
    ("av1_long_gop.webm", "av1", 72, "3a3fca1f968d7a9014e15d7bd1eae66b8d56bddbe090349187d6f2bac06d706d"),
    ("hevc_open_gop.mp4", "hevc", 48, "8820f2ea89012afae16bb993aaec148f1c7456a8cf4ec9776e25c2f5b1c20db2"),
    ("mediarecorder_vp9_opus.webm", "vp9", 120, "99bed14d85bfdc90e2985b82aa29d7f500094f8e0fdcdb8ebad648463bd156de"),
    ("vp8_vorbis.webm", "vp8", 48, "adf251a8f722cf89e5393c16574dc197e29aa7bf7828d4880fbfd9d68aedc57e"),
];

#[test]
fn av1_hevc_vp8_vp9_decode_bit_exact_with_ffmpeg() {
    for (name, codec, frames, want) in EXACT {
        let (v, f) = decode_all(&fixture(name));
        assert_eq!(v.codec.name(), codec, "{name}");
        assert_eq!(f.len(), frames, "{name}: frames");
        assert_eq!(sha(&f), want, "{name}: decoded pictures differ from FFmpeg's");
    }
}

/// A mapping thread that stalls (descheduled on a busy host) must not cost a frame: the
/// consumer gives a picture up as lost once 16 + 2 x threads later ones have arrived, and
/// AV1's ring and lent pool could hold more pictures than that past a stalled one (2 of 72
/// frames were dropped at 4 and 8 threads). `RETINA_DEV_AV1_MAP_DELAY_MS` stalls the mapping
/// job of pictures 7 and 36 of this single-GOP stream.
#[test]
fn av1_frames_survive_a_stalled_mapping_thread() {
    let src = fixture("av1_long_gop.webm");
    let md5 = |threads: &str, delay: Option<&str>| {
        let mut c = std::process::Command::new(BIN);
        c.args(["-hide_banner", "-v", "error", "-threads", threads, "-i", s(&src), "-map", "0:v:0", "-f", "framemd5", "-"]).env("RETINA_HWDEC", "off");
        if let Some(ms) = delay {
            c.env("RETINA_DEV_AV1_MAP_DELAY_MS", ms);
        }
        let o = c.output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().lines().filter(|l| !l.starts_with('#')).map(String::from).collect::<Vec<_>>()
    };
    let want = md5("1", None);
    assert_eq!(want.len(), 72);
    for threads in ["4", "8"] {
        let got = md5(threads, Some("300"));
        let missing: Vec<usize> = (0..want.len()).filter(|&i| !got.contains(&want[i])).collect();
        assert!(got == want, "{threads} threads, stalled mapping jobs: {} of 72 frames, missing {missing:?}", got.len());
    }
}

/// A slow consumer is not a stalled AV1 worker. The worker's packet limit counted the time the
/// parent spent handing pictures on (a long `analyze` holds decode runs back for minutes while
/// its scan catches up) and the time mapping threads held the ring slots the worker waited
/// for: the decode ended as "damaged data" and the rest of the video was silently dropped
/// (19,605 of 73,832 frames of a 49-minute AV1 file). Here every 29th picture takes 400 ms to
/// hand on against a 150 ms limit, with mapping threads and without.
#[test]
fn av1_slow_consumer_is_not_a_worker_timeout() {
    let src = fixture("av1_long_gop.webm");
    let md5 = |threads: &str, slow: bool, par: bool| {
        let mut c = std::process::Command::new(BIN);
        c.args(["-hide_banner", "-v", "error", "-threads", threads, "-i", s(&src), "-map", "0:v:0", "-f", "framemd5", "-"]).env("RETINA_HWDEC", "off");
        if slow {
            c.env("RETINA_DEV_AV1_MAP_DELAY_MS", "400").env("RETINA_DEV_AV1_TIMEOUT_MS", "150");
        }
        if !par {
            c.env("RETINA_AV1_PAR", "0");
        }
        let o = c.output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().lines().filter(|l| !l.starts_with('#')).map(String::from).collect::<Vec<_>>()
    };
    let want = md5("1", false, true);
    assert_eq!(want.len(), 72);
    for (threads, par) in [("4", true), ("16", true), ("4", false)] {
        let got = md5(threads, true, par);
        assert!(got == want, "{threads} threads, mapping threads {par}, slow consumer: {} of 72 frames", got.len());
    }
}

#[test]
fn sparse_frames_from_several_gops_match_a_full_decode() {
    // The pipeline splits work at entry points (HEVC: an open GOP's CRA is not one).
    for (name, ..) in EXACT {
        let (v, all) = decode_all(&fixture(name));
        let want: Vec<usize> = (0..v.frames()).step_by(7).collect();
        let mut got = vec![];
        v.decode(&want, 1, |_, p| p.y[..p.w].to_vec(), |d, row| got.push((d, row))).unwrap();
        assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), want, "{name}");
        for (d, row) in got {
            assert_eq!(row, all[d].2[..all[d].0], "{name}: frame {d}");
        }
    }
}

/// A hev1 stream whose size changes at its second IDR picture (192x108, then 160x90 with its
/// own parameter sets in band). The second part comes out scaled to the declared size as
/// FFmpeg's automatic scale does it, and a range that starts there decodes with the picture's
/// own SPS, not the configuration's stale one (libhevc keeps the first SPS it sees).
#[test]
fn hevc_size_change_mid_stream_matches_ffmpeg() {
    let p = fixture("hevc_reschange_hev1.mp4");
    let (_, all) = decode_all(&p);
    assert_eq!(all.len(), 48);
    assert!(all.iter().all(|f| (f.0, f.1) == (192, 108)), "pictures at the declared size");
    assert_eq!(sha(&all), "0512d9245098324cc54e64cc4fbe65f0c7c7f6d8c7ff2db16e04000511a4627e", "decoded pictures differ from FFmpeg's");
    // A range of the second part only (it starts at the 160x90 IDR picture).
    let v = Video::open(&p).unwrap();
    let want: Vec<usize> = (30..48).collect();
    let mut got = vec![];
    v.decode(&want, 1, |_, p| (0..p.h).flat_map(|r| p.y[r * p.sy..r * p.sy + p.w].to_vec()).collect::<Vec<u8>>(), |d, y| got.push((d, y))).unwrap();
    assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), want);
    for (d, y) in got {
        assert_eq!(y, all[d].2, "frame {d}");
    }
}

/// Mean of 8x8 blocks of a plane (row-major, whole blocks only).
fn grid(p: &[u8], w: usize, h: usize, block: usize) -> Vec<f64> {
    let mut g = vec![];
    for by in 0..h / block {
        for bx in 0..w / block {
            let mut s = 0u32;
            for y in 0..block {
                for x in 0..block {
                    s += p[(by * block + y) * w + bx * block + x] as u32;
                }
            }
            g.push(s as f64 / (block * block) as f64);
        }
    }
    g
}

fn max_diff(a: &[f64], b: &[u32]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (x - *y as f64).abs()).fold(0.0, f64::max)
}

#[test]
fn ten_bit_444_and_a_rotated_iphone_style_hevc_mov_look_like_ffmpeg() {
    // HEVC Main 10 in a MOV whose track matrix turns it 90° clockwise (written by FFmpeg).
    // Expected: FFmpeg's auto-rotated first frame, 8x8 block means of Y and U.
    let ry: [u32; 144] = [
        81, 81, 81, 80, 53, 44, 47, 79, 57, 81, 81, 81, 81, 43, 30, 40, 104, 65, 97, 97, 97, 97, 50, 34, 55, 90, 64, 145, 138, 135, 142, 72, 47, 60, 90, 79,
        145, 138, 134, 143, 73, 49, 53, 106, 84, 178, 178, 178, 179, 86, 52, 49, 85, 91, 210, 210, 210, 209, 100, 52, 49, 90, 105, 210, 210, 210, 209, 99, 52,
        54, 110, 110, 41, 41, 41, 41, 39, 49, 39, 63, 35, 41, 41, 41, 41, 39, 40, 28, 60, 34, 57, 57, 57, 57, 34, 27, 28, 97, 49, 106, 106, 105, 96, 33, 62,
        52, 103, 68, 106, 122, 128, 104, 56, 83, 65, 88, 75, 138, 144, 148, 114, 104, 133, 137, 138, 138, 170, 168, 160, 97, 107, 169, 170, 170, 170, 170, 168,
        138, 90, 120, 170, 170, 170, 170,
    ];
    let ru: [u32; 144] = [
        89, 89, 89, 89, 105, 113, 107, 91, 171, 90, 90, 90, 90, 110, 119, 112, 80, 100, 82, 82, 82, 82, 108, 114, 106, 85, 99, 54, 84, 93, 63, 95, 107, 103,
        85, 90, 54, 81, 88, 61, 96, 109, 107, 77, 87, 35, 35, 35, 35, 87, 109, 109, 88, 88, 15, 15, 15, 14, 78, 116, 118, 88, 75, 18, 18, 18, 20, 84, 130, 125,
        75, 75, 237, 237, 237, 237, 168, 139, 144, 121, 168, 240, 240, 240, 240, 171, 146, 149, 122, 169, 230, 230, 230, 231, 174, 152, 149, 96, 163, 202, 201,
        200, 209, 174, 127, 129, 88, 148, 202, 174, 160, 197, 176, 136, 148, 134, 166, 184, 159, 149, 179, 193, 188, 183, 183, 183, 166, 164, 163, 157, 162,
        167, 166, 166, 166, 165, 165, 145, 117, 135, 167, 167, 167, 167,
    ];
    let (v, f) = decode_all(&fixture("hevc10_rot90.mov"));
    assert_eq!((v.rotation, v.width, v.height, v.info.bit_depth), (90, 72, 128, 10));
    assert_eq!(f.len(), 24);
    let (w, h) = (f[0].0, f[0].1);
    assert_eq!((w, h), (72, 128), "frames come out upright");
    assert!(max_diff(&grid(&f[0].2, w, h, 8), &ry) <= 1.0, "luma differs from FFmpeg's upright frame");
    // FFmpeg's reference chroma was upsampled to 4:4:4 (interpolated), so edges differ a little.
    let gu = grid(&f[0].3, w / 2, h / 2, 4);
    let mean = gu.iter().zip(&ru).map(|(a, b)| (a - *b as f64).abs()).sum::<f64>() / gu.len() as f64;
    assert!(mean < 1.0 && max_diff(&gu, &ru) <= 4.0, "chroma differs from FFmpeg's upright frame: mean {mean}, max {}", max_diff(&gu, &ru));

    // VP9 profile 3: 4:4:4 at 10 bits, brought to 8-bit 4:2:0.
    let vy: [u32; 72] = [
        57, 58, 79, 79, 111, 106, 35, 42, 62, 62, 94, 94, 76, 96, 82, 82, 110, 92, 65, 92, 72, 72, 106, 106, 44, 32, 48, 48, 64, 64, 22, 22, 38, 38, 54, 60,
        44, 32, 48, 48, 64, 64, 22, 22, 38, 38, 54, 80, 53, 44, 72, 72, 100, 100, 27, 27, 55, 55, 83, 83, 81, 81, 145, 145, 210, 210, 41, 41, 106, 106, 170,
        170,
    ];
    let vu: [u32; 72] = [
        174, 104, 93, 92, 73, 77, 169, 164, 155, 154, 134, 134, 94, 82, 91, 91, 74, 84, 121, 99, 117, 117, 90, 90, 112, 119, 110, 110, 100, 101, 155, 155, 146,
        145, 136, 131, 112, 119, 110, 110, 100, 100, 155, 156, 146, 146, 137, 114, 106, 112, 96, 96, 79, 81, 175, 176, 160, 160, 144, 144, 90, 89, 54, 53, 16,
        19, 237, 240, 203, 202, 167, 166,
    ];
    let (v, f) = decode_all(&fixture("vp9_444_10bit.webm"));
    assert_eq!((v.info.bit_depth, v.info.chroma, v.info.pix_fmt().as_str()), (10, 3, "yuv444p10le"));
    assert_eq!(f.len(), 12);
    assert!(max_diff(&grid(&f[0].2, 96, 54, 8), &vy) <= 1.0);
    assert!(max_diff(&grid(&f[0].3, 48, 27, 4), &vu) <= 2.0);
}

#[test]
fn info_on_webm_mkv_and_hevc_reports_codecs_containers_and_audio() {
    let cases = [
        ("av1_opus.webm", "av1", "webm", 192, 108, 24.0, 48, Some("opus")),
        ("hevc_open_gop.mp4", "hevc", "mp4", 192, 108, 24.0, 48, Some("aac")),
        ("vp8_vorbis.webm", "vp8", "webm", 192, 108, 24.0, 48, Some("vorbis")),
        ("hevc10_rot90.mov", "hevc", "mp4", 72, 128, 24.0, 24, None),
        ("vp9_444_10bit.webm", "vp9", "webm", 96, 54, 12.0, 12, None),
    ];
    for (name, codec, container, w, h, fps, frames, audio) in cases {
        let m = json(&["info", s(&fixture(name)), "--json"]);
        assert_eq!(m["codec"], codec, "{name}");
        assert_eq!(m["container"], container, "{name}");
        assert_eq!((m["width"].as_u64(), m["height"].as_u64()), (Some(w), Some(h)), "{name}");
        assert_eq!(m["fps"].as_f64(), Some(fps), "{name}");
        assert_eq!(m["frames"].as_u64(), Some(frames), "{name}");
        assert_eq!(m["audio"]["codec"].as_str(), audio, "{name}: {}", m["audio"]);
    }
    let m = json(&["info", s(&fixture("hevc10_rot90.mov")), "--json"]);
    assert_eq!((m["rotation_deg"].as_i64(), m["profile"].as_str(), m["pix_fmt"].as_str()), (Some(90), Some("Main 10"), Some("yuv420p10le")));
    // MediaRecorder: unknown-size segment, no cues, no duration, variable frame rate.
    let m = json(&["info", s(&fixture("mediarecorder_vp9_opus.webm")), "--json"]);
    assert_eq!((m["codec"].as_str(), m["frames"].as_u64(), m["width"].as_u64()), (Some("vp9"), Some(120), Some(640)));
    assert!((m["duration_s"].as_f64().unwrap() - 4.0).abs() < 0.05, "{}", m["duration_s"]);
}

#[test]
fn opus_vorbis_and_aac_tracks_decode_to_the_tone_they_hold() {
    // A 2 s, 440 Hz sine at amplitude 1/8 (FFmpeg's `sine` source): -21.1 dBFS RMS.
    for name in ["av1_opus.webm", "vp8_vorbis.webm", "hevc_open_gop.mp4"] {
        let m = json(&["audio", s(&fixture(name)), "--json"]);
        let a = &m["audio"];
        assert!((a["duration_s"].as_f64().unwrap() - 2.0).abs() < 0.03, "{name}: {}", a["duration_s"]);
        assert!((a["rms_db"].as_f64().unwrap() + 21.1).abs() < 0.6, "{name}: {}", a["rms_db"]);
        assert_eq!(a["silences"].as_array().map(|v| v.len()), Some(0), "{name}");
    }
}

#[test]
fn every_command_works_on_webm() {
    let dir = tmp("codecs", "commands");
    let src = fixture("av1_opus.webm");
    let an = dir.join("an");
    let m = json(&["analyze", s(&src), "--out", s(&an), "--json"]);
    assert_eq!((m["video"]["width"].as_u64(), m["video"]["height"].as_u64(), m["audio"]["codec"].as_str()), (Some(192), Some(108), Some("opus")), "{m}");
    let first = m["read_first"].as_array().and_then(|v| v.first()).and_then(|f| f.as_str()).expect("read_first");
    assert!(an.join(first).exists(), "{first}");
    let q = json(&["qa", s(&fixture("mediarecorder_vp9_opus.webm")), "--json"]);
    assert_eq!(q["status"], "PASS", "{q}");
    let sheet = dir.join("s.png");
    json(&["sheet", s(&src), "--out", s(&sheet), "--json"]);
    assert!(sheet.exists());
    let ins = json(&["inspect", s(&fixture("vp8_vorbis.webm")), "--at", "1.0", "--out", s(&dir.join("ins")), "--json"]);
    assert!(ins["images"].as_array().is_some_and(|v| !v.is_empty()), "{ins}");
    // WebM -> MP4: the Opus track is longer than the converted picture, so it is cut and written
    // as lossless FLAC; so is Vorbis (which MP4 cannot carry).
    let out = dir.join("av1.mp4");
    let c = json(&["convert", s(&src), "--out", s(&out), "--json"]);
    assert_eq!((c["codec"].as_str(), c["audio_mode"].as_str(), c["audio"]["codec"].as_str()), (Some("h264"), Some("flac"), Some("flac")), "{c}");
    let out = dir.join("vp8.mp4");
    let c = json(&["convert", s(&fixture("vp8_vorbis.webm")), "--out", s(&out), "--width", "96", "--json"]);
    assert_eq!((c["audio_mode"].as_str(), c["width"].as_u64(), c["frames"].as_u64()), (Some("flac"), Some(96), Some(48)), "{c}");
    let a = json(&["audio", s(&out), "--json"]);
    assert!((a["audio"]["duration_s"].as_f64().unwrap() - 2.0).abs() < 0.03, "{a}");
    let gif = dir.join("x.gif");
    json(&["convert", s(&fixture("hevc_open_gop.mp4")), "--out", s(&gif), "--json"]);
    assert!(std::fs::read(&gif).unwrap().starts_with(b"GIF89a"));
    // trim copies WebM packets into an MP4 (vp09 + Opus); the result decodes to the same
    // pictures as the source frames it holds.
    let cut = dir.join("cut.mp4");
    let t = json(&["trim", s(&fixture("mediarecorder_vp9_opus.webm")), "--start", "1.0", "--end", "2.5", "--out", s(&cut), "--json"]);
    assert_eq!((t["codec"].as_str(), t["audio"]["codec"].as_str(), t["reencoded"].as_bool()), (Some("vp9"), Some("flac"), Some(false)), "{t}");
    let (_, whole) = decode_all(&fixture("mediarecorder_vp9_opus.webm"));
    let (_, part) = decode_all(&cut);
    assert!((40..=50).contains(&part.len()), "{} frames", part.len());
    let first = whole.iter().position(|f| f.2 == part[0].2).expect("first trimmed frame is a source frame");
    for (k, f) in part.iter().enumerate() {
        assert_eq!(f.2, whole[first + k].2, "frame {k}");
    }
    // trim of a Vorbis WebM: video copied, audio decoded and written as FLAC.
    let t = json(&["trim", s(&fixture("vp8_vorbis.webm")), "--start", "0.5", "--out", s(&dir.join("v.mp4")), "--json"]);
    assert_eq!((t["codec"].as_str(), t["audio_mode"].as_str()), (Some("vp8"), Some("flac")), "{t}");
}

// ---- a Matroska writer for the files real recorders make ----

fn id_bytes(id: u32) -> Vec<u8> {
    id.to_be_bytes().iter().copied().skip_while(|b| *b == 0).collect()
}

fn el(id: u32, body: &[u8]) -> Vec<u8> {
    let mut v = id_bytes(id);
    v.push(0x01);
    v.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
    v.extend_from_slice(body);
    v
}

fn el_unknown(id: u32) -> Vec<u8> {
    let mut v = id_bytes(id);
    v.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    v
}

fn uint(id: u32, v: u64) -> Vec<u8> {
    el(id, &v.to_be_bytes())
}

/// Rewrite a WebM the way live recorders do: unknown-size segment and clusters, no cues, no
/// duration; video as SimpleBlocks or BlockGroups, audio laced three packets to a block
/// (Xiph, EBML or fixed lacing in turn).
fn recorder_style(src: &Path, dst: &Path, video_codec: &str) {
    let m = Mp4::open(src).unwrap();
    let vt = m.tracks.iter().find(|t| t.kind == Kind::Video).unwrap();
    let at = m.tracks.iter().find(|t| t.kind == Kind::Audio).unwrap();
    let d = &at.entry().config; // dOps
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, d[1]]);
    head.extend_from_slice(&u16::from_be_bytes([d[2], d[3]]).to_le_bytes());
    head.extend_from_slice(&u32::from_be_bytes([d[4], d[5], d[6], d[7]]).to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]);
    let mut vtrack = [
        uint(0xD7, 1),
        uint(0x83, 1),
        el(0x86, video_codec.as_bytes()),
        el(0xE0, &[uint(0xB0, vt.entry().width as u64), uint(0xBA, vt.entry().height as u64)].concat()),
    ]
    .concat();
    if !vt.entry().config.is_empty() {
        vtrack.extend(el(0x63A2, &vt.entry().config));
    }
    // Keep the source's packet duration and decoder delay (MediaRecorder: 60 ms, none).
    let mut durs: Vec<u32> = at.samples.iter().map(|s| s.duration).collect();
    durs.sort();
    let packet_ns = durs[durs.len() / 2] as u64 * 1_000_000_000 / at.timescale as u64;
    let mut atrack = [
        uint(0xD7, 2),
        uint(0x83, 2),
        el(0x86, b"A_OPUS"),
        el(0x63A2, &head),
        uint(0x23E383, packet_ns),
        el(0xE1, &[el(0xB5, &48000f64.to_be_bytes()), uint(0x9F, d[1] as u64)].concat()),
    ]
    .concat();
    if let Some(e) = at.edits.iter().find(|e| e.media_time >= 0) {
        let delay = e.media_time - at.samples[0].cts;
        atrack.extend(uint(0x56AA, delay as u64 * 1_000_000_000 / at.timescale as u64));
    }
    let mut f = el(0x1A45DFA3, &el(0x4282, b"webm"));
    f.extend(el_unknown(0x18538067));
    f.extend(el(0x1549A966, &uint(0x2AD7B1, 1_000_000)));
    f.extend(el(0x1654AE6B, &[el(0xAE, &vtrack), el(0xAE, &atrack)].concat()));
    let ms = |t: &retina::media::mp4::Track, s: &retina::media::mp4::Sample| (s.cts as f64 * 1000.0 / t.timescale as f64).round() as i64;
    let vend = vt.samples.iter().map(|s| ms(vt, s)).max().unwrap() + 1;
    let mut lace_kind = 0;
    let mut ai = 0usize;
    for cl in (0..=vend).step_by(500) {
        f.extend(el_unknown(0x1F43B675));
        f.extend(uint(0xE7, cl as u64));
        for (i, s) in vt.samples.iter().enumerate().filter(|(_, s)| (cl..cl + 500).contains(&ms(vt, s))) {
            let data = m.read_sample(s).unwrap();
            let rel = (ms(vt, s) - cl) as i16;
            let mut b = vec![0x81];
            b.extend_from_slice(&rel.to_be_bytes());
            if i % 3 == 2 {
                // A BlockGroup; non-key frames name a reference.
                b.push(0);
                b.extend_from_slice(&data);
                let mut g = el(0xA1, &b);
                if !s.sync {
                    g.extend(el(0xFB, &[0xFF]));
                }
                f.extend(el(0xA0, &g));
            } else {
                b.push(if s.sync { 0x80 } else { 0 });
                b.extend_from_slice(&data);
                f.extend(el(0xA3, &b));
            }
        }
        // Audio of this cluster, three packets per block.
        while ai < at.samples.len() && ms(at, &at.samples[ai]) < cl + 500 {
            let n = 3.min(at.samples.len() - ai);
            let pk: Vec<Vec<u8>> = (ai..ai + n).map(|k| m.read_sample(&at.samples[k]).unwrap()).collect();
            let rel = (ms(at, &at.samples[ai]) - cl).max(0) as i16;
            let mut b = vec![0x82];
            b.extend_from_slice(&rel.to_be_bytes());
            let equal = pk.iter().all(|p| p.len() == pk[0].len());
            // 0: no lacing, 1: Xiph, 2: fixed (equal sizes only), 3: EBML.
            let kind = match (n, lace_kind % 3) {
                (1, _) => 0,
                (_, 0) => 1,
                (_, 1) => 3,
                _ if equal => 2,
                _ => 1,
            };
            lace_kind += 1;
            match kind {
                0 => b.push(0x80),
                1 => {
                    b.push(0x80 | 0x02);
                    b.push(n as u8 - 1);
                    for p in &pk[..n - 1] {
                        let mut l = p.len();
                        while l >= 255 {
                            b.push(255);
                            l -= 255;
                        }
                        b.push(l as u8);
                    }
                }
                2 => {
                    b.push(0x80 | 0x04);
                    b.push(n as u8 - 1);
                }
                _ => {
                    b.push(0x80 | 0x06);
                    b.push(n as u8 - 1);
                    // First size as a 2-byte vint, then signed differences (bias 8191).
                    let l0 = pk[0].len() as u16;
                    b.extend_from_slice(&(0x4000 | l0).to_be_bytes());
                    for k in 1..n - 1 {
                        let diff = pk[k].len() as i64 - pk[k - 1].len() as i64 + 8191;
                        b.extend_from_slice(&(0x4000 | diff as u16).to_be_bytes());
                    }
                }
            }
            for p in &pk {
                b.extend_from_slice(p);
            }
            f.extend(el(0xA3, &b));
            ai += n;
        }
    }
    std::fs::write(dst, f).unwrap();
}

#[test]
fn recorder_style_webm_with_unknown_sizes_lacing_and_block_groups_reads_like_the_original() {
    let dir = tmp("codecs", "recorder");
    for (name, codec) in [("av1_opus.webm", "V_AV1"), ("mediarecorder_vp9_opus.webm", "V_VP9")] {
        let src = fixture(name);
        let dst = dir.join(name);
        recorder_style(&src, &dst, codec);
        let (_, a) = decode_all(&src);
        let (_, b) = decode_all(&dst);
        assert_eq!(sha(&a), sha(&b), "{name}: pictures");
        let pa = retina::media::audio::decode_file(&src).unwrap().unwrap();
        let pb = retina::media::audio::decode_file(&dst).unwrap().unwrap();
        // The rewrite has no DiscardPadding: it may keep up to one packet more at the end.
        let n = pa.samples.len().min(pb.samples.len());
        assert!(
            pb.samples.len() >= pa.samples.len() && pb.samples.len() - pa.samples.len() <= 960 * pa.channels,
            "{name}: audio length {} vs {}",
            pb.samples.len(),
            pa.samples.len()
        );
        assert!(pa.samples[..n] == pb.samples[..n], "{name}: audio samples differ");
    }
}

// ---- damaged files ----

#[test]
fn truncated_webm_hevc_and_av1_files_fail_qa_cleanly_and_still_open() {
    let dir = tmp("codecs", "truncated");
    for name in ["av1_opus.webm", "mediarecorder_vp9_opus.webm", "vp8_vorbis.webm", "hevc_open_gop.mp4"] {
        let b = std::fs::read(fixture(name)).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, &b[..b.len() * 6 / 10]).unwrap();
        let (code, q) = json_any(&["qa", s(&p), "--json"]);
        if name.ends_with(".mp4") {
            // A progressive MP4 has its index at the front: the missing frames are known.
            assert_eq!((code, q["status"].as_str()), (Some(3), Some("FAIL")), "{name}: {q}");
            assert!(q["issues"].as_array().unwrap().iter().any(|i| i["kind"] == "decode_error"), "{name}: {q}");
        } else {
            // Matroska ends where the data ends: what is there is checked.
            assert!(matches!(code, Some(0) | Some(3)), "{name}: {code:?} {q}");
            let i = json(&["info", s(&p), "--json"]);
            assert!(i["frames"].as_u64().unwrap() > 0, "{name}");
        }
    }
}

#[test]
fn corrupt_frames_never_crash_any_decoder() {
    let dir = tmp("codecs", "corrupt");
    for (name, ..) in EXACT.iter().chain([("hevc10_rot90.mov", "", 0, ""), ("vp9_444_10bit.webm", "", 0, "")].iter()) {
        let m = Mp4::open(&fixture(name)).unwrap();
        let vt = m.video().unwrap();
        let mut b = std::fs::read(fixture(name)).unwrap();
        // Overwrite bytes inside every third video frame (not its first bytes: those are
        // headers the demuxer reads).
        let mut x = 0x9E37_79B9u32;
        for smp in vt.samples.iter().skip(1).step_by(3) {
            for k in 0..(smp.size as usize / 4).min(64) {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let at = smp.offset as usize + 8 + (x as usize % (smp.size as usize).saturating_sub(8).max(1));
                if at < b.len() && k % 2 == 0 {
                    b[at] = x as u8;
                }
            }
        }
        let p = dir.join(name);
        std::fs::write(&p, &b).unwrap();
        for cmd in ["qa", "sheet"] {
            let mut args = vec![cmd, s(&p), "--json"];
            let out = dir.join(format!("{name}.png"));
            if cmd == "sheet" {
                args.extend(["--out", s(&out)]);
            }
            let o = run(&args);
            assert!(matches!(o.status.code(), Some(0) | Some(1) | Some(3)), "{name} {cmd}: {:?} {}", o.status, String::from_utf8_lossy(&o.stderr));
            serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap_or_else(|e| panic!("{name} {cmd}: not JSON ({e})"));
        }
    }
}

#[test]
fn junk_after_an_ebml_header_and_unknown_codecs_are_clean_errors() {
    let dir = tmp("codecs", "junk");
    let p = dir.join("junk.webm");
    let mut b = el(0x1A45DFA3, &el(0x4282, b"webm"));
    b.extend((0..4000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8));
    std::fs::write(&p, &b).unwrap();
    for cmd in ["info", "qa", "audio"] {
        let (code, e) = json_any(&[cmd, s(&p), "--json"]);
        assert_eq!(code, Some(1), "{cmd}: {e}");
        assert!(e["error"].as_str().is_some_and(|m| m.contains("truncated") || m.contains("damaged") || m.contains("no video")), "{cmd}: {e}");
    }
    // A Theora track: named, as for any codec this build cannot decode.
    let mut f = el(0x1A45DFA3, &el(0x4282, b"matroska"));
    let track = [uint(0xD7, 1), uint(0x83, 1), el(0x86, b"V_THEORA"), el(0xE0, &[uint(0xB0, 64), uint(0xBA, 64)].concat())].concat();
    let body = [
        el(0x1549A966, &uint(0x2AD7B1, 1_000_000)),
        el(0x1654AE6B, &el(0xAE, &track)),
        el(0x1F43B675, &[uint(0xE7, 0), el(0xA3, &[0x81, 0, 0, 0x80, 1, 2, 3])].concat()),
    ]
    .concat();
    f.extend(el(0x18538067, &body));
    let p = dir.join("theora.mkv");
    std::fs::write(&p, &f).unwrap();
    let (code, e) = json_any(&["info", s(&p), "--json"]);
    assert_eq!(code, Some(1));
    assert_eq!((e["unsupported"]["kind"].as_str(), e["unsupported"]["detected"].as_str()), (Some("video"), Some("theora")), "{e}");
}

#[test]
fn reordered_mkv_ends_on_display_duration() {
    let dir = tmp("codecs", "mkv");
    let path = dir.join("end.mkv");
    let track = [uint(0xD7, 1), uint(0x83, 1), el(0x86, b"V_VP9"), uint(0x23E383, 40_000_000), el(0xE0, &[uint(0xB0, 64), uint(0xBA, 48)].concat())].concat();
    let mut f = el(0x1A45DFA3, &el(0x4282, b"matroska"));
    f.extend(el_unknown(0x18538067));
    f.extend(el(0x1654AE6B, &el(0xAE, &track)));
    f.extend(el_unknown(0x1F43B675));
    f.extend(uint(0xE7, 0));
    for t in [0u16, 1080, 40] {
        let [hi, lo] = t.to_be_bytes();
        f.extend(el(0xA3, &[0x81, hi, lo, 0x80, 0]));
    }
    std::fs::write(&path, f).unwrap();
    let m = Mp4::open(&path).unwrap();
    let seg = retina::media::mp4::segments(m.video().unwrap(), m.movie_timescale);
    assert!((seg[0].dur - 1.12).abs() < 1e-6, "{}", seg[0].dur);
}
