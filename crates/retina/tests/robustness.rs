//! Regression tests for crafted MP4 index
//! fields, tracks whose timestamps do not start at 0, mirrored matrices, VP9/AV1 entry points,
//! rotation in `concat`, WAV outputs that would overwrite the input, streaming audio analysis
//! and the A/V offset check in `qa`. Nothing here runs an external program.

#![cfg(unix)] // symlinks and pre_exec; the memory-limit harness is Linux-only.

mod common;

use common::*;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Milliseconds as ticks of the movie clock, the unit of the edit lists the fixtures write.
fn ms(millis: u64) -> u64 {
    millis * (retina::media::mux::MOVIE_TIMESCALE as u64 / 1000)
}

fn t(name: &str) -> PathBuf {
    tmp("robustness", name)
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

// ---- process limits (a regression must fail the test, not take the machine down) ----

#[cfg(target_os = "linux")]
#[repr(C)]
struct Rlimit {
    cur: u64,
    max: u64,
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Default)]
struct Rusage {
    utime: [i64; 2],
    stime: [i64; 2],
    maxrss_kb: i64,
    rest: [i64; 13],
}

#[cfg(target_os = "linux")]
extern "C" {
    fn setrlimit(resource: i32, rlim: *const Rlimit) -> i32;
    fn wait4(pid: i32, status: *mut i32, options: i32, rusage: *mut Rusage) -> i32;
}

#[cfg(target_os = "linux")]
const RLIMIT_AS: i32 = 9;

/// Linux only: the RLIMIT_AS value, the `rusage` layout above and `/proc` are Linux's.
///
/// Run retina with at most `limit_mb` of address space; returns (exit code, stdout, peak RSS
/// in MB). The peak is the child's own: `VmHWM` of its process image, read until it exits.
/// The `wait4` figure is not used for it, because Linux adds to it the memory the test
/// process held when the child was forked, which depends on the tests running alongside.
#[cfg(target_os = "linux")]
fn run_limited(args: &[&str], limit_mb: u64) -> (Option<i32>, String, f64) {
    let mut cmd = Command::new(BIN);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::null());
    let lim = Rlimit { cur: limit_mb << 20, max: limit_mb << 20 };
    // SAFETY: setrlimit is async-signal-safe; `lim` lives until the call returns.
    unsafe {
        cmd.pre_exec(move || {
            if setrlimit(RLIMIT_AS, &lim) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // Reaped below with wait4. `spawn` returns once the child has started retina, so its
    // `/proc` entry describes retina's own memory from then on.
    #[allow(clippy::zombie_processes)]
    let mut child = cmd.spawn().expect("spawn retina");
    let pid = child.id() as i32;
    let mut so = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut so, &mut s).ok();
        s
    });
    let hwm_kb = || -> f64 {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        status.lines().find_map(|l| l.strip_prefix("VmHWM:")).and_then(|v| v.split_whitespace().next()?.parse().ok()).unwrap_or(0.0)
    };
    const WNOHANG: i32 = 1;
    let (mut status, mut peak_kb) = (0i32, 0f64);
    let mut ru = Rusage::default();
    loop {
        peak_kb = peak_kb.max(hwm_kb());
        // SAFETY: the pid is our child; `status` and `ru` are valid for writes.
        let r = unsafe { wait4(pid, &mut status, WNOHANG, &mut ru) };
        if r == pid {
            break;
        }
        assert_eq!(r, 0, "wait4");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let out = reader.join().unwrap();
    let code = if status & 0x7f == 0 { Some((status >> 8) & 0xff) } else { None };
    (code, out, peak_kb / 1024.0)
}

// ---- allocations from MP4 size and count fields ----

fn be32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_be_bytes());
}

fn find(b: &[u8], typ: &[u8; 4]) -> usize {
    b.windows(4).position(|w| w == typ).unwrap_or_else(|| panic!("no {}", String::from_utf8_lossy(typ))) - 4
}

fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [&((body.len() + 8) as u32).to_be_bytes()[..], typ, body].concat()
}

/// A small valid MP4 (H.264 + Opus, 1 s) to damage.
fn base_mp4() -> &'static (PathBuf, Vec<u8>) {
    static B: OnceLock<(PathBuf, Vec<u8>)> = OnceLock::new();
    B.get_or_init(|| {
        let p = t("base").join("base.mp4");
        encode_av(&p, 96, 64, 10, 10, bar, Some(&sound(1.0, |t| sine(t, 440.0, 0.3))));
        let b = std::fs::read(&p).unwrap();
        (p, b)
    })
}

