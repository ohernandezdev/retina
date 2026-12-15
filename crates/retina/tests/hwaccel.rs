//! FFmpeg's hardware decoding options on the FFmpeg-compatible command line. Every backend
//! hands out the same pictures (the hardware decoders are bit-exact), a machine without the GPU
//! or its driver decodes on the CPU, and `-retina_json` says which backend decoded and why
//! another one did not. CI machines have no GPU: there every row exercises the fallback.

mod common;

use common::*;
use std::process::Command;

/// Made once: the tests run on several threads.
fn clip() -> std::path::PathBuf {
    static P: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let p = tmp("hwaccel", "fixture").join("clip.mp4");
        encode_av(&p, 640, 360, 30, 45, bar, None);
        p
    })
    .clone()
}

/// The PNG of frame 20 and the `hwaccel` record of the run.
fn frame(hw: &str, extra: &[&str]) -> (Vec<u8>, serde_json::Value) {
    // A directory per call: the tests run at once and `tmp` empties the directory it gives.
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = tmp("hwaccel", &format!("out_{hw}_{}", N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let (png, js) = (dir.join("f.png"), dir.join("r.json"));
    let mut args = vec!["-hide_banner", "-v", "error", "-y", "-hwaccel", hw];
    args.extend_from_slice(extra);
    let c = clip();
    args.extend_from_slice(&["-i", s(&c), "-vf", "select=eq(n\\,20)", "-frames:v", "1", "-retina_json", s(&js), s(&png)]);
    let o = Command::new(BIN).args(&args).output().unwrap();
    assert!(o.status.success(), "-hwaccel {hw}: {}", String::from_utf8_lossy(&o.stderr));
    let j: serde_json::Value = serde_json::from_slice(&std::fs::read(&js).unwrap()).unwrap();
    (std::fs::read(&png).unwrap(), j["hwaccel"].clone())
}

#[test]
fn every_backend_gives_the_same_picture_and_says_which_decoded() {
    let (cpu, j) = frame("none", &[]);
    assert_eq!(j["used"], serde_json::json!([]), "{j}");
    // Forced backends decode on the GPU when there is one and fall back otherwise; the small
    // clip stays on the CPU under `auto` (under the work threshold, or, with 16 threads, because
    // the CPU decodes full-size H.264 faster), with a note.
    for (hw, extra) in [
        ("auto", &[][..]),
        ("cuda", &[][..]),
        ("vaapi", &[][..]),
        ("cuda", &["-hwaccel_device", "0", "-hwaccel_output_format", "cuda"][..]),
        ("videotoolbox", &[][..]),
    ] {
        let (png, j) = frame(hw, extra);
        assert_eq!(png, cpu, "-hwaccel {hw} {extra:?} gave another picture ({j})");
        let used: Vec<&str> = j["used"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        let notes = j["notes"].as_array().unwrap();
        match hw {
            "auto" => assert!(used.is_empty() && notes.iter().any(|n| n.as_str().unwrap().starts_with("auto: h264 decoded on the CPU")), "{j}"),
            _ => assert!(!used.is_empty() || !notes.is_empty(), "-hwaccel {hw}: neither used nor explained ({j})"),
        }
    }
}

#[test]
fn hwaccel_is_an_input_option_and_unknown_methods_fail() {
    let c = clip();
    let o = Command::new(BIN).args(["-hide_banner", "-v", "error", "-hwaccel", "frobnicate", "-i", s(&c), "-f", "null", "-"]).output().unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("Unrecognized hwaccel"), "{}", String::from_utf8_lossy(&o.stderr));
    let o = Command::new(BIN).args(["-hide_banner", "-v", "error", "-i", s(&c), "-hwaccel", "cuda", "-f", "null", "-"]).output().unwrap();
    assert!(!o.status.success(), "-hwaccel after -i applies to the output: FFmpeg refuses it");
    // Methods FFmpeg knows that this build does not have decode on the CPU, with a note.
    let (png, j) = frame("d3d11va", &[]);
    assert_eq!(png, frame("none", &[]).0);
    assert!(j["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("d3d11va")), "{j}");
    // VideoToolbox is one of them everywhere but on macOS.
    if !cfg!(target_os = "macos") {
        let (png, j) = frame("videotoolbox", &[]);
        assert_eq!(png, frame("none", &[]).0);
        assert!(j["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("videotoolbox")), "{j}");
    }
}

/// macOS: VideoToolbox decodes H.264 on the media engine, bit-exact with the CPU decoder, and
/// says so; codecs it has no decoder for (VP8 here) go to the CPU with a note. Every Mac Retina
/// runs on (Apple silicon, and Intel with macOS 10.13+) decodes H.264 in hardware.
#[cfg(all(target_os = "macos", feature = "hwdec"))]
#[test]
fn videotoolbox_decodes_h264_bit_exact_and_falls_back_for_vp8() {
    let c = clip();
    let md5 = |hw: &str, input: &std::path::Path| {
        let o =
            Command::new(BIN).args(["-hide_banner", "-v", "error", "-hwaccel", hw, "-i", s(input), "-map", "0:v:0", "-f", "framemd5", "-"]).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    };
    let (cpu, vt) = (md5("none", &c), md5("videotoolbox", &c));
    assert_eq!(cpu.lines().filter(|l| !l.starts_with('#')).count(), 45);
    assert_eq!(vt, cpu);
    let (_, j) = frame("videotoolbox", &[]);
    assert_eq!(j["used"], serde_json::json!(["videotoolbox"]), "{j}");
    // VP8: no VideoToolbox decoder, the CPU's pictures and a note.
    let d = tmp("hwaccel", "vp8");
    let webm = d.join("a.webm");
    let o = Command::new(BIN).args(["-hide_banner", "-v", "error", "-y", "-i", s(&c), "-c:v", "libvpx", "-an", s(&webm)]).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(md5("videotoolbox", &webm), md5("none", &webm));
    let js = d.join("r.json");
    let o = Command::new(BIN)
        .args(["-hide_banner", "-v", "error", "-hwaccel", "videotoolbox", "-i", s(&webm), "-vf", "setpts=PTS", "-f", "null", "-retina_json", s(&js), "-"])
        .output()
        .unwrap();
    assert!(o.status.success());
    let j: serde_json::Value = serde_json::from_slice(&std::fs::read(&js).unwrap()).unwrap();
    assert!(j["hwaccel"]["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("vp8")), "{j}");
}

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// FFmpeg 8's scene score of every frame of `hevc10_blur.mp4` (`select='gte(scene,0)'`, printed
/// with 6 decimals): computed on the 10-bit samples.
const HEVC10_BLUR_SCORES: &str = "0.000000 0.017446 0.003450 0.003180 0.000227 0.000500 0.005375 0.004316 0.000109 0.007264 \
     0.004752 0.001287 0.000474 0.003620 0.003786 0.000783 0.000426 0.005732 0.006117 0.000386 0.004458 0.004393 0.000406 \
     0.000124 0.003870";

#[test]
fn scene_scores_of_10_bit_pictures_are_ffmpegs_on_every_backend() {
    // A hardware decoder used to hand 10-bit pictures on rounded to 8 bits, and the scene score
    // was taken on those: 24 of 25 scores off in the fifth or sixth decimal through NVDEC and
    // VA-API (compat `scene-scores-every-frame` on traffic42, AV1 10-bit, under `auto`).
    let c = fixture("hevc10_blur.mp4");
    let want: Vec<&str> = HEVC10_BLUR_SCORES.split_whitespace().collect();
    for hw in ["none", "auto", "cuda", "vaapi", "videotoolbox"] {
        let dir = tmp("hwaccel", &format!("scene10_{hw}"));
        let js = dir.join("r.json");
        let o = Command::new(BIN)
            .args(["-v", "error", "-hwaccel", hw, "-i", s(&c), "-vf", "select='gte(scene\\,0)',metadata=print:key=lavfi.scene_score:file=-"])
            .args(["-retina_json", s(&js), "-f", "null", "-"])
            .output()
            .unwrap();
        assert!(o.status.success(), "-hwaccel {hw}: {}", String::from_utf8_lossy(&o.stderr));
        let out = String::from_utf8_lossy(&o.stdout);
        let got: Vec<&str> = out.lines().filter_map(|l| l.strip_prefix("lavfi.scene_score=")).collect();
        let j: serde_json::Value = serde_json::from_slice(&std::fs::read(&js).unwrap()).unwrap();
        assert_eq!(got, want, "-hwaccel {hw} (decoded by {})", j["hwaccel"]["used"]);
    }
}
