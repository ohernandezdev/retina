//! Fixtures shared by the media and editing tests: small videos and sounds made with Retina's
//! own encoders, and helpers to run the binary. Nothing here calls an external program.
#![allow(dead_code)]

use retina::media::audio::{self, Pcm};
use retina::media::encode::{EncodeOpts, H264Writer};
use retina::util::Rgb;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub const BIN: &str = env!("CARGO_BIN_EXE_retina");

/// Linux: 8 GiB of private memory for this process and for every command it starts (they inherit
/// the limit), so a command that grows without end fails its test and not the computer.
pub fn bounded() {
    #[cfg(target_os = "linux")]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let lim = libc::rlimit { rlim_cur: 8 << 30, rlim_max: 8 << 30 };
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_DATA, &lim) }, 0, "setrlimit: {}", std::io::Error::last_os_error());
        });
    }
}

/// A fresh directory under `target/tmp`, never the system temp directory. Every test that runs a
/// command asks for one first, so this is where the memory limit is set.
pub fn tmp(group: &str, name: &str) -> PathBuf {
    bounded();
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(group).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

pub fn fill(img: &mut Rgb, x0: usize, y0: usize, w: usize, h: usize, c: [u8; 3]) {
    for y in y0..(y0 + h).min(img.h) {
        for x in x0..(x0 + w).min(img.w) {
            img.data[(y * img.w + x) * 3..(y * img.w + x) * 3 + 3].copy_from_slice(&c);
        }
    }
}

/// Mono 48 kHz sound from a function of time.
pub fn sound(seconds: f64, f: impl Fn(f64) -> f32) -> Pcm {
    let n = (seconds * 48_000.0).round() as usize;
    Pcm { channel_mask: 0, rate: 48_000, channels: 1, samples: (0..n).map(|i| f(i as f64 / 48_000.0)).collect(), codec: "pcm".into() }
}

pub fn sine(t: f64, hz: f64, amp: f32) -> f32 {
    amp * (2.0 * std::f64::consts::PI * hz * t).sin() as f32
}

/// Encode a video (key frame every second) with an optional sound, encoded to Opus.
pub fn encode_av(path: &Path, w: usize, h: usize, fps: u32, frames: u32, mut draw: impl FnMut(u32, &mut Rgb), audio: Option<&Pcm>) {
    let mut enc = H264Writer::new(w, h, fps as f64, &EncodeOpts { qp: 16, keyint: fps, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(w, h);
    for f in 0..frames {
        draw(f, &mut img);
        enc.push_rgb(&img).unwrap();
    }
    let extra = audio.map(|p| vec![audio::opus_track(p, 128_000).unwrap()]).unwrap_or_default();
    enc.finish(path, extra, &[]).unwrap();
}

/// A bar moving 4 px a frame over a grey background; frame `f` is recognisable by it.
pub fn bar(f: u32, img: &mut Rgb) {
    let (w, h) = (img.w, img.h);
    fill(img, 0, 0, w, h, [60, 64, 70]);
    fill(img, (f as usize * 4) % (w - 12), 0, 12, h, [235, 235, 235]);
}

pub fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().expect("run retina")
}

pub fn json(args: &[&str]) -> Value {
    let out = run(args);
    assert!(out.status.success(), "retina {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON ({e}): {}", String::from_utf8_lossy(&out.stdout)))
}

/// Run and parse stdout as JSON whatever the exit status; returns (status, json).
pub fn json_any(args: &[&str]) -> (Option<i32>, Value) {
    let out = run(args);
    let v = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON ({e}): {}", String::from_utf8_lossy(&out.stdout)));
    (out.status.code(), v)
}

/// Luma of every frame of a video, decoded by Retina at native size.
pub fn frames_luma(path: &Path) -> Vec<Vec<u8>> {
    let src = retina::video::probe(path).unwrap();
    let all: Vec<u32> = (0..src.frames() as u32).collect();
    retina::video::fetch_frames(&src, &all).unwrap().iter().map(|i| i.luma()).collect()
}

pub fn mean_diff(a: &[u8], b: &[u8]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as f64).sum::<f64>() / a.len().max(1) as f64
}

/// Which rendered picture of `bar` a decoded frame shows (index into `pictures`).
pub fn which(frame: &[u8], pictures: &[Vec<u8>]) -> usize {
    (0..pictures.len()).min_by(|&a, &b| mean_diff(frame, &pictures[a]).total_cmp(&mean_diff(frame, &pictures[b]))).unwrap()
}