#[test]
#[cfg(target_os = "linux")]
fn crafted_mp4_size_and_count_fields_are_clean_errors_not_aborts() {
    let dir = t("crafted");
    let base = &base_mp4().1;
    let stsz = find(base, b"stsz") + 8; // version/flags, sample_size, count, entries
    let moov = find(base, b"moov");
    let mut cases: Vec<(&str, Vec<u8>)> = vec![];
    let mut b = base.clone();
    be32(&mut b, stsz + 4, 1);
    be32(&mut b, stsz + 8, 0xFFFF_FFFF);
    cases.push(("stsz_fixed_huge", b));
    let mut b = base.clone();
    be32(&mut b, stsz + 4, 0);
    be32(&mut b, stsz + 8, 0xFFFF_FFFF);
    cases.push(("stsz_reserve_huge", b));
    let mut b = base.clone();
    be32(&mut b, moov, 1);
    b[moov + 8..moov + 16].copy_from_slice(&8u64.to_be_bytes());
    cases.push(("moov_largesize_8", b));
    let mut b = base.clone();
    be32(&mut b, moov, 0xFFFF_FFF0);
    cases.push(("moov_past_eof", b));
    // Fragmented: a trex in the moov, then a moof whose trun has no per-sample fields and
    // 2^32 - 1 samples.
    let moov_len = u32::from_be_bytes(base[moov..moov + 4].try_into().unwrap()) as usize;
    let mut body = base[moov + 8..moov + moov_len].to_vec();
    body.extend(bx(b"mvex", &bx(b"trex", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
    let traf = [bx(b"tfhd", &[0, 0, 0, 0, 0, 0, 0, 1]), bx(b"trun", &[0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF])].concat();
    let frag = [&base[..moov], &bx(b"moov", &body), &bx(b"moof", &bx(b"traf", &traf)), &base[moov + moov_len..]].concat();
    cases.push(("trun_huge", frag));
    let mut b = base.clone();
    be32(&mut b, stsz + 12, 0x8000_0000); // the first video sample: 2 GiB
    cases.push(("sample_2gib", b));
    for (name, bytes) in cases {
        let p = dir.join(format!("{name}.mp4"));
        std::fs::write(&p, &bytes).unwrap();
        for cmd in ["info", "qa"] {
            let (code, out, rss) = run_limited(&[cmd, s(&p), "--json"], 4096);
            let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{name} {cmd}: not JSON ({e}): {out:?}"));
            assert_eq!(code, Some(1), "{name} {cmd}: exit {code:?}, {v}");
            assert!(v["error"].as_str().is_some_and(|m| !m.is_empty()), "{name} {cmd}: {v}");
            assert!(rss < 200.0, "{name} {cmd}: {rss:.0} MB peak");
        }
    }
}

#[test]
#[cfg(target_os = "linux")]
fn stts_runs_longer_than_the_track_do_not_spin() {
    let base = &base_mp4().1;
    let stts = find(base, b"stts") + 8; // version/flags, entry count, (count, delta)...
    let mut b = base.clone();
    for k in 0..u32::from_be_bytes(b[stts + 4..stts + 8].try_into().unwrap()) as usize {
        be32(&mut b, stts + 8 + 8 * k, 0xFFFF_FFFF);
    }
    let p = t("stts").join("stts.mp4");
    std::fs::write(&p, &b).unwrap();
    let t0 = std::time::Instant::now();
    let (code, out, _) = run_limited(&["info", s(&p), "--json"], 4096);
    assert!(t0.elapsed().as_secs_f64() < 3.0, "info took {:?}", t0.elapsed());
    assert!(matches!(code, Some(0) | Some(1)), "{code:?} {out}");
}

#[test]
#[cfg(target_os = "linux")]
fn a_moov_larger_than_the_index_limit_is_refused_before_it_is_read() {
    // A sparse 300 MiB file whose `moov` claims all of it: the size fits the file, so only the
    // index limit stops a 300 MB allocation.
    let p = t("moov_cap").join("big_moov.mp4");
    let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isom");
    let len: u64 = 300 << 20;
    let mut head = ftyp.clone();
    head.extend_from_slice(&(len as u32).to_be_bytes());
    head.extend_from_slice(b"moov");
    std::fs::write(&p, &head).unwrap();
    std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_len(ftyp.len() as u64 + len).unwrap();
    let (code, out, rss) = run_limited(&["info", s(&p), "--json"], 4096);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("not JSON ({e}): {out:?}"));
    assert_eq!(code, Some(1), "{v}");
    assert!(v["error"].as_str().is_some_and(|m| m.contains("MiB limit")), "{v}");
    assert!(rss < 100.0, "{rss:.0} MB peak");
}

#[test]
#[cfg(target_os = "linux")]
fn fragment_timestamps_near_i64_max_do_not_overflow() {
    // tfdt (version 1) just below i64::MAX, a default duration of 2^32 - 1 and composition
    // offsets: every addition would overflow (a panic in a debug build, a wrapped time in a
    // release build) without saturating arithmetic.
    let base = &base_mp4().1;
    let moov = find(base, b"moov");
    let moov_len = u32::from_be_bytes(base[moov..moov + 4].try_into().unwrap()) as usize;
    let mut body = base[moov + 8..moov + moov_len].to_vec();
    body.extend(bx(b"mvex", &bx(b"trex", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
    let tfhd = bx(b"tfhd", &[0, 0, 0, 0x08, 0, 0, 0, 1, 0xFF, 0xFF, 0xFF, 0xFF]); // default-sample-duration
    let mut tfdt = vec![1, 0, 0, 0];
    tfdt.extend_from_slice(&(i64::MAX - 10).to_be_bytes());
    let tfdt = bx(b"tfdt", &tfdt);
    // trun version 1, flags 0x800 (composition offsets), 3 samples, offsets +i32::MAX.
    let mut trun = vec![1, 0, 0x08, 0, 0, 0, 0, 3];
    for _ in 0..3 {
        trun.extend_from_slice(&i32::MAX.to_be_bytes());
    }
    let traf = [tfhd, tfdt, bx(b"trun", &trun)].concat();
    let frag = [&base[..moov], &bx(b"moov", &body), &bx(b"moof", &bx(b"traf", &traf)), &base[moov + moov_len..]].concat();
    let p = t("frag_ts").join("frag_ts.mp4");
    std::fs::write(&p, &frag).unwrap();
    for cmd in ["info", "qa"] {
        let t0 = std::time::Instant::now();
        let (code, out, _) = run_limited(&[cmd, s(&p), "--json"], 4096);
        assert!(t0.elapsed().as_secs_f64() < 5.0, "{cmd} took {:?}", t0.elapsed());
        let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{cmd}: not JSON ({e}): {out:?}"));
        assert!(matches!(code, Some(0) | Some(1) | Some(3)), "{cmd}: exit {code:?} {v}");
    }
}

// ---- tracks whose timestamps do not start at 0 ----

fn spans(a: &serde_json::Value) -> Vec<(f64, f64)> {
    a["active_segments"].as_array().unwrap().iter().map(|x| (x[0].as_f64().unwrap(), x[1].as_f64().unwrap())).collect()
}

/// The 0.5-1.5 s tone of the offset fixtures, measured from the first frame.
fn assert_tone(a: &serde_json::Value, from: f64, to: f64, what: &str) {
    let sp = spans(a);
    assert_eq!(sp.len(), 1, "{what}: {a}");
    assert!((sp[0].0 - from).abs() < 0.03 && (sp[0].1 - to).abs() < 0.05, "{what}: tone at {sp:?}, wanted {from}..{to}");
}

#[test]
fn webm_whose_timestamps_start_late_keeps_every_frame_and_the_sound_in_sync() {
    for (name, start) in [("vp9_opus_ts0.1.webm", 0.107), ("vp9_opus_ts5.webm", 5.007)] {
        let dir = t(&format!("late_webm_{name}"));
        let src = fixture(name);
        let truth = frames_luma(&src);
        assert_eq!(truth.len(), 60, "{name}");
        let v = retina::video::probe(&src).unwrap();
        assert!((v.pts[0] - start).abs() < 0.002, "{name}: first frame at {}", v.pts[0]);

        // info and qa: times from the first frame, audio and video the same length.
        let i = json(&["info", s(&src), "--json"]);
        assert_eq!((i["frames"].as_u64(), i["duration_s"].as_f64()), (Some(60), Some(2.0)), "{name}: {i}");
        assert!((i["audio"]["duration_s"].as_f64().unwrap() - 2.0).abs() < 0.05, "{name}: {}", i["audio"]);
        assert!(i["audio"]["offset_s"].as_f64().unwrap().abs() < 0.02, "{name}: {}", i["audio"]);
        assert_tone(&i["audio"], 0.5, 1.5, &format!("{name} info"));
        let q = json(&["qa", s(&src), "--json"]);
        assert_eq!(q["status"], "PASS", "{name}: {q}");

        // mux: every frame, unchanged.
        let mx = dir.join("mx.mp4");
        let m = json(&["mux", s(&src), "--strip-audio", "-o", s(&mx), "--json"]);
        assert_eq!(m["frames"].as_u64(), Some(60), "{name}: {m}");
        assert!(frames_luma(&mx) == truth, "{name}: mux changed the pictures");

        // convert and burn: the sound stays where it was against the pictures.
        for (cmd, extra) in [("convert", vec![]), ("burn", vec!["--watermark", "hi"])] {
            let out = dir.join(format!("{cmd}.mp4"));
            let mut args = vec![cmd, s(&src), "-o", s(&out), "--json"];
            args.extend(extra);
            let c = json(&args);
            assert_eq!((c["frames"].as_u64(), c["audio_mode"].as_str()), (Some(60), Some("copied")), "{name} {cmd}: {c}");
            let a = json(&["audio", s(&out), "--json"]);
            assert_tone(&a["audio"], 0.5, 1.5, &format!("{name} {cmd}"));
            let q = json(&["qa", s(&out), "--json"]);
            assert_eq!(q["status"], "PASS", "{name} {cmd}: {q}");
        }
    }
}

/// 2 s of picture shown from 1.0 s (an empty edit delays the video), audio from 0: silent
/// until 1.5 s, then a tone to 3 s. Against the first frame the tone starts at 0.5 s.
fn late_video() -> &'static PathBuf {
    static P: OnceLock<PathBuf> = OnceLock::new();
    P.get_or_init(|| {
        let p = t("late_video_src").join("late_video.mp4");
        let mut enc =
            retina::media::encode::H264Writer::new(96, 64, 10.0, &retina::media::encode::EncodeOpts { qp: 20, keyint: 10, screen: false, bt709: false })
                .unwrap();
        let mut img = retina::util::Rgb::new(96, 64);
        for f in 0..20 {
            bar(f, &mut img);
            enc.push_rgb(&img).unwrap();
        }
        let mut v = enc.into_track().unwrap();
        v.edits = vec![(ms(1000), -1), (ms(2000), 0)];
        let a = retina::media::audio::opus_track(&sound(3.0, |t| if t >= 1.5 { sine(t, 440.0, 0.3) } else { 0.0 }), 64_000).unwrap();
        retina::media::mux::write(&p, &[v, a], &[]).unwrap();
        p
    })
}

#[test]
fn mp4_with_a_delayed_video_track_keeps_the_sound_in_sync() {
    let src = late_video();
    let dir = t("late_video");
    let i = json(&["info", s(src), "--json"]);
    assert_eq!((i["frames"].as_u64(), i["duration_s"].as_f64()), (Some(20), Some(2.0)), "{i}");
    assert!((i["audio"]["offset_s"].as_f64().unwrap() + 1.0).abs() < 0.01, "{}", i["audio"]);
    assert_tone(&i["audio"], 0.5, 2.0, "info");
    // The source's audio starts a second before its first frame: qa says so.
    let q = json(&["qa", s(src), "--json"]);
    assert!(q["issues"].as_array().unwrap().iter().any(|x| x["kind"] == "audio_offset"), "{q}");
    for (cmd, extra) in [("convert", vec![]), ("burn", vec!["--watermark", "hi"]), ("trim", vec!["--start", "0", "--end", "2"])] {
        let out = dir.join(format!("{cmd}.mp4"));
        let mut args = vec![cmd, s(src), "-o", s(&out), "--json"];
        args.extend(extra);
        let c = json(&args);
        assert_eq!(c["frames"].as_u64(), Some(20), "{cmd}: {c}");
        let a = json(&["audio", s(&out), "--json"]);
        assert_tone(&a["audio"], 0.5, 2.0, cmd);
        let q = json(&["qa", s(&out), "--json"]);
        assert!(q["issues"].as_array().unwrap().iter().all(|x| x["kind"] != "audio_offset" && x["kind"] != "duration_mismatch"), "{cmd}: {q}");
    }
}

// ---- qa sees an audio track that starts late ----

#[test]
fn qa_reports_audio_that_starts_after_the_first_frame() {
    let dir = t("offset");
    for (delay_ms, expect) in [(0u64, false), (30, false), (500, true)] {
        let p = dir.join(format!("d{delay_ms}.mp4"));
        let mut enc =
            retina::media::encode::H264Writer::new(96, 64, 10.0, &retina::media::encode::EncodeOpts { qp: 20, keyint: 10, screen: false, bt709: false })
                .unwrap();
        let mut img = retina::util::Rgb::new(96, 64);
        for f in 0..20 {
            bar(f, &mut img);
            enc.push_rgb(&img).unwrap();
        }
        let v = enc.into_track().unwrap();
        let mut a = retina::media::audio::opus_track(&sound(2.0 - delay_ms as f64 / 1000.0, |t| sine(t, 440.0, 0.3)), 64_000).unwrap();
        if delay_ms > 0 {
            a.edits.insert(0, (ms(delay_ms), -1));
        }
        retina::media::mux::write(&p, &[v, a], &[]).unwrap();
        let q = json(&["qa", s(&p), "--json"]);
        let hit = q["issues"].as_array().unwrap().iter().find(|x| x["kind"] == "audio_offset");
        assert_eq!(hit.is_some(), expect, "{delay_ms} ms: {q}");
        if let Some(h) = hit {
            assert_eq!((h["severity"].as_str(), h["end_s"].as_f64()), (Some("warn"), Some(0.5)), "{q}");
            assert_eq!(q["audio"]["offset_s"].as_f64(), Some(0.5), "{q}");
        }
    }
}

// ---- mirrored matrices, rotation in concat ----

const RED: [u8; 3] = [230, 30, 30];
const BLUE: [u8; 3] = [30, 30, 230];

/// A 320x180 coded picture (red block top left, blue bottom right), 1 s at 10 fps, with the
/// video track matrix set to `m` (a, b, c, d in 16.16) when given.
fn oriented(path: &Path, m: Option<[i32; 4]>) {
    let (w, h) = (320usize, 180usize);
    let mut enc =
        retina::media::encode::H264Writer::new(w, h, 10.0, &retina::media::encode::EncodeOpts { qp: 18, keyint: 10, screen: false, bt709: false }).unwrap();
    let mut img = retina::util::Rgb::new(w, h);
    for _ in 0..10 {
        fill(&mut img, 0, 0, w, h, [90, 90, 90]);
        fill(&mut img, 0, 0, 60, 40, RED);
        fill(&mut img, w - 40, h - 30, 40, 30, BLUE);
        enc.push_rgb(&img).unwrap();
    }
    enc.finish(path, vec![], &[]).unwrap();
    if let Some([a, b, c, d]) = m {
        let mut f = std::fs::read(path).unwrap();
        let tkhd = find(&f, b"tkhd") + 8;
        assert_eq!(f[tkhd], 1, "Retina writes version 1 tkhd");
        let mx = tkhd + 4 + 8 + 8 + 4 + 4 + 8 + 8 + 2 + 2 + 2 + 2;
        for (k, v) in [(0, a), (1, b), (3, c), (4, d)] {
            be32(&mut f, mx + 4 * k, v as u32);
        }
        std::fs::write(path, f).unwrap();
    }
}

fn bbox(img: &retina::util::Rgb, c: [u8; 3]) -> (usize, usize, usize, usize) {
    let mut b = (usize::MAX, usize::MAX, 0, 0);
    for y in 0..img.h {
        for x in 0..img.w {
            let p = &img.data[(y * img.w + x) * 3..];
            if (0..3).all(|k| (p[k] as i32 - c[k] as i32).abs() < 60) {
                b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
            }
        }
    }
    assert!(b.0 != usize::MAX, "colour {c:?} not found");
    b
}

fn corner(img: &retina::util::Rgb, c: [u8; 3]) -> &'static str {
    let b = bbox(img, c);
    let (cx, cy) = ((b.0 + b.2) / 2, (b.1 + b.3) / 2);
    match (cx < img.w / 2, cy < img.h / 2) {
        (true, true) => "tl",
        (false, true) => "tr",
        (true, false) => "bl",
        (false, false) => "br",
    }
}

#[test]
fn mirrored_matrices_are_flipped_left_to_right_not_turned_upside_down() {
    let dir = t("mirror");
    let one = 0x10000;
    // The matrices FFmpeg writes for -display_hflip, -display_vflip and -display_rotation 90
    // -display_hflip, and where FFmpeg's auto-transform puts the red and blue blocks.
    let cases = [
        ("hflip", [-one, 0, 0, one], 0, (320, 180), "tr", "bl"),
        ("vflip", [one, 0, 0, -one], 180, (320, 180), "bl", "tr"),
        ("rot90_hflip", [0, -one, -one, 0], 90, (180, 320), "br", "tl"),
    ];
    for (name, m, rot, (w, h), red, blue) in cases {
        let p = dir.join(format!("{name}.mp4"));
        oriented(&p, Some(m));
        // The packet copy keeps the matrix: the trimmed file shows the same picture.
        let cut = dir.join(format!("{name}_trim.mp4"));
        json(&["trim", s(&p), "--start", "0", "--end", "0.5", "-o", s(&cut), "--json"]);
        for f in [&p, &cut] {
            let i = json(&["info", s(f), "--json"]);
            assert_eq!(
                (i["rotation_deg"].as_i64(), i["mirrored"].as_bool(), i["width"].as_u64(), i["height"].as_u64()),
                (Some(rot), Some(true), Some(w), Some(h)),
                "{name}: {i}"
            );
            let src = retina::video::probe(f).unwrap();
            let img = retina::video::fetch_frames(&src, &[0]).unwrap().remove(0);
            assert_eq!((img.w as u64, img.h as u64, corner(&img, RED), corner(&img, BLUE)), (w, h, red, blue), "{name} {}", f.display());
        }
    }
}

#[test]
fn concat_refuses_clips_with_different_orientations() {
    let dir = t("concat_rot");
    let one = 0x10000;
    let plain = dir.join("plain.mp4");
    oriented(&plain, None);
    for (name, m) in [("rot270", [0, -one, one, 0]), ("hflip", [-one, 0, 0, one])] {
        let other = dir.join(format!("{name}.mp4"));
        oriented(&other, Some(m));
        for pair in [[&plain, &other], [&other, &plain]] {
            let out = dir.join("out.mp4");
            let (code, e) = json_any(&["concat", s(pair[0]), s(pair[1]), "-o", s(&out), "--json"]);
            assert_eq!(code, Some(1), "{name}: {e}");
            assert!(e["error"].as_str().unwrap().contains("retina convert"), "{name}: {e}");
            assert!(!out.exists(), "{name}: an output was written");
        }
    }
    // Same orientation: joined, and kept.
    let r = dir.join("rot270.mp4");
    let out = dir.join("both.mp4");
    let c = json(&["concat", s(&r), s(&r), "-o", s(&out), "--json"]);
    assert_eq!((c["rotation_deg"].as_i64(), c["frames"].as_u64()), (Some(270), Some(20)), "{c}");
}

// ---- VP9 and AV1 entry points come from the bitstream ----

/// Rename the video `stss` box to `free`: with no sync sample table, ISO BMFF says every
/// sample is a sync sample.
fn without_stss(src: &Path, dst: &Path) {
    let mut b = std::fs::read(src).unwrap();
    let at = find(&b, b"stss") + 4;
    b[at..at + 4].copy_from_slice(b"free");
    std::fs::write(dst, b).unwrap();
}

#[test]
fn vp9_and_av1_in_mp4_without_stss_decode_every_frame() {
    let dir = t("no_stss");
    for (name, frames) in [("vp9_opus_ts0.1.webm", 60usize), ("av1_opus.webm", 48)] {
        let mp4 = dir.join(format!("{name}.mp4"));
        json(&["mux", s(&fixture(name)), "--strip-audio", "-o", s(&mp4), "--json"]);
        let bad = dir.join(format!("{name}.nostss.mp4"));
        without_stss(&mp4, &bad);
        let m = retina::media::mp4::Mp4::open(&bad).unwrap();
        assert!(m.video().unwrap().samples.iter().all(|x| x.sync), "{name}: every sample should read as sync");
        let truth = frames_luma(&fixture(name));
        assert_eq!(truth.len(), frames, "{name}");
        // Decoding in parallel starts jobs at entry points: they must be real key frames.
        assert!(frames_luma(&bad) == truth, "{name}: frames differ");
        let q = json(&["qa", s(&bad), "--no-audio", "--json"]);
        assert_eq!((q["status"].as_str(), q["video"]["frames_decoded"].as_u64()), (Some("PASS"), Some(frames as u64)), "{name}: {q}");
        let late = frames as f64 * 0.75 / if name.starts_with("vp9") { 30.0 } else { 24.0 };
        let out = dir.join(format!("{name}_ins"));
        let i = json(&["inspect", s(&bad), "--at", &format!("{late:.3}"), "--out", s(&out), "--json"]);
        assert_eq!(i["images"].as_array().map(|a| a.len()), Some(1), "{name}: {i}");
    }
}

// ---- a WAV output never replaces the input ----

#[test]
fn wav_outputs_refuse_to_overwrite_the_input_video() {
    let dir = t("wav_victim");
    let orig = &base_mp4().1;
    let victim = dir.join("victim.mp4");
    std::fs::write(&victim, orig).unwrap();
    let link = dir.join("link.wav");
    std::os::unix::fs::symlink(&victim, &link).unwrap();
    for args in [
        vec!["audio", s(&victim), "--wav", s(&victim)],
        vec!["audio", s(&victim), "--wav", s(&link)],
        vec!["analyze", s(&victim), "--out", s(&dir.join("an")), "--extract-wav", s(&victim)],
    ] {
        let mut a = args.clone();
        a.push("--json");
        let (code, e) = json_any(&a);
        assert_eq!(code, Some(1), "{args:?}: {e}");
        assert!(e["error"].as_str().unwrap().contains("also an input"), "{args:?}: {e}");
        assert!(std::fs::read(&victim).unwrap() == *orig, "{args:?}: the input changed");
    }
    // A normal WAV: written whole, no temporary file left.
    let wav = dir.join("ok.wav");
    let a = json(&["audio", s(&victim), "--wav", s(&wav), "--json"]);
    assert!(a["audio"]["wav"]["path"].is_string(), "{a}");
    let b = std::fs::read(&wav).unwrap();
    assert_eq!((&b[..4], &b[8..12], b.len()), (&b"RIFF"[..], &b"WAVE"[..], 44 + 48_000 * 2), "{a}");
    assert!(!dir.join("ok.wav.part").exists());
}

// ---- the audio is measured while it decodes ----

/// 5 minutes of 48 kHz stereo 16-bit PCM (58 MB) under a 10-frame video.
#[cfg(target_os = "linux")]
fn long_pcm() -> &'static PathBuf {
    static P: OnceLock<PathBuf> = OnceLock::new();
    P.get_or_init(|| {
        use retina::media::mux::{audio_entry, write, OutSample, OutTrack, Src};
        let p = t("long_pcm").join("long.mov");
        let mut enc =
            retina::media::encode::H264Writer::new(64, 48, 1.0 / 60.0, &retina::media::encode::EncodeOpts { qp: 30, keyint: 10, screen: false, bt709: false })
                .unwrap();
        let mut img = retina::util::Rgb::new(64, 48);
        for f in 0..10 {
            bar(f, &mut img);
            enc.push_rgb(&img).unwrap();
        }
        let v = enc.into_track().unwrap();
        // One second of a 440 Hz tone, quiet in the last 200 ms, as one sample; 300 of them.
        let block: Vec<u8> = (0..48_000)
            .flat_map(|i| {
                let x = if i < 38_400 { (sine(i as f64 / 48_000.0, 440.0, 0.25) * 32767.0) as i16 } else { 0 };
                [x.to_le_bytes(), x.to_le_bytes()].concat()
            })
            .collect();
        let samples = (0..300).map(|_| OutSample { src: Src::Mem(block.clone()), size: block.len() as u32, duration: 48_000, cto: 0, sync: true }).collect();
        let a = OutTrack {
            kind: retina::media::mp4::Kind::Audio,
            timescale: 48_000,
            entry: audio_entry(b"sowt", 2, 48_000, 16, &[]),
            samples,
            edits: vec![],
            width: 0,
            height: 0,
            rotation: 0,
            mirror: false,
            language: *b"und",
        };
        write(&p, &[v, a], &[]).unwrap();
        p
    })
}

#[test]
#[cfg(target_os = "linux")]
fn info_and_qa_measure_long_audio_in_bounded_memory() {
    let p = long_pcm();
    // Holding the samples would take 115 MB as f32, plus 58 MB for the mono mix.
    for cmd in ["info", "qa", "audio"] {
        let (code, out, rss) = run_limited(&[cmd, s(p), "--json"], 4096);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{cmd}: {e} {out}"));
        assert!(matches!(code, Some(0) | Some(3)), "{cmd}: {code:?} {v}");
        let a = &v["audio"];
        assert_eq!((a["duration_s"].as_f64(), a["channels"].as_u64(), a["codec"].as_str()), (Some(300.0), Some(2), Some("pcm_s16le")), "{cmd}: {a}");
        // 300 one-second blocks, each ending in 200 ms of silence: none reaches 0.3 s.
        assert_eq!(a["silences"].as_array().map(|x| x.len()), Some(0), "{cmd}");
        assert!(rss < 120.0, "{cmd}: peak RSS {rss:.0} MB");
        eprintln!("{cmd}: peak RSS {rss:.1} MB");
    }
}

// ---- hostile files and flags ----

/// Run retina with `env`, killed after `secs`; returns (exit code, stdout, stderr, seconds).
/// `None` as the code: killed by a signal (an abort) or by the deadline.
fn run_timed(args: &[&str], env: &[(&str, &str)], secs: f64) -> (Option<i32>, String, String, f64) {
    use std::process::{Command, Stdio};
    let t0 = std::time::Instant::now();
    let mut child = Command::new(BIN).args(args).envs(env.iter().copied()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("spawn retina");
    let (mut so, mut se) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut so, &mut s).ok();
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut se, &mut s).ok();
        s
    });
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break Some(st);
        }
        if t0.elapsed().as_secs_f64() > secs {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let secs = t0.elapsed().as_secs_f64();
    (status.and_then(|s| s.code()), out.join().unwrap(), err.join().unwrap(), secs)
}

fn patched(src: &Path, dst: &Path, patches: &[(usize, u8)]) {
    let mut b = std::fs::read(src).unwrap();
    for &(at, v) in patches {
        b[at] = v;
    }
    std::fs::write(dst, b).unwrap();
}

#[test]
fn a_damaged_av1_stream_fails_cleanly_with_any_thread_count() {
    // 16 bytes of the AV1 fixture changed (found by a mutation fuzzer): rav1d panics inside its
    // C API (an abort with one thread) or waits on its own workers forever (frame threading).
    let p = t("av1_damaged").join("av1_damaged.webm");
    let patches = [
        (1145, 0x7f),
        (3302, 0xff),
        (3355, 0xff),
        (3988, 0x7f),
        (5490, 0x7f),
        (5533, 0x00),
        (5723, 0xff),
        (6026, 0x00),
        (7312, 0x00),
        (8685, 0xff),
        (10863, 0x80),
        (10869, 0x00),
        (16051, 0x06),
        (20636, 0xff),
        (24020, 0x00),
        (24239, 0x80),
    ];
    patched(&fixture("av1_opus.webm"), &p, &patches);
    let out = p.with_file_name("an");
    for threads in ["0", "1", "2", "8"] {
        let env: &[(&str, &str)] = if threads == "0" { &[] } else { &[("RETINA_THREADS", threads)] };
        for args in [vec!["qa", s(&p), "--json"], vec!["analyze", s(&p), "--out", s(&out), "--json"], vec!["info", s(&p), "--json"]] {
            let (code, so, se, secs) = run_timed(&args, env, 20.0);
            assert!(secs < 10.0, "{args:?} threads {threads}: {secs:.1} s");
            assert!(matches!(code, Some(0) | Some(1) | Some(3)), "{args:?} threads {threads}: exit {code:?}\n{se}");
            let v: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("{args:?} threads {threads}: not JSON ({e}): {so:?}"));
            if args[0] == "qa" {
                assert_eq!(v["status"], "FAIL", "{v}");
            }
            assert!(!se.contains("panicked"), "{args:?} threads {threads}: {se}");
        }
    }
    // The undamaged fixture still decodes every frame.
    let v = json(&["qa", s(&fixture("av1_opus.webm")), "--json"]);
    assert_eq!(v["video"]["frames_decoded"], v["video"]["frames"], "{v}");
}

