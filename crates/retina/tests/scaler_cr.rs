//! End to end checks of the exact 4:2:0 scaler (`ff::scaler_cr`) through the `retina` binary:
//!
//! - 90 synthetic vectors and a uniform-black frame, fed as rawvideo, against the MD5s
//!   FFmpeg 8.0.1 wrote;
//! - random sizes and kernels against the `ffmpeg` binary (when it is installed);
//! - real clips against `ffmpeg` (when the compat clip cache is present; set
//!   `RETINA_REQUIRE_CLIPS=1` to fail instead of skipping without them).

mod common;

use md5::Digest;
use retina::ff::scaler_cr::{plan, Algo};
use std::path::{Path, PathBuf};
use std::process::Command;

fn synthetic(w: usize, h: usize) -> Vec<u8> {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut b = Vec::with_capacity(w * h + 2 * cw * ch);
    for j in 0..h {
        for i in 0..w {
            b.push(((3 * i + 5 * j + 11 * ((i * j) % 7)) % 256) as u8);
        }
    }
    for j in 0..ch {
        for i in 0..cw {
            b.push(((2 * i + j) % 256) as u8);
        }
    }
    for j in 0..ch {
        for i in 0..cw {
            b.push((255 - i as i64 - 2 * j as i64).rem_euclid(256) as u8);
        }
    }
    b
}