#[test]
fn audio_decoder_panics_are_json_errors() {
    let dir = t("sym_panic");
    // 4 bytes of the Vorbis fixture changed: Symphonia's codebook setup asserts.
    let p = dir.join("vorbis.webm");
    patched(&fixture("vp8_vorbis.webm"), &p, &[(2851, 0xff), (9484, 0xff), (10991, 0x00), (23918, 0x80)]);
    for cmd in ["info", "qa", "audio"] {
        let (code, so, se, _) = run_timed(&[cmd, s(&p), "--json"], &[], 20.0);
        assert!(matches!(code, Some(0) | Some(1) | Some(3)), "{cmd}: exit {code:?}\n{se}");
        let v: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("{cmd}: not JSON ({e}): {so:?}"));
        let msg = v["audio"]["error"].as_str().or(v["error"].as_str()).or(v["issues"][0]["message"].as_str()).unwrap_or("");
        assert!(msg.contains("damaged"), "{cmd}: {v}");
        assert!(!se.contains("panicked"), "{cmd}: {se}");
    }
    // A WAV whose sample rate is 0: Symphonia's reader panics building its time base.
    let mut wav = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&[1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 16, 0]);
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&800u32.to_le_bytes());
    wav.extend_from_slice(&[0u8; 800]);
    let n = wav.len() as u32 - 8;
    wav[4..8].copy_from_slice(&n.to_le_bytes());
    let w = dir.join("rate0.wav");
    std::fs::write(&w, &wav).unwrap();
    let (code, so, se, _) = run_timed(&["audio", s(&w), "--json"], &[], 20.0);
    assert_eq!(code, Some(1), "{so}\n{se}");
    let v: serde_json::Value = serde_json::from_str(&so).unwrap();
    assert!(v["error"].as_str().is_some_and(|m| !m.is_empty()), "{v}");
    assert!(!se.contains("panicked"), "{se}");
}

/// An MP4 holding only a 16-bit PCM track: `frames` frames of a quiet tone in 10 samples,
/// with the given sample entry rate, timescale, channel count and edit list.
/// `edits`: (milliseconds, media time).
fn pcm_mp4(path: &Path, rate: u32, timescale: u32, channels: u16, frames: u32, edits: Vec<(u64, i64)>) {
    let edits: Vec<(u64, i64)> = edits.into_iter().map(|(d, m)| (ms(d), m)).collect();
    use retina::media::mux::{audio_entry, write, OutSample, OutTrack, Src};
    let per = frames / 10;
    let block: Vec<u8> = (0..per * channels as u32).flat_map(|i| ((i % 64) as i16 * 100).to_le_bytes()).collect();
    let samples = (0..10).map(|_| OutSample { src: Src::Mem(block.clone()), size: block.len() as u32, duration: per, cto: 0, sync: true }).collect();
    let a = OutTrack {
        kind: retina::media::mp4::Kind::Audio,
        timescale,
        entry: audio_entry(b"sowt", channels, rate, 16, &[]),
        samples,
        edits,
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    };
    write(path, &[a], &[]).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn audio_geometry_and_edit_lists_cannot_hang_or_exhaust_memory() {
    let dir = t("audio_geometry");
    let cases: Vec<(&str, u32, u32, u16, Vec<(u64, i64)>, &str)> = vec![
        // 5000 channels and a mid-track empty edit: the silence writer made no progress.
        ("channels_5000", 48_000, 48_000, 5000, vec![(1, 0), (1000, -1), (1, 50)], "channels"),
        // 1 Hz: resampling to 48 kHz allocated 960 MB.
        ("rate_1hz", 1, 1, 1, vec![], "sample rate"),
        // 2 GHz (a QuickTime timescale): the filter table took 4.3 GB.
        ("rate_2ghz", 0, 2_000_000_000, 1, vec![], "sample rate"),
        // One day of empty edit, then 200 of them: silence costs no input bytes.
        ("silent_day", 48_000, 48_000, 1, vec![(50, 0), (86_400_000, -1), (50, 2400)], "silence"),
        (
            "silent_200_days",
            48_000,
            48_000,
            1,
            [vec![(50, 0)], (0..200).map(|_| (86_400_000u64, -1i64)).collect::<Vec<_>>(), vec![(50, 2400)]].concat(),
            "silence",
        ),
    ];
    for (k, (name, rate, ts, ch, edits, want)) in cases.into_iter().enumerate() {
        // Neutral file names: the error messages name the file.
        let p = dir.join(format!("case{k}.mp4"));
        // Few frames for 5000 channels: the memory tests fork this process, and a child's peak
        // RSS starts from the parent's.
        pcm_mp4(&p, rate, ts, ch, if ch > 2 { 100 } else { 4800 }, edits);
        for args in [vec!["audio", s(&p), "--json"], vec!["audio", s(&p), "--wav", s(&dir.join(format!("case{k}.wav"))), "--rate", "48000", "--json"]] {
            let t0 = std::time::Instant::now();
            let (code, out, rss) = run_limited(&args, 2048);
            let secs = t0.elapsed().as_secs_f64();
            let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{name} {}: not JSON ({e}): {out:?}", args[0]));
            assert!(matches!(code, Some(0) | Some(1)), "{name} {}: exit {code:?} {v}", args[0]);
            let msg = v["audio"]["error"].as_str().or(v["error"].as_str()).unwrap_or("");
            assert!(msg.contains(want), "{name} {}: {v}", args[0]);
            assert!(secs < 5.0 && rss < 300.0, "{name} {}: {secs:.1} s, {rss:.0} MB", args[0]);
        }
    }
    // A legitimate empty edit (2 s of silence between two halves) still decodes as silence.
    let p = dir.join("delay.mp4");
    pcm_mp4(&p, 48_000, 48_000, 1, 48_000, vec![(500, 0), (2000, -1), (500, 24_000)]);
    let v = json(&["audio", s(&p), "--json"]);
    assert_eq!(v["audio"]["duration_s"].as_f64(), Some(3.0), "{v}");
}

#[test]
#[cfg(target_os = "linux")]
fn a_matroska_lacing_bomb_is_bounded_by_the_file_size() {
    // One cluster of 7-byte SimpleBlocks, each with fixed lacing, 256 frames and no payload.
    fn vint(n: usize) -> Vec<u8> {
        for l in 1..=8usize {
            if n < (1 << (7 * l)) - 1 {
                return ((1u64 << (7 * l)) | n as u64).to_be_bytes()[8 - l..].to_vec();
            }
        }
        unreachable!()
    }
    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        [id, &vint(body.len()), body].concat()
    }
    let ebml = el(&[0x1a, 0x45, 0xdf, 0xa3], &el(&[0x42, 0x82], b"matroska"));
    let te = el(
        &[0xae],
        &[el(&[0xd7], &[1]), el(&[0x83], &[2]), el(&[0x86], b"A_PCM/INT/LIT"), el(&[0xe1], &[el(&[0x9f], &[1]), el(&[0x62, 0x64], &[16])].concat())].concat(),
    );
    let tracks = el(&[0x16, 0x54, 0xae, 0x6b], &te);
    let block = [0xa3, 0x85, 0x81, 0x00, 0x00, 0x04, 0xff];
    let mut cluster = el(&[0xe7], &[0]);
    for _ in 0..140_000 {
        cluster.extend_from_slice(&block);
    }
    let cl = el(&[0x1f, 0x43, 0xb6, 0x75], &cluster);
    let seg = [&[0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff][..], &tracks, &cl].concat();
    let p = t("lace_bomb").join("lace_bomb.mkv");
    std::fs::write(&p, [ebml, seg].concat()).unwrap();
    for cmd in ["info", "audio"] {
        let (code, out, rss) = run_limited(&[cmd, s(&p), "--json"], 2048);
        assert!(matches!(code, Some(0) | Some(1)), "{cmd}: exit {code:?} {out}");
        assert!(serde_json::from_str::<serde_json::Value>(&out).is_ok(), "{cmd}: {out}");
        assert!(rss < 200.0, "{cmd}: {rss:.0} MB peak (3.9 GB before the fix)");
    }
}

fn crc32(b: &[u8]) -> u32 {
    let mut c = !0u32;
    for &x in b {
        c ^= x as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

#[test]
#[cfg(target_os = "linux")]
fn a_huge_png_watermark_is_refused_before_it_is_allocated() {
    let dir = t("png_bomb");
    let mut ihdr = b"IHDR".to_vec();
    ihdr.extend_from_slice(&100_000u32.to_be_bytes());
    ihdr.extend_from_slice(&100_000u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(&ihdr);
    png.extend_from_slice(&crc32(&ihdr).to_be_bytes());
    let idat = b"IDATx\x9c\x03\0\0\0\0\x01";
    png.extend_from_slice(&((idat.len() - 4) as u32).to_be_bytes());
    png.extend_from_slice(idat);
    png.extend_from_slice(&crc32(idat).to_be_bytes());
    let wm = dir.join("huge.png");
    std::fs::write(&wm, &png).unwrap();
    let (code, out, rss) = run_limited(&["burn", s(&base_mp4().0), "--watermark", s(&wm), "-o", s(&dir.join("o.mp4")), "--json"], 2048);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("not JSON ({e}): {out:?}"));
    assert_eq!(code, Some(1), "{v}");
    assert!(v["error"].as_str().is_some_and(|m| m.contains("too large") || m.contains("MiB")), "{v}");
    assert!(rss < 300.0, "{rss:.0} MB");
}

#[test]
fn bad_flag_values_are_refused_not_panics_or_silent_output() {
    let dir = t("bad_flags");
    let v = s(&base_mp4().0);
    let o = dir.join("o.mp4");
    let og = dir.join("o.gif");
    for (args, json_err) in [
        (vec!["convert", v, "--speed", "1e-300", "-o", s(&o)], true),
        (vec!["convert", v, "--speed", "NaN", "-o", s(&o)], true),
        (vec!["convert", v, "--speed", "0.01", "-o", s(&o)], true),
        (vec!["convert", v, "--width", "0", "-o", s(&o)], true),
        (vec!["convert", v, "--height", "0", "-o", s(&og)], true),
        (vec!["burn", v, "--watermark", "hi", "--opacity", "NaN", "-o", s(&o)], true),
        (vec!["burn", v, "--watermark", "hi", "--opacity", "2", "-o", s(&o)], true),
        (vec!["trim", v, "--end", "NaN", "-o", s(&o)], true),
        (vec!["sheet", v, "--max-tiles", "0", "--out", s(&dir.join("s.png"))], true),
        // Parsed by clap: a usage error (exit 2), never a panic in the encoder.
        (vec!["convert", v, "--qp", "99", "-o", s(&o)], false),
        (vec!["burn", v, "--watermark", "hi", "--qp", "52", "-o", s(&o)], false),
        (vec!["mux", v, "--bitrate", "0", "-o", s(&o)], false),
        (vec!["mux", v, "--bitrate", "999999999", "-o", s(&o)], false),
    ] {
        let mut a = args.clone();
        a.push("--json");
        let (code, so, se, _) = run_timed(&a, &[], 60.0);
        assert!(!se.contains("panicked"), "{args:?}: {se}");
        if json_err {
            assert_eq!(code, Some(1), "{args:?}: {so} {se}");
            let e: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("{args:?}: not JSON ({e}): {so:?}"));
            assert!(e["error"].as_str().is_some_and(|m| !m.is_empty()), "{args:?}: {e}");
        } else {
            assert_eq!(code, Some(2), "{args:?}: {so} {se}");
        }
        assert!(!o.exists() && !og.exists(), "{args:?} wrote an output");
    }
    // A first frame that lasts 12 hours: `convert --fps 30` would schedule 1.3 million frames.
    let mut enc =
        retina::media::encode::H264Writer::new(64, 48, 10.0, &retina::media::encode::EncodeOpts { qp: 30, keyint: 10, screen: false, bt709: false }).unwrap();
    let mut img = retina::util::Rgb::new(64, 48);
    for f in 0..4 {
        bar(f, &mut img);
        enc.push_rgb(&img).unwrap();
    }
    let mut tr = enc.into_track().unwrap();
    let ts = tr.timescale;
    tr.samples[0].duration = ts * 43_200;
    let long = dir.join("long_frame.mp4");
    retina::media::mux::write(&long, &[tr], &[]).unwrap();
    let (code, so, se, secs) = run_timed(&["convert", s(&long), "--fps", "30", "-o", s(&o), "--json"], &[], 30.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(so.contains("frames") && secs < 10.0, "{so} ({secs:.1} s)");
}

#[test]
fn trim_and_concat_keep_frames_with_negative_composition_offsets() {
    // FFmpeg's `negative_cts_offsets` (ctts version 1): every frame is shown 0.2 s before its
    // decode time. A trim from the first frame used to write a negative edit list media time,
    // which MP4 reads as an empty edit: the edit list was ignored and hidden frames played.
    let dir = t("neg_ctts");
    let (w, h) = (96, 64);
    let mut enc =
        retina::media::encode::H264Writer::new(w, h, 10.0, &retina::media::encode::EncodeOpts { qp: 16, keyint: 10, screen: false, bt709: false }).unwrap();
    let mut img = retina::util::Rgb::new(w, h);
    let mut pictures = vec![];
    for f in 0..20 {
        bar(f, &mut img);
        pictures.push(img.luma());
        enc.push_rgb(&img).unwrap();
    }
    let mut tr = enc.into_track().unwrap();
    for smp in tr.samples.iter_mut() {
        smp.cto -= 2 * smp.duration as i64;
    }
    tr.edits.clear();
    let src = dir.join("neg.mp4");
    retina::media::mux::write(&src, &[tr], &[]).unwrap();
    let i = json(&["info", s(&src), "--json"]);
    assert_eq!(i["frames"].as_u64(), Some(20), "{i}");
    for (a, b) in [(0.0, 0.5), (0.3, 0.8), (1.0, 1.5)] {
        let out = dir.join(format!("trim_{a}.mp4"));
        let r = json(&["trim", s(&src), "--start", &a.to_string(), "--end", &b.to_string(), "-o", s(&out), "--json"]);
        assert_eq!((r["frames"].as_u64(), r["duration_s"].as_f64()), (Some(5), Some(0.5)), "{a}..{b}: {r}");
        let got: Vec<usize> = frames_luma(&out).iter().map(|f| which(f, &pictures)).collect();
        let first = (a * 10.0f64).round() as usize;
        assert_eq!(got, (first..first + 5).collect::<Vec<_>>(), "{a}..{b}");
    }
    let joined = dir.join("joined.mp4");
    let r = json(&["concat", s(&src), s(&src), "-o", s(&joined), "--json"]);
    assert_eq!(r["frames"].as_u64(), Some(40), "{r}");
    let got: Vec<usize> = frames_luma(&joined).iter().map(|f| which(f, &pictures)).collect();
    assert_eq!(got, [(0..20).collect::<Vec<_>>(), (0..20).collect()].concat());
}

#[test]
fn srt_blocks_tags_and_times_are_read_as_written() {
    use retina::edit::parse_srt;
    // A "blank" line holding a space still separates two cues.
    let c = parse_srt("1\n00:00:00,000 --> 00:00:00,400\nfirst\n \n2\n00:00:00,500 --> 00:00:00,900\nsecond\n").unwrap();
    assert_eq!(c.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["first", "second"]);
    // CR-only line ends (old Mac files).
    let c = parse_srt("1\r00:00:01,000 --> 00:00:02,000\rhello\r\r2\r00:00:03,000 --> 00:00:04,000\rworld\r").unwrap();
    assert_eq!(c.len(), 2);
    // A `<` or `{` without its closing mark is text; real tags are dropped.
    let c = parse_srt("1\n00:00:01,000 --> 00:00:02,000\nI <3 you, price < $10 {sic\n<i>tagged</i> {\\an8}top\n").unwrap();
    assert_eq!(c[0].text, "I <3 you, price < $10 {sic\ntagged top");
    // Infinite, NaN and negative times are refused.
    for bad in ["inf:00:00,000 --> inf:00:00,000", "-1:00:00,000 --> 00:00:01,000", "00:00:NaN --> 00:00:01,000"] {
        assert!(parse_srt(&format!("1\n{bad}\nx\n")).is_err(), "{bad}");
    }
    // Burned in: both cues of the file with the space line are counted.
    let dir = t("srt");
    let srt = dir.join("ws.srt");
    std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:00,400\nfirst\n \n2\n00:00:00,500 --> 00:00:00,900\nsecond\n").unwrap();
    let r = json(&["burn", s(&base_mp4().0), "--srt", s(&srt), "-o", s(&dir.join("b.mp4")), "--json"]);
    assert_eq!(r["subtitles"].as_u64(), Some(2), "{r}");
    // One cue of 2 MB of text with no spaces: wrapped, cut to the frame, no huge patch.
    let big = dir.join("big.srt");
    std::fs::write(&big, format!("1\n00:00:00,000 --> 00:00:01,000\n{}\n", "x".repeat(2 << 20))).unwrap();
    let (code, so, se, secs) = run_timed(&["burn", s(&base_mp4().0), "--srt", s(&big), "-o", s(&dir.join("big.mp4")), "--json"], &[], 60.0);
    assert_eq!(code, Some(0), "{so} {se}");
    assert!(secs < 30.0, "{secs:.1} s");
}

#[test]
fn outputs_go_through_new_temporary_files_that_never_touch_other_files() {
    let dir = t("tempfiles");
    let orig = &base_mp4().1;
    // An input named like the old temporary file of the output.
    let input = dir.join("clip.mp4.part");
    std::fs::write(&input, orig).unwrap();
    json(&["trim", s(&input), "--start", "0", "--end", "0.5", "-o", s(&dir.join("clip.mp4")), "--json"]);
    assert!(std::fs::read(&input).unwrap() == *orig, "the input was truncated");
    // A symlink where the old temporary file was: never followed.
    let precious = dir.join("precious.txt");
    std::fs::write(&precious, b"keep me").unwrap();
    std::os::unix::fs::symlink(&precious, dir.join("out.mp4.part")).unwrap();
    std::os::unix::fs::symlink(&precious, dir.join("out.wav.part")).unwrap();
    let src = dir.join("src.mp4");
    std::fs::write(&src, orig).unwrap();
    json(&["trim", s(&src), "--start", "0", "--end", "0.5", "-o", s(&dir.join("out.mp4")), "--json"]);
    json(&["audio", s(&src), "--wav", s(&dir.join("out.wav")), "--json"]);
    assert_eq!(std::fs::read(&precious).unwrap(), b"keep me");
    // An output that is a hard link to the input is the input: refused, the bytes kept.
    for ext in ["gif", "webp"] {
        let hl = dir.join(format!("hl.{ext}"));
        std::fs::hard_link(&src, &hl).unwrap();
        let o = run(&["convert", s(&src), "--fps", "5", "-o", s(&hl)]);
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("is also an input"), "{ext}: {o:?}");
        assert!(std::fs::read(&src).unwrap() == *orig, "{ext}: the input changed");
    }
    // A failed write leaves no temporary file: the input ends in the middle of its data.
    let cut = dir.join("cut.mp4");
    std::fs::write(&cut, &orig[..orig.len() - 2000]).unwrap();
    let _ = run(&["trim", s(&cut), "--start", "0", "--end", "0.9", "-o", s(&dir.join("never.mp4")), "--json"]);
    let left: Vec<String> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with('.')).collect();
    assert!(left.is_empty(), "temporary files left: {left:?}");
}

#[test]
#[cfg(target_os = "linux")]
fn mp4_timescale_zero_and_huge_edit_lists_are_handled() {
    let dir = t("mp4_index");
    // A timescale of 0: refused when the file is opened (it divided by zero in `trim`).
    let p = dir.join("zero.mp4");
    pcm_mp4(&p, 48_000, 48_000, 1, 4800, vec![]);
    let mut b = std::fs::read(&p).unwrap();
    let mdhd = find(&b, b"mdhd") + 8;
    let at = if b[mdhd] == 1 { mdhd + 20 } else { mdhd + 12 };
    be32(&mut b, at, 0);
    std::fs::write(&p, &b).unwrap();
    let (code, out, _) = run_limited(&["audio", s(&p), "--json"], 1024);
    assert!(code == Some(1) && out.contains("timescale"), "{code:?} {out}");
    // 30,000 one-sample edits over 30,000 samples: one sweep, not 900 million comparisons.
    use retina::media::mux::{audio_entry, write, OutSample, OutTrack, Src};
    let samples: Vec<OutSample> =
        (0..30_000).map(|i| OutSample { src: Src::Mem(vec![(i % 200) as u8; 2]), size: 2, duration: 1, cto: 0, sync: true }).collect();
    let edits: Vec<(u64, i64)> = (0..30_000).map(|i| (ms(1), (29_999 - i) as i64)).collect();
    let a = OutTrack {
        kind: retina::media::mp4::Kind::Audio,
        timescale: 1000,
        entry: audio_entry(b"sowt", 1, 1000, 16, &[]),
        samples,
        edits,
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    };
    let p = dir.join("edits.mp4");
    write(&p, &[a], &[]).unwrap();
    let t0 = std::time::Instant::now();
    let (code, out, _) = run_limited(&["audio", s(&p), "--json"], 2048);
    assert!(matches!(code, Some(0) | Some(1)), "{code:?} {out}");
    assert!(t0.elapsed().as_secs_f64() < 5.0, "{:?}", t0.elapsed());
}

#[test]
fn the_output_directory_does_not_change_what_analyze_finds() {
    // The manifest's own text counts toward the budget; its two absolute paths used to count as
    // they are, so the same video gave other events from a longer directory name.
    let dir = t("out_dir_len");
    let v = s(&base_mp4().0);
    let short = dir.join("o");
    let long = dir.join("a-much-longer-output-directory-name-that-would-have-cost-tokens").join("x".repeat(80));
    let a = json(&["analyze", v, "--out", s(&short), "--json"]);
    let b = json(&["analyze", v, "--out", s(&long), "--json"]);
    for k in ["tokens", "events", "images", "read_first", "summary"] {
        assert_eq!(a[k], b[k], "{k}");
    }
}

#[test]
fn analyze_and_inspect_never_follow_symlinks_in_output_dir() {
    let dir = t("symlinks");
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, b"precious").unwrap();
    let v = &base_mp4().0;

    // First discover the exact image names `analyze` and `inspect` write for this clip.
    let probe_an = dir.join("probe_an");
    let m_an = json(&["analyze", s(v), "--out", s(&probe_an), "--json"]);
    let an_imgs: Vec<String> = m_an["images"].as_array().unwrap().iter().filter_map(|i| i["file"].as_str().map(str::to_string)).collect();
    assert!(!an_imgs.is_empty());

    let probe_in = dir.join("probe_in");
    let m_in = json(&["inspect", s(v), "--at", "0.5", "--out", s(&probe_in), "--json"]);
    let in_img = m_in["images"][0]["file"].as_str().unwrap().to_string();

    // Plant symlinks at `.manifest.json.tmp`, `manifest.json`, and every output image name.
    let an_out = dir.join("an_out");
    std::fs::create_dir_all(&an_out).unwrap();
    for name in [".manifest.json.tmp", "manifest.json"] {
        std::os::unix::fs::symlink(&victim, an_out.join(name)).unwrap();
    }
    for name in &an_imgs {
        std::os::unix::fs::symlink(&victim, an_out.join(name)).unwrap();
    }
    let m = json(&["analyze", s(v), "--out", s(&an_out), "--json"]);
    assert!(m["images"].as_array().is_some_and(|a| !a.is_empty()));
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious", "analyze clobbered symlink target");
    assert!(!std::fs::symlink_metadata(an_out.join("manifest.json")).unwrap().file_type().is_symlink());
    for name in &an_imgs {
        assert!(!std::fs::symlink_metadata(an_out.join(name)).unwrap().file_type().is_symlink(), "{name} remained a symlink");
    }

    // Same for `inspect` (`inspect.json`, `.inspect.json.tmp`, and frame PNG).
    let in_out = dir.join("in_out");
    std::fs::create_dir_all(&in_out).unwrap();
    for name in [".inspect.json.tmp", "inspect.json", &in_img] {
        std::os::unix::fs::symlink(&victim, in_out.join(name)).unwrap();
    }
    let m = json(&["inspect", s(v), "--at", "0.5", "--out", s(&in_out), "--json"]);
    assert!(m["images"].as_array().is_some_and(|a| !a.is_empty()));
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious", "inspect clobbered symlink target");
    assert!(!std::fs::symlink_metadata(in_out.join("inspect.json")).unwrap().file_type().is_symlink());
    assert!(!std::fs::symlink_metadata(in_out.join(&in_img)).unwrap().file_type().is_symlink());
}

#[test]
fn tiny_fps_gif_bomb_and_zero_timescale_mp4_are_refused() {
    let dir = t("fps");
    let src = s(&base_mp4().0);
    for (fps, ext) in [("1e-12", "gif"), ("0.05", "gif"), ("1e-7", "mp4"), ("0.0", "mp4"), ("241", "mp4")] {
        let out = dir.join(format!("out_{fps}.{ext}"));
        let (code, so, se, secs) = run_timed(&["convert", src, "--fps", fps, "-o", s(&out), "--json"], &[], 10.0);
        assert_eq!(code, Some(1), "fps={fps} ext={ext}: {so} {se}");
        assert!(secs < 5.0, "fps={fps} ext={ext} took {secs:.1} s");
        assert!(!out.exists(), "fps={fps} ext={ext} wrote output");
        let e: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("{e}: {so:?}"));
        assert!(e["error"].as_str().is_some_and(|m| m.contains("--fps")), "{e}");
    }
}

#[test]
fn mp4_stsc_stz2_zero_nal_and_remux_sample_cap_are_bounded() {
    let dir = t("mp4_bounds");
    let orig = &base_mp4().1;

    // 1. stsc with per=0 and nonmonotonic first_chunk must fail fast (not O(N^2) spin).
    {
        let mut b = orig.clone();
        let stsc = find(&b, b"stsc");
        // entry 0: first=1, per=0, sdi=1
        be32(&mut b, stsc + 16, 1);
        be32(&mut b, stsc + 20, 0);
        let p = dir.join("stsc_per0.mp4");
        std::fs::write(&p, &b).unwrap();
        let (code, so, se, secs) = run_timed(&["info", s(&p), "--json"], &[], 10.0);
        assert_eq!(code, Some(1), "{so} {se}");
        assert!(secs < 2.0 && so.contains("stsc"), "{so} ({secs:.2} s)");
    }

    // 2. Nonmonotonic stsc (first chunk 2 then 1) must fail fast.
    {
        let mut stsc_body = vec![0u8; 4]; // version/flags
        stsc_body.extend_from_slice(&2u32.to_be_bytes());
        for (first, per, sdi) in [(2u32, 1u32, 1u32), (1, 1, 1)] {
            stsc_body.extend_from_slice(&first.to_be_bytes());
            stsc_body.extend_from_slice(&per.to_be_bytes());
            stsc_body.extend_from_slice(&sdi.to_be_bytes());
        }
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isom");
        let mvhd = bx(b"mvhd", &[&[0u8; 12][..], &1000u32.to_be_bytes(), &1000u32.to_be_bytes(), &[0u8; 80]].concat());
        let tkhd = bx(b"tkhd", &[&[0u8; 12][..], &1u32.to_be_bytes(), &[0u8; 68]].concat());
        let mdhd = bx(b"mdhd", &[&[0u8; 12][..], &1000u32.to_be_bytes(), &1000u32.to_be_bytes(), &[0u8; 4]].concat());
        let hdlr = bx(b"hdlr", &[&[0u8; 8][..], b"vide", &[0u8; 12]].concat());
        let avc1 = retina::media::mux::visual_entry(b"avc1", 64, 48, &[(b"avcC", &[1, 66, 0, 30, 0xfc, 0xe0, 0])]);
        let stsd = bx(b"stsd", &[&[0u8; 4][..], &1u32.to_be_bytes(), &avc1].concat());
        let stts = bx(b"stts", &[&[0u8; 4][..], &1u32.to_be_bytes(), &2u32.to_be_bytes(), &1u32.to_be_bytes()].concat());
        let stsz = bx(b"stsz", &[&[0u8; 4][..], &4u32.to_be_bytes(), &2u32.to_be_bytes()].concat());
        let stco = bx(b"stco", &[&[0u8; 4][..], &2u32.to_be_bytes(), &0u32.to_be_bytes(), &4u32.to_be_bytes()].concat());
        let stbl = bx(b"stbl", &[stsd, stts, bx(b"stsc", &stsc_body), stsz, stco].concat());
        let moov = bx(b"moov", &[mvhd, bx(b"trak", &[tkhd, bx(b"mdia", &[mdhd, hdlr, bx(b"minf", &stbl)].concat())].concat())].concat());
        let p = dir.join("stsc_nonmono.mp4");
        std::fs::write(&p, [ftyp, moov, bx(b"mdat", &[0u8; 64])].concat()).unwrap();
        let (code, so, se, secs) = run_timed(&["info", s(&p), "--json"], &[], 10.0);
        assert_eq!(code, Some(1), "{so} {se}");
        assert!(secs < 2.0 && so.contains("stsc"), "{so} ({secs:.2} s)");
    }

    // 3. Zero-length NAL unit pread storm: 2,000 samples pointing to 200 KB of 0x00 with nal_len=1.
    {
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isom");
        let mvhd = bx(b"mvhd", &[&[0u8; 12][..], &1000u32.to_be_bytes(), &2000u32.to_be_bytes(), &[0u8; 80]].concat());
        let tkhd = bx(b"tkhd", &[&[0u8; 12][..], &1u32.to_be_bytes(), &[0u8; 68]].concat());
        let mdhd = bx(b"mdhd", &[&[0u8; 12][..], &1000u32.to_be_bytes(), &2000u32.to_be_bytes(), &[0u8; 4]].concat());
        let hdlr = bx(b"hdlr", &[&[0u8; 8][..], b"vide", &[0u8; 12]].concat());
        // Copy real avcC from base_mp4 so probe succeeds, then set nal_len byte (index 4) to 0xfc (nal_len=1).
        let base_m = retina::media::mp4::Mp4::open(&base_mp4().0).unwrap();
        let mut avcc = base_m.video().unwrap().entry().config.clone();
        avcc[4] = 0xfc;
        let avc1 = retina::media::mux::visual_entry(b"avc1", 64, 48, &[(b"avcC", &avcc)]);
        let stsd = bx(b"stsd", &[&[0u8; 4][..], &1u32.to_be_bytes(), &avc1].concat());
        let n_smp = 2000u32;
        let stts = bx(b"stts", &[&[0u8; 4][..], &1u32.to_be_bytes(), &n_smp.to_be_bytes(), &1u32.to_be_bytes()].concat());
        let stsc = bx(b"stsc", &[&[0u8; 4][..], &1u32.to_be_bytes(), &1u32.to_be_bytes(), &1u32.to_be_bytes(), &1u32.to_be_bytes()].concat());
        // Use individual stsz entries of 200_000 bytes (below file_size ~216 KB).
        let mut stsz_body = vec![0u8; 4];
        stsz_body.extend_from_slice(&0u32.to_be_bytes());
        stsz_body.extend_from_slice(&n_smp.to_be_bytes());
        for _ in 0..n_smp {
            stsz_body.extend_from_slice(&200_000u32.to_be_bytes());
        }
        let stsz = bx(b"stsz", &stsz_body);
        let mut stco_body = vec![0u8; 4];
        stco_body.extend_from_slice(&n_smp.to_be_bytes());
        for _ in 0..n_smp {
            stco_body.extend_from_slice(&0u32.to_be_bytes());
        }
        let stco = bx(b"stco", &stco_body);
        let stbl = bx(b"stbl", &[stsd, stts, stsc, stsz, stco].concat());
        let moov = bx(b"moov", &[mvhd, bx(b"trak", &[tkhd, bx(b"mdia", &[mdhd, hdlr, bx(b"minf", &stbl)].concat())].concat())].concat());
        let mdat_off = (ftyp.len() + moov.len() + 8) as u32;
        let mut file = [ftyp, moov, bx(b"mdat", &vec![0u8; 200_000])].concat();
        let stco_at = find(&file, b"stco") + 16;
        for i in 0..n_smp as usize {
            be32(&mut file, stco_at + i * 4, mdat_off);
        }
        let p = dir.join("idr_pread_bomb.mp4");
        std::fs::write(&p, &file).unwrap();
        let (code, so, se, secs) = run_timed(&["info", s(&p), "--json"], &[], 10.0);
        assert!(matches!(code, Some(0) | Some(1)), "{so} {se}");
        assert!(secs < 2.0, "zero-length NAL pread storm took {secs:.2} s");
    }

    // 4. stz2 claiming more samples than MAX_SAMPLES is refused without allocating.
    {
        let n_over = (retina::media::mp4::MAX_SAMPLES + 1) as u32;
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isom");
        let mvhd = bx(b"mvhd", &[&[0u8; 12][..], &1000u32.to_be_bytes(), &1000u32.to_be_bytes(), &[0u8; 80]].concat());
        let tkhd = bx(b"tkhd", &[&[0u8; 12][..], &1u32.to_be_bytes(), &[0u8; 68]].concat());
        let mdhd = bx(b"mdhd", &[&[0u8; 12][..], &1000u32.to_be_bytes(), &1000u32.to_be_bytes(), &[0u8; 4]].concat());
        let hdlr = bx(b"hdlr", &[&[0u8; 8][..], b"vide", &[0u8; 12]].concat());
        let avc1 = retina::media::mux::visual_entry(b"avc1", 64, 48, &[(b"avcC", &[1, 66, 0, 30, 0xff, 0xe0, 0])]);
        let stsd = bx(b"stsd", &[&[0u8; 4][..], &1u32.to_be_bytes(), &avc1].concat());
        let stts = bx(b"stts", &[&[0u8; 4][..], &1u32.to_be_bytes(), &n_over.to_be_bytes(), &1u32.to_be_bytes()].concat());
        let stsc = bx(b"stsc", &[&[0u8; 4][..], &1u32.to_be_bytes(), &1u32.to_be_bytes(), &n_over.to_be_bytes(), &1u32.to_be_bytes()].concat());
        let mut stz2_body = vec![0u8; 7];
        stz2_body.push(4); // 4-bit compact sizes (~8.4 MB for 2^24+1 samples)
        stz2_body.extend_from_slice(&n_over.to_be_bytes());
        stz2_body.resize(stz2_body.len() + (n_over as usize).div_ceil(2), 0x11);
        let stz2 = bx(b"stz2", &stz2_body);
        let stco = bx(b"stco", &[&[0u8; 4][..], &1u32.to_be_bytes(), &0u32.to_be_bytes()].concat());
        let stbl = bx(b"stbl", &[stsd, stts, stsc, stz2, stco].concat());
        let moov = bx(b"moov", &[mvhd, bx(b"trak", &[tkhd, bx(b"mdia", &[mdhd, hdlr, bx(b"minf", &stbl)].concat())].concat())].concat());
        let p = dir.join("stz2_over.mp4");
        std::fs::write(&p, [ftyp, moov].concat()).unwrap();
        let (code, so, se, secs) = run_timed(&["info", s(&p), "--json"], &[], 10.0);
        assert_eq!(code, Some(1), "{so} {se}");
        assert!(secs < 3.0 && so.contains("samples"), "{so} ({secs:.2} s)");
    }

    // 5. Remux refuses a Src::File sample larger than MAX_SAMPLE_BYTES (256 MiB).
    {
        use retina::media::mp4::{Kind, Mp4, MAX_SAMPLE_BYTES};
        use retina::media::mux::{write, OutSample, OutTrack, Src};
        let m = Mp4::open(&base_mp4().0).unwrap();
        let vt = m.video().unwrap();
        let tr = OutTrack {
            kind: Kind::Video,
            timescale: vt.timescale,
            entry: vt.entry().raw.clone(),
            samples: vec![OutSample { src: Src::File(0, 0), size: MAX_SAMPLE_BYTES + 1, duration: 1000, cto: 0, sync: true }],
            edits: vec![],
            width: 64,
            height: 48,
            rotation: 0,
            mirror: false,
            language: *b"und",
        };
        let err = write(&dir.join("huge_sample.mp4"), &[tr], &[&m]).unwrap_err().to_string();
        assert!(err.contains("256 MiB"), "{err}");
    }
}