fn md5_hex(b: &[u8]) -> String {
    md5::Md5::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

/// `prog -f rawvideo -pix_fmt yuv420p -s WxH -i file -vf scale=... -f rawvideo -pix_fmt yuv420p -`.
fn scale_raw(prog: &str, input: &Path, w: usize, h: usize, vf: &str) -> Vec<u8> {
    let s = format!("{w}x{h}");
    let args = [
        "-v",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        "-s",
        &s,
        "-i",
        input.to_str().unwrap(),
        "-vf",
        vf,
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        "-",
    ];
    let out = Command::new(prog).args(args).output().unwrap_or_else(|e| panic!("run {prog}: {e}"));
    assert!(out.status.success(), "{prog} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// The oracle (tests only; the product never runs it).
const FFMPEG: &str = "ffmpeg";

fn have_ffmpeg() -> bool {
    Command::new(FFMPEG).arg("-version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn spec_vectors() -> Vec<(usize, usize, usize, usize, String, String)> {
    let src = include_str!("../src/ff/scaler_cr/tests.rs");
    let mut v = Vec::new();
    for l in src.lines() {
        let l = l.trim();
        let Some(body) = l.strip_prefix('(').and_then(|x| x.strip_suffix("),")) else { continue };
        let f: Vec<&str> = body.split(", ").collect();
        if f.len() != 6 || f[0].parse::<usize>().is_err() {
            continue;
        }
        let n = |i: usize| f[i].parse::<usize>().unwrap();
        v.push((n(0), n(1), n(2), n(3), f[4].trim_matches('"').to_string(), f[5].trim_matches('"').to_string()));
    }
    v
}

#[test]
fn spec_vectors_through_the_cli() {
    let dir = common::tmp("scaler_cr", "vectors");
    let vectors = spec_vectors();
    assert_eq!(vectors.len(), 90);
    let mut bad = Vec::new();
    let mut last = (0, 0);
    let input = dir.join("in.yuv");
    for (sw, sh, dw, dh, flags, want) in &vectors {
        if (*sw, *sh) != last {
            std::fs::write(&input, synthetic(*sw, *sh)).unwrap();
            last = (*sw, *sh);
        }
        let got = md5_hex(&scale_raw(common::BIN, &input, *sw, *sh, &format!("scale={dw}:{dh}:flags={flags}")));
        if &got != want {
            bad.push(format!("{sw}x{sh} -> {dw}x{dh} {flags}: {got} != {want}"));
        }
    }
    // Uniform black, 4K to 160x90 bicubic.
    let (w, h) = (3840, 2160);
    let mut black = vec![16u8; w * h];
    black.resize(w * h * 3 / 2, 128);
    std::fs::write(&input, black).unwrap();
    let out = scale_raw(common::BIN, &input, w, h, "scale=160:90");
    if md5_hex(&out) != "d82ca20fe07457d0a6d2bb0e52dfb872" {
        bad.push("uniform black".into());
    }
    let mean = out[..160 * 90].iter().map(|&x| x as f64).sum::<f64>() / (160.0 * 90.0);
    assert!((mean - 15.0667).abs() < 1e-4, "black luma mean {mean}");
    assert!(bad.is_empty(), "{} vectors differ:\n{}", bad.len(), bad.join("\n"));
}

/// A small deterministic generator (xorshift64*), so a failure names a reproducible case.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + (self.next() % (hi - lo + 1) as u64) as usize
    }
}

#[test]
#[cfg_attr(not(target_arch = "x86_64"), ignore = "FFmpeg's scale writes other bytes off x86-64; the spec targets x86-64")]
fn random_sizes_against_ffmpeg() {
    if !have_ffmpeg() {
        eprintln!("SKIP: no ffmpeg on PATH");
        return;
    }
    let dir = common::tmp("scaler_cr", "random");
    let input = dir.join("in.yuv");
    let kernels = ["bicubic", "bilinear", "lanczos", "area", "neighbor"];
    let mut rng = Rng(0x5eed_c1ea_7700_0001);
    let mut bad = Vec::new();
    let (cases, mut exact, mut fallback) = (300, 0, 0);
    for case in 0..cases {
        // Source sizes from 1 to 700, destinations up to 4x larger or 20x smaller (well under
        // 256 taps for every kernel), odd and even, tiny ones included.
        let (sw, sh) = (rng.range(1, 700), rng.range(1, 400));
        let pick = |r: &mut Rng, s: usize| match r.range(0, 5) {
            0 => r.range(1, 4),
            1 => r.range(s.div_ceil(20), s),
            2 => r.range(s, s * 4),
            3 => s,
            _ => r.range(s.div_ceil(3).max(1), (s * 2).max(2)),
        };
        let (dw, dh) = (pick(&mut rng, sw), pick(&mut rng, sh));
        let k = kernels[rng.range(0, kernels.len() - 1)];
        let algo = [Algo::Bicubic, Algo::Bilinear, Algo::Lanczos, Algo::Area, Algo::Point][kernels.iter().position(|x| *x == k).unwrap()];
        // Out of scope (256 taps or more): Retina's other scaler answers, not byte-exact.
        if plan(sw, sh, dw, dh, algo, false).is_none() {
            fallback += 1;
            continue;
        }
        exact += 1;
        std::fs::write(&input, synthetic(sw, sh)).unwrap();
        let vf = format!("scale={dw}:{dh}:flags={k}");
        let want = scale_raw(FFMPEG, &input, sw, sh, &vf);
        let got = scale_raw(common::BIN, &input, sw, sh, &vf);
        if got != want {
            bad.push(format!("case {case}: {sw}x{sh} -> {dw}x{dh} {k}"));
        }
    }
    eprintln!("{exact} in-scope cases compared, {fallback} out of scope skipped");
    assert!(exact >= cases * 3 / 4, "too few in-scope cases: {exact}");
    assert!(bad.is_empty(), "{} of {exact} random cases differ from ffmpeg:\n{}", bad.len(), bad.join("\n"));
}

fn clip_dir() -> PathBuf {
    let cache = std::env::var("RETINA_COMPAT_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache/retina-compat"));
    cache.join("clips")
}

#[test]
#[cfg_attr(not(target_arch = "x86_64"), ignore = "FFmpeg's scale writes other bytes off x86-64; the spec targets x86-64")]
fn real_clips_against_ffmpeg() {
    let clips = [
        "h264_1080.mp4",
        "freeze_h264.mp4",
        "phone_rot90.mp4",
        "hevc_1080.mp4",
        "coast_black_tail.webm",
        "wildlife21_6s.webm",
        "Xx-5LK-nin8_6s.webm",
        // 10-bit AV1: the deep-source path (horizontal shift depth − 1, ordered dither).
        "traffic42_6s.webm",
    ];
    let dir = clip_dir();
    let missing: Vec<_> = clips.iter().filter(|c| !dir.join(c).exists()).collect();
    if !have_ffmpeg() || !missing.is_empty() {
        assert!(std::env::var("RETINA_REQUIRE_CLIPS").is_err(), "ffmpeg or clips missing in {}: {missing:?}", dir.display());
        eprintln!("SKIP: ffmpeg or clips missing in {}: {missing:?}", dir.display());
        return;
    }
    let scales = ["320:-2", "160:90", "iw*2:ih*2", "640:360:flags=lanczos", "480:-2:flags=area", "400:-2:flags=bilinear"];
    let mut bad = Vec::new();
    for c in clips {
        let path = dir.join(c);
        for s in scales {
            let run = |prog: &str| {
                let vf = format!("scale={s}");
                let args = ["-v", "error", "-i", path.to_str().unwrap(), "-vf", &vf, "-frames:v", "2", "-pix_fmt", "yuv420p", "-f", "rawvideo", "-"];
                let o = Command::new(prog).args(args).output().unwrap();
                assert!(o.status.success(), "{prog} {args:?}: {}", String::from_utf8_lossy(&o.stderr));
                o.stdout
            };
            let (want, got) = (run(FFMPEG), run(common::BIN));
            let ok = !want.is_empty() && want == got;
            eprintln!("{} {c} scale={s} ({} bytes)", if ok { "PASS" } else { "FAIL" }, want.len());
            if !ok {
                bad.push(format!("{c} scale={s}: {} vs {} bytes, md5 {} vs {}", got.len(), want.len(), md5_hex(&got), md5_hex(&want)));
            }
        }
    }
    assert!(bad.is_empty(), "{} clip cases differ:\n{}", bad.len(), bad.join("\n"));
}