#[test]
fn mp4_edit_list_semantics_and_audio_held_cap_are_enforced() {
    let dir = t("edits");
    let orig = &base_mp4().1;

    // 1. mvhd timescale == 0 is refused.
    {
        let mut b = orig.clone();
        let mvhd = find(&b, b"mvhd") + 8;
        let at = if b[mvhd] == 1 { mvhd + 20 } else { mvhd + 12 };
        be32(&mut b, at, 0);
        let p = dir.join("mvhd_ts0.mp4");
        std::fs::write(&p, &b).unwrap();
        let (code, so, se, _) = run_timed(&["info", s(&p), "--json"], &[], 10.0);
        assert_eq!(code, Some(1), "{so} {se}");
        assert!(so.contains("mvhd"), "{so}");
    }

    // 2. Empty-edit-only video track shows 0 frames (not all samples).
    // Build a video-only MP4 with one edit (1000 ms, media_time=0), then patch media_time to -1.
    let vid_with_elst = {
        let mut enc =
            retina::media::encode::H264Writer::new(64, 48, 10.0, &retina::media::encode::EncodeOpts { qp: 24, keyint: 10, screen: false, bt709: false })
                .unwrap();
        let mut img = retina::util::Rgb::new(64, 48);
        for f in 0..4 {
            bar(f, &mut img);
            enc.push_rgb(&img).unwrap();
        }
        let mut tr = enc.into_track().unwrap();
        tr.edits = vec![(ms(400), 0)];
        let p = dir.join("vid_elst.mp4");
        retina::media::mux::write(&p, &[tr], &[]).unwrap();
        std::fs::read(&p).unwrap()
    };
    {
        let mut b = vid_with_elst.clone();
        let elst = find(&b, b"elst");
        let v = b[elst + 8];
        let mt_off = if v == 1 { elst + 24 } else { elst + 20 };
        be32(&mut b, mt_off, u32::MAX);
        if v == 1 {
            be32(&mut b, mt_off + 4, u32::MAX);
        }
        let p = dir.join("empty_only.mp4");
        std::fs::write(&p, &b).unwrap();
        let m = retina::media::mp4::Mp4::open(&p).unwrap();
        let pres = retina::media::mp4::presentation(m.video().unwrap(), m.movie_timescale);
        assert!(pres.iter().all(Option::is_none), "empty-edit-only track should show no frames");
        let (code, so, _, _) = run_timed(&["info", s(&p), "--json"], &[], 10.0);
        assert_eq!(code, Some(1), "{so}");
    }

    // 3. Non-1.0 media_rate in elst is refused.
    {
        let mut b = vid_with_elst;
        let elst = find(&b, b"elst");
        let v = b[elst + 8];
        let rate_off = if v == 1 { elst + 32 } else { elst + 24 };
        be32(&mut b, rate_off, 0x0002_0000); // rate = 2.0
        let p = dir.join("rate2.mp4");
        std::fs::write(&p, &b).unwrap();
        let (code, so, _, _) = run_timed(&["info", s(&p), "--json"], &[], 10.0);
        assert_eq!(code, Some(1), "{so}");
        assert!(so.contains("rate"), "{so}");
    }

    // 4. Repeated/overlapping audio elst ranges are refused quickly (no range-repeat hang).
    {
        // Build a valid 1-second PCM MP4, then inject an elst repeating [0, 1000ms) 2000 times.
        let p = dir.join("elst_repeat.mp4");
        pcm_mp4(&p, 48_000, 48_000, 1, 48_000, vec![(1000, 0)]);
        let mut b = std::fs::read(&p).unwrap();
        let elst = find(&b, b"elst");
        // Append a second identical entry by constructing a clean MP4 directly with 2 overlapping edits.
        let _ = elst;
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isom");
        let mvhd = bx(b"mvhd", &[&[0u8; 12][..], &1000u32.to_be_bytes(), &2000u32.to_be_bytes(), &[0u8; 80]].concat());
        let tkhd = bx(b"tkhd", &[&[0u8; 12][..], &1u32.to_be_bytes(), &[0u8; 68]].concat());
        let mut elst_body = vec![0u8; 4];
        elst_body.extend_from_slice(&2000u32.to_be_bytes());
        for _ in 0..2000 {
            elst_body.extend_from_slice(&1000u32.to_be_bytes());
            elst_body.extend_from_slice(&0i32.to_be_bytes());
            elst_body.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        }
        let edts = bx(b"edts", &bx(b"elst", &elst_body));
        let mdhd = bx(b"mdhd", &[&[0u8; 12][..], &48_000u32.to_be_bytes(), &48_000u32.to_be_bytes(), &[0u8; 4]].concat());
        let hdlr = bx(b"hdlr", &[&[0u8; 8][..], b"soun", &[0u8; 12]].concat());
        let sowt = retina::media::mux::audio_entry(b"sowt", 1, 48_000, 16, &[]);
        let stsd = bx(b"stsd", &[&[0u8; 4][..], &1u32.to_be_bytes(), &sowt].concat());
        let stts = bx(b"stts", &[&[0u8; 4][..], &1u32.to_be_bytes(), &1u32.to_be_bytes(), &48_000u32.to_be_bytes()].concat());
        let stsc = bx(b"stsc", &[&[0u8; 4][..], &1u32.to_be_bytes(), &1u32.to_be_bytes(), &1u32.to_be_bytes(), &1u32.to_be_bytes()].concat());
        let stsz = bx(b"stsz", &[&[0u8; 4][..], &96_000u32.to_be_bytes(), &1u32.to_be_bytes()].concat());
        let stco = bx(b"stco", &[&[0u8; 4][..], &1u32.to_be_bytes(), &0u32.to_be_bytes()].concat());
        let stbl = bx(b"stbl", &[stsd, stts, stsc, stsz, stco].concat());
        let moov = bx(b"moov", &[mvhd, bx(b"trak", &[tkhd, edts, bx(b"mdia", &[mdhd, hdlr, bx(b"minf", &stbl)].concat())].concat())].concat());
        let mdat_off = (ftyp.len() + moov.len() + 8) as u32;
        b = [ftyp, moov, bx(b"mdat", &vec![0u8; 96_000])].concat();
        let stco_at = find(&b, b"stco") + 16;
        be32(&mut b, stco_at, mdat_off);
        std::fs::write(&p, &b).unwrap();
        let (code, so, se, secs) = run_timed(&["audio", s(&p), "--json"], &[], 10.0);
        assert_eq!(code, Some(1), "{so} {se}");
        assert!(secs < 2.0 && so.contains("repeats media"), "{so} ({secs:.2} s)");
    }

    // 5. Out-of-order audio edit list > 60 s apart is refused by Mapper's retained PCM cap.
    {
        // 70 s of 1000 Hz mono PCM (140 KB total): edit 1 plays [65s, 70s), edit 2 plays [0s, 5s).
        // Non-overlapping, so check_edits accepts it, but Mapper would have to buffer 65 s (> 60 s).
        let p = dir.join("out_of_order_70s.mp4");
        pcm_mp4(&p, 1000, 1000, 1, 70_000, vec![(5_000, 65_000), (5_000, 0)]);
        let (code, so, se, secs) = run_timed(&["audio", s(&p), "--json"], &[], 10.0);
        assert_eq!(code, Some(1), "{so} {se}");
        assert!(secs < 2.0 && so.contains("out of order"), "{so} ({secs:.2} s)");
    }
}

#[test]
fn srt_unmatched_tags_and_overlapping_cues_are_linear() {
    let dir = t("srt_tags");
    // 500 KB of unmatched `<` (O(N^2) used to hang indefinitely).
    let srt = dir.join("tags.srt");
    std::fs::write(&srt, format!("1\n00:00:00,000 --> 00:00:01,000\n{}\n", "<".repeat(500_000))).unwrap();
    let t0 = std::time::Instant::now();
    let cues = retina::edit::parse_srt(&std::fs::read_to_string(&srt).unwrap()).unwrap();
    assert_eq!(cues[0].text.len(), 500_000);
    assert!(t0.elapsed().as_secs_f64() < 1.0, "strip_tags took {:?}", t0.elapsed());
    let (code, so, se, secs) = run_timed(&["burn", s(&base_mp4().0), "--srt", s(&srt), "-o", s(&dir.join("tags.mp4")), "--json"], &[], 20.0);
    assert_eq!(code, Some(0), "{so} {se}");
    assert!(secs < 10.0, "burn tags took {secs:.1} s");

    // 400 overlapping long cues active on every frame: line limit stops wrapping early.
    let mut many = String::new();
    let word = "w".repeat(200);
    for i in 1..=400 {
        many.push_str(&format!("{i}\n00:00:00,000 --> 00:00:02,000\n{word} {word}\n\n"));
    }
    let many_srt = dir.join("many.srt");
    std::fs::write(&many_srt, many).unwrap();
    let (code, so, se, secs) = run_timed(&["burn", s(&base_mp4().0), "--srt", s(&many_srt), "-o", s(&dir.join("many.mp4")), "--json"], &[], 20.0);
    assert_eq!(code, Some(0), "{so} {se}");
    assert!(secs < 10.0, "burn overlapping cues took {secs:.1} s");
}

#[test]
fn mkv_track_entry_cap_and_channel_width_are_enforced() {
    fn vint(n: usize) -> Vec<u8> {
        for l in 1..=8usize {
            if n < (1 << (7 * l)) - 1 {
                return ((1u64 << (7 * l)) | n as u64).to_be_bytes()[8 - l..].to_vec();
            }
        }
        unreachable!()
    }
    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        [id, &vint(body.len()), body].concat()
    }
    let dir = t("mkv");
    let ebml = el(&[0x1a, 0x45, 0xdf, 0xa3], &el(&[0x42, 0x82], b"matroska"));

    // 1. 1,000 empty TrackEntry elements must be rejected cleanly (> 256 cap).
    let mut entries = vec![];
    for _ in 0..1000 {
        entries.extend_from_slice(&[0xae, 0x80]);
    }
    let tracks = el(&[0x16, 0x54, 0xae, 0x6b], &entries);
    let seg = [&[0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff][..], &tracks].concat();
    let p = dir.join("many_tracks.mkv");
    std::fs::write(&p, [&ebml[..], &seg].concat()).unwrap();
    let (code, so, se, secs) = run_timed(&["info", s(&p), "--json"], &[], 10.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(secs < 2.0 && so.contains("track entries"), "{so} ({secs:.2} s)");

    // 2. Audio track declaring 65,537 channels (0x010001) must NOT wrap to 1 when narrowed to u16.
    let te = el(
        &[0xae],
        &[
            el(&[0xd7], &[1]),
            el(&[0x83], &[2]),
            el(&[0x86], b"A_PCM/INT/LIT"),
            el(&[0xe1], &[el(&[0x9f], &[0x01, 0x00, 0x01]), el(&[0x62, 0x64], &[16])].concat()),
        ]
        .concat(),
    );
    let tracks = el(&[0x16, 0x54, 0xae, 0x6b], &te);
    let blk = el(&[0xa3], &[0x81, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00]);
    let cl = el(&[0x1f, 0x43, 0xb6, 0x75], &[el(&[0xe7], &[0]), blk].concat());
    let seg = [&[0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff][..], &tracks, &cl].concat();
    let p = dir.join("ch_65537.mkv");
    std::fs::write(&p, [&ebml[..], &seg].concat()).unwrap();
    let (code, so, se, _) = run_timed(&["audio", s(&p), "--json"], &[], 10.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(so.contains("channels"), "{so}");
}

#[test]
fn trim_aligns_vfr_audio_and_json_to_first_selected_frame() {
    // 4 frames at 0.0, 0.5, 1.0, 1.5 s (VFR: 0.5 s per frame) with a 440 Hz tone from 0.5 s on.
    let dir = t("vfr_trim");
    let (w, h) = (64, 48);
    let mut enc =
        retina::media::encode::H264Writer::new(w, h, 2.0, &retina::media::encode::EncodeOpts { qp: 16, keyint: 1, screen: false, bt709: false }).unwrap();
    let mut img = retina::util::Rgb::new(w, h);
    for f in 0..4 {
        bar(f, &mut img);
        enc.push_rgb(&img).unwrap();
    }
    let vt = enc.into_track().unwrap();
    // Audio: silence on [0.0, 0.5), 440 Hz tone on [0.5, 2.0).
    let rate = 48_000u32;
    let n = rate as usize * 2;
    let samples: Vec<f32> =
        (0..n).map(|i| if i < rate as usize / 2 { 0.0 } else { (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin() * 0.5 }).collect();
    let at = retina::media::audio::opus_track(&retina::media::audio::Pcm { channel_mask: 0, rate, channels: 1, samples, codec: "pcm".into() }, 64_000).unwrap();
    let src = dir.join("vfr.mp4");
    retina::media::mux::write(&src, &[vt, at], &[]).unwrap();

    // Trim starting at 0.2 s (between frame 0 at 0.0 s and frame 1 at 0.5 s): first selected frame
    // is fp = 0.5 s. Audio and JSON start_s must both align to fp = 0.5 s (so tone starts at 0.0 s
    // in the trimmed clip, NOT delayed by 0.3 s).
    let out = dir.join("trimmed.mp4");
    let r = json(&["trim", s(&src), "--start", "0.2", "--end", "1.6", "-o", s(&out), "--json"]);
    assert_eq!(r["start_s"].as_f64(), Some(0.5), "{r}");
    let au = json(&["audio", s(&out), "--json"]);
    let active = spans(&au["audio"]);
    assert!(!active.is_empty() && active[0].0 <= 0.1, "audio shifted by VFR gap instead of starting at fp=0.5s: {au}");
}

#[test]
fn convert_and_burn_fail_instead_of_truncating_and_mux_preserves_existing_output() {
    let dir = t("trunc_mux");
    // 1. Truncate base_mp4 mid-mdat so later frames cannot decode: convert and burn must fail
    // and write no output instead of silently truncating.
    let orig = &base_mp4().1;
    let trunc = dir.join("trunc.mp4");
    std::fs::write(&trunc, &orig[..orig.len() - 4000]).unwrap();
    let conv_out = dir.join("conv.mp4");
    let (code, so, se, _) = run_timed(&["convert", s(&trunc), "-o", s(&conv_out), "--json"], &[], 15.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(so.contains("could not be decoded"), "{so}");
    assert!(!conv_out.exists(), "truncated convert wrote an output");

    let burn_out = dir.join("burn.mp4");
    let (code, so, se, _) = run_timed(&["burn", s(&trunc), "--watermark", "hi", "-o", s(&burn_out), "--json"], &[], 15.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(so.contains("could not be decoded"), "{so}");
    assert!(!burn_out.exists(), "truncated burn wrote an output");

    // 2. mux::write validates temp file BEFORE renaming: an existing valid destination is never
    // destroyed when the newly muxed file is unreadable.
    let dest = dir.join("existing.mp4");
    std::fs::write(&dest, b"existing valid output").unwrap();
    use retina::media::mp4::Kind;
    use retina::media::mux::{visual_entry, write, OutSample, OutTrack, Src};
    let bad_track = OutTrack {
        kind: Kind::Video,
        timescale: 1000,
        // Empty avcC config makes Video::open fail readback validation.
        entry: visual_entry(b"avc1", 64, 48, &[(b"avcC", &[])]),
        samples: vec![OutSample { src: Src::Mem(vec![0, 0, 0, 1, 0x65]), size: 5, duration: 100, cto: 0, sync: true }],
        edits: vec![],
        width: 64,
        height: 48,
        rotation: 0,
        mirror: false,
        language: *b"und",
    };
    let err = write(&dest, &[bad_track], &[]).unwrap_err().to_string();
    assert!(err.contains("could not be read back"), "{err}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"existing valid output", "existing output was clobbered on validation failure");
}

#[test]
fn damaged_av1_in_process_does_not_deadlock_panic_hook() {
    // Decode the damaged AV1 stream in-process (which isolates rav1d in a worker subprocess) and
    // verify Rust's global panic-hook lock can still be acquired cleanly afterwards.
    let p = t("av1_hook").join("av1_damaged.webm");
    let patches = [
        (1145, 0x7f),
        (3302, 0xff),
        (3355, 0xff),
        (3988, 0x7f),
        (5490, 0x7f),
        (5533, 0x00),
        (5723, 0xff),
        (6026, 0x00),
        (7312, 0x00),
        (8685, 0xff),
        (10863, 0x80),
        (10869, 0x00),
        (16051, 0x06),
        (20636, 0xff),
        (24020, 0x00),
        (24239, 0x80),
    ];
    patched(&fixture("av1_opus.webm"), &p, &patches);
    let v = retina::media::decode::Video::open(&p).unwrap();
    let want: Vec<usize> = (0..v.frames()).collect();
    let mut decoded = 0usize;
    v.decode(&want, 1, |_, _| (), |_, _| decoded += 1).unwrap();
    assert!(decoded < v.frames(), "expected damaged AV1 decode to stop early (got {decoded}/{})", v.frames());
    // Taking and restoring the global panic hook would deadlock forever if any thread parked
    // inside std::panic::set_hook.
    let prev = std::panic::take_hook();
    std::panic::set_hook(prev);
}

#[test]
fn mp4_track_cap_and_o1_fragment_bookkeeping_prevent_quadratic_hang() {
    fn full(typ: &[u8; 4], v: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let vf = ((v as u32) << 24) | (flags & 0xFF_FFFF);
        bx(typ, &[&vf.to_be_bytes()[..], body].concat())
    }
    fn make_trak(tid: u32) -> Vec<u8> {
        let mut tkhd = vec![];
        tkhd.extend_from_slice(&0u32.to_be_bytes());
        tkhd.extend_from_slice(&0u32.to_be_bytes());
        tkhd.extend_from_slice(&tid.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 72]);
        let tkhd = full(b"tkhd", 0, 3, &tkhd);
        let mut mdhd = vec![];
        mdhd.extend_from_slice(&[0u8; 8]);
        mdhd.extend_from_slice(&1000u32.to_be_bytes());
        mdhd.extend_from_slice(&[0u8; 8]);
        let mdhd = full(b"mdhd", 0, 0, &mdhd);
        let hdlr = full(b"hdlr", 0, 0, &[&[0u8; 4][..], b"meta", &[0u8; 13]].concat());
        let stsd = full(b"stsd", 0, 0, &[&1u32.to_be_bytes()[..], &bx(b"mett", &[])].concat());
        let stbl = bx(b"stbl", &stsd);
        bx(b"trak", &[tkhd, bx(b"mdia", &[mdhd, hdlr, bx(b"minf", &stbl)].concat())].concat())
    }
    let dir = t("mp4_tracks");
    let ftyp = bx(b"ftyp", b"isom\x00\x00\x02\x00isom");
    let mvhd = full(b"mvhd", 0, 0, &[&[0u8; 8][..], &1000u32.to_be_bytes(), &[0u8; 84]].concat());

    // 1. Over MAX_TRACKS (256) `trak` boxes must be refused immediately.
    let mut moov_body = mvhd.clone();
    for i in 1..=300u32 {
        moov_body.extend(make_trak(i));
    }
    let over = dir.join("over_tracks.mp4");
    std::fs::write(&over, [&ftyp[..], &bx(b"moov", &moov_body)].concat()).unwrap();
    let (code, so, se, secs) = run_timed(&["info", s(&over), "--json"], &[], 10.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(secs < 2.0 && so.contains("track boxes"), "{so} ({secs:.2} s)");

    // 2. 256 tracks + 20,000 empty `trun` boxes must stay linear and finish quickly (O(1) lookups).
    let mut moov_256 = mvhd;
    for i in 1..=256u32 {
        moov_256.extend(make_trak(i));
    }
    let tfhd = full(b"tfhd", 0, 0, &256u32.to_be_bytes());
    let trun = full(b"trun", 0, 0, &0u32.to_be_bytes());
    let mut traf_body = tfhd;
    for _ in 0..20_000 {
        traf_body.extend_from_slice(&trun);
    }
    let moof = bx(b"moof", &bx(b"traf", &traf_body));
    let linear = dir.join("linear_trun.mp4");
    std::fs::write(&linear, [&ftyp[..], &bx(b"moov", &moov_256), &moof].concat()).unwrap();
    let (code, so, se, secs) = run_timed(&["info", s(&linear), "--json"], &[], 10.0);
    assert!(matches!(code, Some(0) | Some(1)), "{code:?} {so} {se}");
    assert!(secs < 2.0, "256 tracks + 20k truns took {secs:.2} s");
}

#[test]
fn trim_and_concat_preserve_multi_segment_video_edit_lists() {
    let dir = t("multi_elst");
    // Width 160 gives (160 - 12) / 4 = 37 distinct bar positions so all 30 frames are unique.
    let (w, h) = (160, 64);
    let mut enc =
        retina::media::encode::H264Writer::new(w, h, 10.0, &retina::media::encode::EncodeOpts { qp: 16, keyint: 5, screen: false, bt709: false }).unwrap();
    let mut img = retina::util::Rgb::new(w, h);
    let mut pictures = vec![];
    for f in 0..30 {
        bar(f, &mut img);
        pictures.push(img.luma());
        enc.push_rgb(&img).unwrap();
    }
    let mut vt = enc.into_track().unwrap();
    // Show frames 0..10 (media 0.0..1.0 s) followed by frames 20..30 (media 2.0..3.0 s);
    // frames 10..20 (media 1.0..2.0 s) are hidden by the edit list.
    let ts = vt.timescale as i64;
    vt.edits = vec![(ms(1000), 0), (ms(1000), 2 * ts)];
    let src = dir.join("multi.mp4");
    retina::media::mux::write(&src, &[vt], &[]).unwrap();

    let info = json(&["info", s(&src), "--json"]);
    assert_eq!(info["frames"].as_u64(), Some(20), "{info}");

    // Full-length trim must NOT restore hidden frames 10..20.
    let full_trim = dir.join("trim_full.mp4");
    let r = json(&["trim", s(&src), "--start", "0", "--end", "2", "-o", s(&full_trim), "--json"]);
    assert_eq!(r["frames"].as_u64(), Some(20), "{r}");
    let got: Vec<usize> = frames_luma(&full_trim).iter().map(|f| which(f, &pictures)).collect();
    let expected_full: Vec<usize> = (0..10).chain(20..30).collect();
    assert_eq!(got, expected_full, "full trim restored hidden frames");

    // Partial trim crossing the edit boundary must keep only 3..10 and 20..27.
    let part_trim = dir.join("trim_part.mp4");
    let r = json(&["trim", s(&src), "--start", "0.3", "--end", "1.7", "-o", s(&part_trim), "--json"]);
    assert_eq!(r["frames"].as_u64(), Some(14), "{r}");
    let got: Vec<usize> = frames_luma(&part_trim).iter().map(|f| which(f, &pictures)).collect();
    let expected_part: Vec<usize> = (3..10).chain(20..27).collect();
    assert_eq!(got, expected_part, "partial trim restored hidden frames");

    // Concat of two multi-segment clips must preserve both edit lists without restoring hidden frames.
    let joined = dir.join("joined.mp4");
    let r = json(&["concat", s(&src), s(&src), "-o", s(&joined), "--json"]);
    assert_eq!(r["frames"].as_u64(), Some(40), "{r}");
    let got: Vec<usize> = frames_luma(&joined).iter().map(|f| which(f, &pictures)).collect();
    let expected_join: Vec<usize> = expected_full.iter().chain(&expected_full).copied().collect();
    assert_eq!(got, expected_join, "concat restored hidden frames");
}

#[test]
fn multichannel_opus_in_mkv_is_rejected_with_structured_unsupported_error() {
    fn vint(n: usize) -> Vec<u8> {
        for l in 1..=8usize {
            if n < (1 << (7 * l)) - 1 {
                return ((1u64 << (7 * l)) | n as u64).to_be_bytes()[8 - l..].to_vec();
            }
        }
        unreachable!()
    }
    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        [id, &vint(body.len()), body].concat()
    }
    let dir = t("mch_opus");
    let ebml = el(&[0x1a, 0x45, 0xdf, 0xa3], &el(&[0x42, 0x82], b"webm"));
    // Valid 5.1 (6-channel, mapping family 1) OpusHead.
    let mut opus_head = b"OpusHead".to_vec();
    opus_head.push(1); // version
    opus_head.push(6); // channels (5.1)
    opus_head.extend_from_slice(&312u16.to_le_bytes()); // pre-skip
    opus_head.extend_from_slice(&48_000u32.to_le_bytes()); // input rate
    opus_head.extend_from_slice(&0i16.to_le_bytes()); // gain
    opus_head.push(1); // mapping family 1 (Vorbis channel order)
    opus_head.extend_from_slice(&[4, 2, 0, 4, 1, 2, 3, 5]); // streams, coupled, map
    let te = el(
        &[0xae],
        &[
            el(&[0xd7], &[1]),
            el(&[0x83], &[2]),
            el(&[0x86], b"A_OPUS"),
            el(&[0x63, 0xa2], &opus_head),
            el(&[0xe1], &[el(&[0xb5], &48_000.0f32.to_be_bytes()), el(&[0x9f], &[6])].concat()),
        ]
        .concat(),
    );
    let tracks = el(&[0x16, 0x54, 0xae, 0x6b], &te);
    let blk = el(&[0xa3], &[0x81, 0x00, 0x00, 0x80, 0xf8, 0xff, 0xfe]);
    let cl = el(&[0x1f, 0x43, 0xb6, 0x75], &[el(&[0xe7], &[0]), blk].concat());
    let seg = [&[0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff][..], &tracks, &cl].concat();
    let mkv = dir.join("surround.webm");
    std::fs::write(&mkv, [&ebml[..], &seg].concat()).unwrap();

    // 1. `audio` must return a structured `unsupported` JSON error, never silently clamp to 2 ch.
    let (code, so, se, _) = run_timed(&["audio", s(&mkv), "--json"], &[], 10.0);
    assert_eq!(code, Some(1), "{so} {se}");
    let v: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("{e}: {so:?}"));
    assert_eq!(v["unsupported"]["kind"].as_str(), Some("audio"), "{v}");
    assert!(v["unsupported"]["detected"].as_str().is_some_and(|d| d.contains("multichannel opus")), "{v}");

    // 2. `mux` must refuse instead of writing an invalid family-0 MP4 Opus header.
    let mux_out = dir.join("muxed.mp4");
    let (code, so, se, _) = run_timed(&["mux", s(&base_mp4().0), "--audio", s(&mkv), "-o", s(&mux_out), "--json"], &[], 10.0);
    assert_eq!(code, Some(1), "{so} {se}");
    let v: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("{e}: {so:?}"));
    assert_eq!(v["unsupported"]["kind"].as_str(), Some("audio"), "{v}");
    assert!(!mux_out.exists(), "mux wrote an invalid multichannel Opus MP4");
}

#[test]
fn pre_cleanup_never_follows_valid_json_manifest_or_png_symlinks() {
    let dir = t("cleanup_sym");
    let v = &base_mp4().0;

    // Valid JSON target pointing at unrelated PNGs sitting in the output directory.
    let evil_json = dir.join("evil.json");
    std::fs::write(&evil_json, r#"{"images":[{"file":"keep_me.png"}],"sheets":[{"file":"keep_sheet.png"}]}"#).unwrap();

    // 1. `analyze`: symlinked manifest.json -> evil.json must NOT unlink keep_me.png or keep_sheet.png.
    let an_out = dir.join("an_out");
    std::fs::create_dir_all(&an_out).unwrap();
    let keep_img = an_out.join("keep_me.png");
    let keep_sheet = an_out.join("keep_sheet.png");
    std::fs::write(&keep_img, b"keep-img").unwrap();
    std::fs::write(&keep_sheet, b"keep-sheet").unwrap();
    std::os::unix::fs::symlink(&evil_json, an_out.join("manifest.json")).unwrap();
    let _ = json(&["analyze", s(v), "--out", s(&an_out), "--json"]);
    assert_eq!(std::fs::read(&keep_img).unwrap(), b"keep-img", "analyze unlinked PNG via symlinked manifest.json");
    assert_eq!(std::fs::read(&keep_sheet).unwrap(), b"keep-sheet", "analyze unlinked sheet PNG via symlinked manifest.json");

    // 2. `inspect`: symlinked inspect.json -> evil.json must NOT unlink keep_me.png.
    let in_out = dir.join("in_out");
    std::fs::create_dir_all(&in_out).unwrap();
    let keep_in = in_out.join("keep_me.png");
    std::fs::write(&keep_in, b"keep-in").unwrap();
    std::os::unix::fs::symlink(&evil_json, in_out.join("inspect.json")).unwrap();
    let _ = json(&["inspect", s(v), "--at", "0.5", "--out", s(&in_out), "--json"]);
    assert_eq!(std::fs::read(&keep_in).unwrap(), b"keep-in", "inspect unlinked PNG via symlinked inspect.json");

    // 3. Regular manifest.json listing a symlinked PNG inside out_dir must NOT unlink the symlink or target.
    let sym_out = dir.join("sym_png_out");
    std::fs::create_dir_all(&sym_out).unwrap();
    let outside = dir.join("outside.png");
    std::fs::write(&outside, b"outside").unwrap();
    let link_png = sym_out.join("linked.png");
    std::os::unix::fs::symlink(&outside, &link_png).unwrap();
    std::fs::write(sym_out.join("manifest.json"), r#"{"images":[{"file":"linked.png"}],"sheets":[]}"#).unwrap();
    let _ = json(&["analyze", s(v), "--out", s(&sym_out), "--json"]);
    assert!(std::fs::symlink_metadata(&link_png).is_ok(), "clean_previous removed a symlinked PNG");
    assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
}

#[test]
fn mkv_overfull_container_children_cap_fails_fast() {
    fn vint(n: usize) -> Vec<u8> {
        for l in 1..=8usize {
            if n < (1 << (7 * l)) - 1 {
                return ((1u64 << (7 * l)) | n as u64).to_be_bytes()[8 - l..].to_vec();
            }
        }
        unreachable!()
    }
    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        [id, &vint(body.len()), body].concat()
    }
    let dir = t("mkv_children");
    let ebml = el(&[0x1a, 0x45, 0xdf, 0xa3], &el(&[0x42, 0x82], b"matroska"));
    // 10,000 2-byte Void elements (0xEC 0x80) inside Tracks: only 20 KB on disk, must hit
    // MAX_CHILDREN (4,096) before allocating the full child vector.
    let mut body = Vec::with_capacity(20_000);
    for _ in 0..10_000 {
        body.extend_from_slice(&[0xec, 0x80]);
    }
    let tracks = el(&[0x16, 0x54, 0xae, 0x6b], &body);
    let seg = [&[0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff][..], &tracks].concat();
    let p = dir.join("void_bomb.mkv");
    std::fs::write(&p, [&ebml[..], &seg].concat()).unwrap();
    let (code, so, se, secs) = run_timed(&["info", s(&p), "--json"], &[], 10.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(secs < 2.0 && so.contains("overfull container"), "{so} ({secs:.2} s)");
}

#[test]
fn large_pcm_u8_packet_is_chunked_before_mapper_cap() {
    let dir = t("pcm_chunk");
    // Single 1 MiB unsigned 8-bit PCM packet (1 kHz mono = 1,048 s, 16 chunks of 65,536 frames)
    // with an out-of-order edit list playing second 500..501 then second 0..1. Chunked PCM
    // decoding triggers Mapper's 60 s held cap on the first chunk without expanding the whole
    // packet to f32 first.
    let n_bytes = 1024 * 1024usize;
    let pkt = vec![128u8; n_bytes];
    let entry = retina::media::mux::audio_entry(b"raw ", 1, 1_000, 8, &[]);
    let track = retina::media::mux::OutTrack {
        kind: retina::media::mp4::Kind::Audio,
        timescale: 1_000,
        entry,
        samples: vec![retina::media::mux::OutSample {
            src: retina::media::mux::Src::Mem(pkt),
            size: n_bytes as u32,
            duration: n_bytes as u32,
            cto: 0,
            sync: true,
        }],
        edits: vec![(ms(1000), 500 * 1_000), (ms(1000), 0)],
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    };
    let p = dir.join("big_pcm_ooo.mp4");
    retina::media::mux::write(&p, &[track], &[]).unwrap();
    let (code, so, se, secs) = run_timed(&["audio", s(&p), "--json"], &[], 10.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(secs < 2.0 && so.contains("out of order"), "{so} ({secs:.2} s)");
}

#[test]
fn h264_writer_enforces_encoded_byte_cap() {
    let (w, h) = (160, 120);
    let mut enc = retina::media::encode::H264Writer::new(w, h, 10.0, &retina::media::encode::EncodeOpts { qp: 10, keyint: 1, screen: false, bt709: false })
        .unwrap()
        .with_max_bytes(4096);
    let mut img = retina::util::Rgb::new(w, h);
    let mut hit = None;
    for f in 0..30 {
        bar(f, &mut img);
        if let Err(e) = enc.push_rgb(&img) {
            hit = Some(e.to_string());
            break;
        }
    }
    let err = hit.expect("expected H264Writer to enforce max_encoded_bytes");
    assert!(err.contains("exceeded") && err.contains("in memory"), "{err}");
}

#[test]
fn gif_fps_above_50_is_refused() {
    let dir = t("gif_fps");
    let src = s(&base_mp4().0);

    // 60 fps GIF must be refused cleanly with a structured error.
    let bad = dir.join("out_60.gif");
    let (code, so, se, _) = run_timed(&["convert", src, "--fps", "60", "-o", s(&bad), "--json"], &[], 10.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(!bad.exists(), "60 fps GIF should not be written");
    let e: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("{e}: {so:?}"));
    assert!(e["error"].as_str().is_some_and(|m| m.contains("--fps") && m.contains("50")), "{e}");

    // 50 fps GIF (20 ms exact delay) succeeds.
    let ok_gif = dir.join("out_50.gif");
    let m = json(&["convert", src, "--fps", "50", "-o", s(&ok_gif), "--json"]);
    assert_eq!(m["fps"].as_f64(), Some(50.0), "{m}");
    assert!(ok_gif.exists());

    // 60 fps MP4 still succeeds (MP4 cap stays at 240 fps).
    let ok_mp4 = dir.join("out_60.mp4");
    let m = json(&["convert", src, "--fps", "60", "-o", s(&ok_mp4), "--json"]);
    assert_eq!(m["fps"].as_f64(), Some(60.0), "{m}");
    assert!(ok_mp4.exists());
}

// ---- `trim` edit-list bounds, edit-list cost, MP4 index caps, Opus output gain ----

#[test]
fn trim_never_shows_a_frame_past_end_across_an_edit_boundary() {
    let dir = t("trim_end");
    let (w, h) = (160, 64);
    let mut enc =
        retina::media::encode::H264Writer::new(w, h, 10.0, &retina::media::encode::EncodeOpts { qp: 16, keyint: 5, screen: false, bt709: false }).unwrap();
    let mut img = retina::util::Rgb::new(w, h);
    let mut pictures = vec![];
    for f in 0..20 {
        bar(f, &mut img);
        pictures.push(img.luma());
        enc.push_rgb(&img).unwrap();
    }
    let mut vt = enc.into_track().unwrap();
    // 10 fps. The first edit shows 50 ms of media from 1.2 s (frame 12, whose key frame is
    // frame 10); the second edit then shows the media from 0 s (frame 0 on).
    let ts = vt.timescale as i64;
    vt.edits = vec![(ms(50), 12 * ts / 10), (ms(1000), 0)];
    let src = dir.join("two_edits.mp4");
    retina::media::mux::write(&src, &[vt], &[]).unwrap();

    // `--end 0.04` selects frame 12 only. Frames 10 and 11 are decoder pre-roll;
    // the output must not show them (or anything else) after frame 12.
    let out = dir.join("cut.mp4");
    let r = json(&["trim", s(&src), "--start", "0", "--end", "0.04", "-o", s(&out), "--json"]);
    assert_eq!(r["frames"].as_u64(), Some(1), "{r}");
    assert_eq!(r["hidden_lead_frames"].as_u64(), Some(0), "{r}");
    assert!(r["end_s"].as_f64().is_some_and(|e| e <= 0.04 + 1e-9), "{r}");
    let got: Vec<usize> = frames_luma(&out).iter().map(|f| which(f, &pictures)).collect();
    assert_eq!(got, vec![12], "the cut shows frames past --end");

    // Without `--end`, the same frame lasts only as long as the source's edit shows it (50 ms),
    // then the source's second edit continues with frames 0.. as in the source.
    let whole = dir.join("whole.mp4");
    let r = json(&["trim", s(&src), "--start", "0", "-o", s(&whole), "--json"]);
    let got: Vec<usize> = frames_luma(&whole).iter().map(|f| which(f, &pictures)).collect();
    assert_eq!(got, std::iter::once(12).chain(0..10).collect::<Vec<_>>(), "{r}");
}

#[test]
fn trim_with_tens_of_thousands_of_edits_is_not_quadratic() {
    let dir = t("edit_cost");
    let mut enc =
        retina::media::encode::H264Writer::new(16, 16, 25.0, &retina::media::encode::EncodeOpts { qp: 30, keyint: 1, screen: false, bt709: false }).unwrap();
    enc.push_rgb(&retina::util::Rgb::new(16, 16)).unwrap();
    let mut vt = enc.into_track().unwrap();
    let one = dir.join("one.mp4");
    retina::media::mux::write(&one, std::slice::from_ref(&vt), &[]).unwrap();
    let m = retina::media::mp4::Mp4::open(&one).unwrap();
    let idr = &m.tracks[0].samples[0];
    // 600,000 key frames of 40 ms (all the same frame, copied from `one.mp4`, so the test
    // process holds no per-frame allocation), shown by 60,000 back-to-back edits of 10 frames.
    const FRAMES: usize = 600_000;
    const EDITS: usize = 60_000;
    let src = dir.join("many_edits.mp4");
    vt.timescale = 1000;
    vt.samples = (0..FRAMES)
        .map(|_| retina::media::mux::OutSample { src: retina::media::mux::Src::File(0, idr.offset), size: idr.size, duration: 40, cto: 0, sync: true })
        .collect();
    let per = (FRAMES / EDITS) as i64 * 40;
    vt.edits = (0..EDITS as i64).map(|i| (ms(per as u64), i * per)).collect();
    retina::media::mux::write(&src, &[vt], &[&m]).unwrap();

    // One scan of every copied frame per edit would be 36 billion checks; a binary
    // search per edit is milliseconds.
    let out = dir.join("cut.mp4");
    let (code, so, se, secs) = run_timed(&["trim", s(&src), "--start", "1", "--end", "23999", "-o", s(&out), "--json"], &[], 60.0);
    assert_eq!(code, Some(0), "{so} {se} ({secs:.2} s)");
    let r: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("{e}: {so:?}"));
    assert_eq!(r["frames"].as_u64(), Some(((23999 - 1) * 25) as u64), "{r}");
    assert!(secs < 5.0, "trim over {EDITS} edits and {FRAMES} frames took {secs:.2} s");
}

#[test]
fn mp4_empty_fragments_and_sample_descriptions_are_capped() {
    fn full(typ: &[u8; 4], v: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let vf = ((v as u32) << 24) | (flags & 0xFF_FFFF);
        bx(typ, &[&vf.to_be_bytes()[..], body].concat())
    }
    let dir = t("mp4_caps");

    // 1. Over a million empty `moof` boxes (8 bytes each): each one used to cost a heap record
    //    and nothing against the index limit. Refused, quickly.
    let mut b = base_mp4().1.clone();
    let n = retina::media::mp4::MAX_FRAGMENTS + 10;
    b.reserve(n * 8);
    for _ in 0..n {
        b.extend_from_slice(&bx(b"moof", &[]));
    }
    let moofs = dir.join("empty_moofs.mp4");
    std::fs::write(&moofs, &b).unwrap();
    let (code, so, se, secs) = run_timed(&["info", s(&moofs), "--json"], &[], 20.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(so.contains("movie fragments"), "{so}");
    assert!(secs < 5.0, "{secs:.2} s");

    // 2. A `stsd` with more sample descriptions than any real file: refused before an owned
    //    entry is built for each one.
    let mut tkhd = vec![0u8; 8];
    tkhd.extend_from_slice(&1u32.to_be_bytes());
    tkhd.extend_from_slice(&[0u8; 72]);
    let mut mdhd = vec![0u8; 8];
    mdhd.extend_from_slice(&1000u32.to_be_bytes());
    mdhd.extend_from_slice(&[0u8; 8]);
    let hdlr = full(b"hdlr", 0, 0, &[&[0u8; 4][..], b"soun", &[0u8; 13]].concat());
    let count = retina::media::mp4::MAX_STSD_ENTRIES + 1;
    let mut stsd_body = (count as u32).to_be_bytes().to_vec();
    for _ in 0..count {
        stsd_body.extend(bx(b"mp4a", &[0u8; 28]));
    }
    let stbl = bx(b"stbl", &full(b"stsd", 0, 0, &stsd_body));
    let trak = bx(b"trak", &[full(b"tkhd", 0, 3, &tkhd), bx(b"mdia", &[full(b"mdhd", 0, 0, &mdhd), hdlr, bx(b"minf", &stbl)].concat())].concat());
    let mvhd = full(b"mvhd", 0, 0, &[&[0u8; 8][..], &1000u32.to_be_bytes(), &[0u8; 84]].concat());
    let ftyp = bx(b"ftyp", b"isom\x00\x00\x02\x00isom");
    let stsd_file = dir.join("many_entries.mp4");
    std::fs::write(&stsd_file, [&ftyp[..], &bx(b"moov", &[mvhd, trak].concat())].concat()).unwrap();
    let (code, so, se, _) = run_timed(&["info", s(&stsd_file), "--json"], &[], 10.0);
    assert_eq!(code, Some(1), "{so} {se}");
    assert!(so.contains("sample descriptions"), "{so}");
}

#[test]
fn opus_output_gain_is_applied_in_containers_and_ogg() {
    // Ogg's CRC-32: polynomial 0x04C11DB7, not reflected, initial value 0.
    fn ogg_crc(b: &[u8]) -> u32 {
        let mut c = 0u32;
        for &x in b {
            c ^= (x as u32) << 24;
            for _ in 0..8 {
                c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
            }
        }
        c
    }
    // One Ogg page holding one packet.
    fn page(flags: u8, granule: i64, seq: u32, pkt: &[u8]) -> Vec<u8> {
        let mut lacing = vec![255u8; pkt.len() / 255];
        lacing.push((pkt.len() % 255) as u8);
        let mut p = b"OggS".to_vec();
        p.push(0);
        p.push(flags);
        p.extend_from_slice(&granule.to_le_bytes());
        p.extend_from_slice(&0x5245_5449u32.to_le_bytes());
        p.extend_from_slice(&seq.to_le_bytes());
        p.extend_from_slice(&[0; 4]);
        p.push(lacing.len() as u8);
        p.extend_from_slice(&lacing);
        p.extend_from_slice(pkt);
        let crc = ogg_crc(&p);
        p[22..26].copy_from_slice(&crc.to_le_bytes());
        p
    }
    fn peak(path: &Path) -> f64 {
        let a = json(&["audio", s(path), "--json"]);
        a["audio"]["peak_db"].as_f64().unwrap_or_else(|| panic!("no peak_db: {a}"))
    }
    let dir = t("opus_gain");
    // A -20 dBFS tone, encoded to Opus.
    let pcm = sound(1.0, |t| sine(t, 440.0, 0.1));
    let track = retina::media::audio::opus_track(&pcm, 128_000).unwrap();
    let packets: Vec<Vec<u8>> = track
        .samples
        .iter()
        .map(|x| match &x.src {
            retina::media::mux::Src::Mem(b) => b.clone(),
            _ => panic!("expected in-memory Opus packets"),
        })
        .collect();
    let dops = track.entry.windows(4).position(|w| w == b"dOps").unwrap() + 4;
    let preskip = u16::from_be_bytes([track.entry[dops + 2], track.entry[dops + 3]]);

    let mut peaks = vec![];
    for gain_db in [0i16, 18, -40] {
        let q8 = gain_db * 256;
        // MP4: the gain in `dOps` (big endian).
        let mut t2 = retina::media::audio::opus_track(&pcm, 128_000).unwrap();
        t2.entry[dops + 8..dops + 10].copy_from_slice(&q8.to_be_bytes());
        let mp4 = dir.join(format!("gain{gain_db}.mp4"));
        retina::media::mux::write(&mp4, &[t2], &[]).unwrap();

        // Ogg: the gain in `OpusHead` (little endian).
        let mut head = b"OpusHead".to_vec();
        head.extend_from_slice(&[1, 1]);
        head.extend_from_slice(&preskip.to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&q8.to_le_bytes());
        head.push(0);
        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&6u32.to_le_bytes());
        tags.extend_from_slice(b"retina");
        tags.extend_from_slice(&0u32.to_le_bytes());
        let mut ogg = page(2, 0, 0, &head);
        ogg.extend(page(0, 0, 1, &tags));
        for (i, p) in packets.iter().enumerate() {
            let last = i + 1 == packets.len();
            let granule = (preskip as i64 + 48_000).min(preskip as i64 + 960 * (i as i64 + 1));
            ogg.extend(page(if last { 4 } else { 0 }, granule, i as u32 + 2, p));
        }
        let ogg_path = dir.join(format!("gain{gain_db}.opus"));
        std::fs::write(&ogg_path, &ogg).unwrap();

        // WebM: the committed fixture with the gain patched into its `OpusHead`.
        let mut webm = std::fs::read(fixture("vp9_opus_ts0.1.webm")).unwrap();
        let at = webm.windows(8).position(|w| w == b"OpusHead").expect("OpusHead in the fixture") + 16;
        webm[at..at + 2].copy_from_slice(&q8.to_le_bytes());
        let webm_path = dir.join(format!("gain{gain_db}.webm"));
        std::fs::write(&webm_path, &webm).unwrap();

        peaks.push((gain_db, peak(&mp4), peak(&ogg_path), peak(&webm_path)));
    }
    let (_, mp4_0, ogg_0, webm_0) = peaks[0];
    assert!((mp4_0 + 20.0).abs() < 1.0 && (ogg_0 + 20.0).abs() < 1.0, "{peaks:?}");
    for &(gain_db, mp4, ogg, webm) in &peaks[1..] {
        let g = gain_db as f64;
        assert!((mp4 - mp4_0 - g).abs() < 0.3, "MP4 (dOps) gain {g} dB not applied: {peaks:?}");
        assert!((ogg - ogg_0 - g).abs() < 0.3, "Ogg (OpusHead) gain {g} dB not applied: {peaks:?}");
        assert!((webm - webm_0 - g).abs() < 0.3, "WebM (OpusHead) gain {g} dB not applied: {peaks:?}");
    }
}

// ---- cross-GOP edit-list order, `H264Writer` plane sizes, Opus encoder delay ----

#[test]
fn reordered_edit_lists_stream_frames_in_presentation_order_with_any_thread_count() {
    let dir = t("reorder");
    let (w, h) = (160, 64);
    // 10 fps, a key frame every 10 frames. Shown content: frames 0..10 move, 10..45 are black
    // (3.5 s of black in the middle: a `qa` FAIL), 45..60 move.
    let draw = |f: u32, img: &mut retina::util::Rgb| {
        if (10..45).contains(&f) {
            let (w, h) = (img.w, img.h);
            fill(img, 0, 0, w, h, [0, 0, 0]);
        } else {
            bar(f, img);
        }
    };
    let opts = retina::media::encode::EncodeOpts { qp: 16, keyint: 10, screen: false, bt709: false };
    let mut pictures = vec![];
    let mut img = retina::util::Rgb::new(w, h);
    for f in 0..60 {
        draw(f, &mut img);
        pictures.push(img.luma());
    }
    let encode = |order: &[u32], edits: Vec<(u64, i64)>, path: &Path| {
        let mut enc = retina::media::encode::H264Writer::new(w, h, 10.0, &opts).unwrap();
        let mut img = retina::util::Rgb::new(w, h);
        for &f in order {
            draw(f, &mut img);
            enc.push_rgb(&img).unwrap();
        }
        let mut vt = enc.into_track().unwrap();
        let ts = vt.timescale as i64;
        vt.edits = edits.into_iter().map(|(millis, media_tenths)| (ms(millis), media_tenths * ts / 10)).collect();
        retina::media::mux::write(path, &[vt], &[]).unwrap();
    };
    // The same pictures stored in display order, and stored as frames 0..10, 30..60, 10..30
    // (whole GOPs) with an edit list that shows them as 0..10, 10..30, 30..60. Decoding GOPs in
    // stored order splits the black run into 1.5 s and 2.0 s (no FAIL).
    let plain = dir.join("plain.mp4");
    encode(&(0..60).collect::<Vec<_>>(), vec![], &plain);
    let reordered = dir.join("reordered.mp4");
    let stored: Vec<u32> = (0..10).chain(30..60).chain(10..30).collect();
    encode(&stored, vec![(1000, 0), (2000, 40), (3000, 10)], &reordered);
    let expect: Vec<usize> = (0..60).map(|k| which(&pictures[k], &pictures)).collect();
    for (name, p) in [("plain", &plain), ("reordered", &reordered)] {
        let got: Vec<usize> = frames_luma(p).iter().map(|f| which(f, &pictures)).collect();
        assert_eq!(got, expect, "{name}: the display timeline is not frames 0..60");
    }

    let qa = |p: &Path, threads: &str| {
        let (code, so, se, _) = run_timed(&["qa", s(p), "--no-audio", "--json"], &[("RETINA_THREADS", threads)], 60.0);
        let v: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("{e}: {so} {se}"));
        let issues: Vec<(String, String, f64, f64)> = v["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i["severity"].as_str().unwrap().to_string(),
                    i["kind"].as_str().unwrap().to_string(),
                    i["start_s"].as_f64().unwrap(),
                    i["end_s"].as_f64().unwrap(),
                )
            })
            .collect();
        (code, v["status"].as_str().unwrap().to_string(), issues, v["video"]["frames_decoded"].as_u64())
    };
    let reference = qa(&plain, "1");
    assert_eq!(reference.0, Some(3), "{reference:?}");
    assert_eq!(reference.1, "FAIL", "{reference:?}");
    assert!(reference.2.iter().any(|i| i.0 == "fail" && i.1 == "black_gap" && (i.2 - 1.0).abs() < 1e-6 && (i.3 - 4.5).abs() < 1e-6), "{reference:?}");
    assert_eq!(reference.3, Some(60), "{reference:?}");
    for threads in ["1", "4"] {
        assert_eq!(qa(&plain, threads), reference, "plain, {threads} threads");
        assert_eq!(qa(&reordered, threads), reference, "reordered, {threads} threads");
    }

    // `convert` streams the frames into the encoder: the output must hold them in display order.
    for threads in ["1", "4"] {
        let out = dir.join(format!("converted_{threads}.mp4"));
        let (code, so, se, _) = run_timed(&["convert", s(&reordered), "-o", s(&out), "--json"], &[("RETINA_THREADS", threads)], 60.0);
        assert_eq!(code, Some(0), "convert with {threads} threads: {so} {se}");
        let got: Vec<usize> = frames_luma(&out).iter().map(|f| which(f, &pictures)).collect();
        assert_eq!(got, expect, "convert with {threads} threads put the frames out of order");
    }
}

#[test]
fn h264_writer_refuses_undersized_planes_before_the_native_encoder() {
    use retina::media::encode::{EncodeOpts, H264Writer};
    use retina::media::frame::Yuv;
    let (w, h) = (64, 48);
    let mut enc = H264Writer::new(w, h, 10.0, &EncodeOpts { qp: 24, keyint: 10, screen: false, bt709: false }).unwrap();
    let full = Yuv::new(w, h);
    let cases: [(&str, Box<dyn Fn(&mut Yuv)>); 5] = [
        ("Y", Box::new(|y: &mut Yuv| y.y.truncate(w * h - 1))),
        ("U", Box::new(|y: &mut Yuv| y.u.truncate(w * h / 4 - 1))),
        ("V", Box::new(|y: &mut Yuv| y.v.truncate(w * h / 8))),
        ("all", Box::new(|y: &mut Yuv| *y = Yuv { w, h, y: vec![], u: vec![], v: vec![] })),
        ("huge", Box::new(|y: &mut Yuv| (y.w, y.h) = (usize::MAX, 2))),
    ];
    for (k, (what, damage)) in cases.iter().enumerate() {
        let mut y = full.clone();
        damage(&mut y);
        let e = enc.push_at(&y, k as f64 * 0.1).expect_err(what).to_string();
        if *what == "huge" {
            assert!(e.contains("the stream is"), "{what}: {e}");
        } else {
            assert!(e.contains("too small"), "{what}: {e}");
        }
    }
    assert_eq!(enc.frames(), 0);
    // A whole picture still encodes after the refusals.
    enc.push_at(&full, 1.0).unwrap();
    assert_eq!(enc.frames(), 1);
    assert!(enc.into_track().is_ok());
}

#[test]
fn opus_encoding_keeps_the_timing_and_the_end_of_the_sound() {
    let dir = t("opus_delay");
    // 1 s of silence with a click at sample 4,800 (0.1 s) and a -3 dBFS 1 kHz tone in the last
    // 5 ms (240 samples), mono and stereo.
    let n = 48_000usize;
    let at = |i: usize| -> f32 {
        if (4_800..4_803).contains(&i) {
            0.9
        } else if i >= n - 240 {
            0.7 * (2.0 * std::f64::consts::PI * 1_000.0 * i as f64 / 48_000.0).sin() as f32
        } else {
            0.0
        }
    };
    for channels in [1usize, 2] {
        let samples: Vec<f32> = (0..n).flat_map(|i| std::iter::repeat_n(at(i), channels)).collect();
        let pcm = retina::media::audio::Pcm { channel_mask: 0, rate: 48_000, channels, samples, codec: "pcm".into() };
        let track = retina::media::audio::opus_track(&pcm, 128_000).unwrap();
        let dops = track.entry.windows(4).position(|w| w == b"dOps").unwrap() + 4;
        let preskip = u16::from_be_bytes([track.entry[dops + 2], track.entry[dops + 3]]);
        assert!(preskip > 0, "the encoder lookahead is not in dOps");
        assert_eq!(track.edits, vec![(ms(1000), preskip as i64)], "the edit list does not start at the pre-skip");
        let p = dir.join(format!("opus_{channels}.mp4"));
        retina::media::mux::write(&p, &[track], &[]).unwrap();

        let back = retina::media::audio::decode_file(&p).unwrap().unwrap();
        assert_eq!(back.rate, 48_000);
        let mono = back.mono();
        assert_eq!(mono.len(), n, "{channels} ch: decoded length");
        // The click comes back where it was (the old encoder shifted it by the lookahead).
        let peak = (0..n / 2).max_by(|&a, &b| mono[a].abs().total_cmp(&mono[b].abs())).unwrap();
        assert!(peak.abs_diff(4_801) <= 24, "{channels} ch: click at {peak}, expected 4,800..4,803 (pre-skip {preskip})");
        // The last 5 ms are kept (the old encoder lost the last lookahead samples).
        let tail = mono[n - 240..].iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(tail > 0.5, "{channels} ch: the final tone peaks at {tail}, expected about 0.7");
        let before = mono[n - 2_400..n - 480].iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(before < 0.05, "{channels} ch: sound before the final tone: {before}");
    }
}

// ---- edit lists that reorder the frames inside a GOP ----

/// Frame `f` as 16 vertical stripes, black or white: its number in binary.
fn stripes(f: u32, img: &mut retina::util::Rgb) {
    let (w, h) = (img.w, img.h);
    for b in 0..16 {
        fill(img, b * w / 16, 0, w / 16, h, if f >> b & 1 == 1 { [235; 3] } else { [20; 3] });
    }
}

/// The frame number `stripes` drew, read from the middle row of a luma plane.
fn stripe_id(y: &[u8], stride: usize, w: usize, h: usize) -> u32 {
    (0..16).map(|b| ((y[h / 2 * stride + b * w / 16 + w / 32] > 128) as u32) << b).sum()
}

#[test]
fn edit_lists_that_reorder_frames_inside_a_gop_decode_each_gop_once() {
    use retina::media::decode::Video;
    let dir = t("intra_gop");
    let (w, h, fps) = (64usize, 48usize, 50u32);
    // `frames` pictures with a key frame every `keyint` (0: only the first), shown one by one
    // in the order `shown` by an edit list of one 20 ms edit per frame.
    let build = |name: &str, frames: u32, keyint: u32, shown: &[u32]| -> PathBuf {
        let opts = retina::media::encode::EncodeOpts { qp: 16, keyint, screen: false, bt709: false };
        let mut enc = retina::media::encode::H264Writer::new(w, h, fps as f64, &opts).unwrap();
        let mut img = retina::util::Rgb::new(w, h);
        for f in 0..frames {
            stripes(f, &mut img);
            enc.push_rgb(&img).unwrap();
        }
        let mut vt = enc.into_track().unwrap();
        let ts = vt.timescale as i64;
        vt.edits = shown.iter().map(|&f| (ms(1000) / fps as u64, f as i64 * ts / fps as i64)).collect();
        let path = dir.join(name);
        retina::media::mux::write(&path, &[vt], &[]).unwrap();
        path
    };
    // The frame numbers `Video::decode` delivers, in the order it delivers them, when a mapped
    // frame is said to take `frame_bytes`.
    let decoded = |p: &Path, frame_bytes: usize| -> anyhow::Result<Vec<u32>> {
        let v = Video::open(p)?;
        let all: Vec<usize> = (0..v.frames()).collect();
        let mut got = vec![];
        let mut at = vec![];
        let n = v.decode(&all, frame_bytes, |_, p| stripe_id(p.y, p.sy, p.w, p.h), |d, id| (at.push(d), got.push(id)).1)?;
        assert_eq!(n, got.len());
        assert!(at.windows(2).all(|x| x[0] < x[1]), "{}: display indices are not ascending", p.display());
        Ok(got)
    };
    let key_frames = |p: &Path| Video::open(p).unwrap().key.iter().filter(|k| **k).count();

    // One GOP of 300 frames shown backwards by 300 edits.
    let backwards: Vec<u32> = (0..300).rev().collect();
    let reversed = build("reversed_300.mp4", 300, 0, &backwards);
    assert_eq!(key_frames(&reversed), 1);
    assert_eq!(decoded(&reversed, w * h * 3).unwrap(), backwards);
    // `convert` streams them into the encoder in the same order, with any thread count.
    for threads in ["1", "2", "4", "16"] {
        let out = dir.join(format!("converted_{threads}.mp4"));
        let (code, so, se, _) = run_timed(&["convert", s(&reversed), "-o", s(&out), "--json"], &[("RETINA_THREADS", threads)], 60.0);
        assert_eq!(code, Some(0), "convert with {threads} threads: {so} {se}");
        assert_eq!(decoded(&out, w * h * 3).unwrap(), backwards, "convert with {threads} threads put the frames out of order");
    }
    // Two GOPs of 150 frames shown in turns (0, 150, 1, 151, ...), neighbours swapped inside one
    // GOP (1, 0, 3, 2, ...), and 30 GOPs of 10 frames all backwards.
    let turns: Vec<u32> = (0..150).flat_map(|k| [k, 150 + k]).collect();
    assert_eq!(decoded(&build("turns.mp4", 300, 150, &turns), w * h * 3).unwrap(), turns);
    let swapped: Vec<u32> = (0..150).flat_map(|k| [2 * k + 1, 2 * k]).collect();
    assert_eq!(decoded(&build("swapped.mp4", 300, 0, &swapped), w * h * 3).unwrap(), swapped);
    assert_eq!(decoded(&build("gops_backwards.mp4", 300, 10, &backwards), w * h * 3).unwrap(), backwards);

    // Frames too large to hold 300 of them (750 MB are held at most: 50 frames of 15 MB) are
    // decoded by six runs, in the same order; when no frame can be held, 300 runs would decode
    // 45,150 samples for 300 frames, which is refused.
    assert_eq!(decoded(&reversed, 15_000_000).unwrap(), backwards);
    let e = decoded(&reversed, 750_000_000).map(|v| v.len()).expect_err("150 times the work of a single pass").to_string();
    assert!(e.contains("45150 sample decodes") && e.contains("limit of 2400"), "{e}");

    // One GOP of 60,000 frames shown backwards by 60,000 edits (the edit list may hold 65,536):
    // a decoder run per edit, each from the key frame, would decode 1,800,030,000 samples.
    const FRAMES: u32 = 60_000;
    let backwards: Vec<u32> = (0..FRAMES).rev().collect();
    let long = build("reversed_60000.mp4", FRAMES, 0, &backwards);
    assert_eq!(key_frames(&long), 1);
    let (code, so, se, secs) = run_timed(&["qa", s(&long), "--no-audio", "--json"], &[], 120.0);
    let v: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("{e}: {code:?} after {secs:.1} s: {so} {se}"));
    assert_eq!(v["video"]["frames_decoded"].as_u64(), Some(FRAMES as u64), "{v}");
    assert!(secs < 30.0, "qa of {FRAMES} frames shown backwards took {secs:.1} s");
    assert_eq!(decoded(&long, w * h * 3).unwrap(), backwards);
}
