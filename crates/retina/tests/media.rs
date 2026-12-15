//! Native media without FFmpeg: audio analysis, `retina audio`, `retina qa`, clean errors for
//! codecs this build cannot decode, and a binary that runs with an empty PATH.

mod common;

use common::*;
use retina::media::audio;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn t(name: &str) -> PathBuf {
    tmp("retina_media", name)
}

/// 4 s at 48 kHz: a 440 Hz tone at -12 dBFS (0-1 s), silence (1-2 s), the tone again with a
/// clipped burst at 2.2 s (2-2.5 s), a quiet hum (2.5-4 s) with a click at 3.0 s.
fn test_sound() -> audio::Pcm {
    sound(4.0, |t| match t {
        t if t < 1.0 => sine(t, 440.0, 0.25),
        t if t < 2.0 => 0.0,
        t if (2.2..2.25).contains(&t) => {
            if sine(t, 440.0, 1.0) >= 0.0 {
                1.0
            } else {
                -1.0
            }
        }
        t if t < 2.5 => sine(t, 440.0, 0.25),
        t if (3.0..3.01).contains(&t) => sine(t, 1000.0, 0.9),
        t => sine(t, 220.0, 0.02),
    })
}

/// 320×240, 30 fps, 4 s, moving bar, with `test_sound` encoded to Opus.
fn av_video() -> &'static Path {
    static V: OnceLock<PathBuf> = OnceLock::new();
    V.get_or_init(|| {
        let p = t("fixture_av").join("av.mp4");
        encode_av(&p, 320, 240, 30, 120, bar, Some(&test_sound()));
        p
    })
}

fn spans(v: &Value) -> Vec<(f64, f64)> {
    v.as_array().unwrap().iter().map(|s| (s[0].as_f64().unwrap(), s[1].as_f64().unwrap())).collect()
}

#[test]
fn the_audio_of_a_video_is_measured_natively() {
    let m = json(&["audio", s(av_video()), "--json"]);
    let a = &m["audio"];
    assert_eq!(a["codec"], "opus");
    assert_eq!(a["sample_rate"], 48000);
    assert!((a["duration_s"].as_f64().unwrap() - 4.0).abs() < 0.03, "{}", a["duration_s"]);
    assert_eq!(a["is_muted"], false);
    // The silence at 1-2 s, and nothing else.
    let sil = spans(&a["silences"]);
    assert_eq!(sil.len(), 1, "{sil:?}");
    assert!((sil[0].0 - 1.0).abs() < 0.05 && (sil[0].1 - 2.0).abs() < 0.05, "{sil:?}");
    let act = spans(&a["active_segments"]);
    assert!(act.len() == 2 && act[0].0 == 0.0 && (act[1].1 - 4.0).abs() < 0.05, "{act:?}");
    assert!((a["silent_pct"].as_f64().unwrap() - 25.0).abs() < 2.0);
    // Clipping at 2.2 s, a peak for the click at 3.0 s.
    assert!(a["clipping_count"].as_u64().unwrap() >= 1);
    assert!(a["clipping_at_s"].as_array().unwrap().iter().all(|x| (2.19..2.26).contains(&x.as_f64().unwrap())), "{}", a["clipping_at_s"]);
    let peaks: Vec<f64> = a["peaks"].as_array().unwrap().iter().map(|p| p["t_s"].as_f64().unwrap()).collect();
    assert!(peaks.iter().any(|p| (p - 3.0).abs() < 0.03), "{peaks:?}");
    assert!((a["rms_db"].as_f64().unwrap() + 18.0).abs() < 4.0, "{}", a["rms_db"]);
}

#[test]
fn audio_is_written_as_a_16_bit_wav_ready_for_speech_to_text() {
    let out = t("wav").join("speech.wav");
    let m = json(&["audio", s(av_video()), "--wav", s(&out), "--rate", "16000", "--mono", "--json"]);
    assert_eq!(m["audio"]["wav"]["sample_rate"], 16000);
    let b = std::fs::read(&out).unwrap();
    assert_eq!(&b[0..4], b"RIFF");
    assert_eq!(&b[8..16], b"WAVEfmt ");
    assert_eq!(u16::from_le_bytes([b[20], b[21]]), 1, "PCM");
    assert_eq!(u16::from_le_bytes([b[22], b[23]]), 1, "mono");
    assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 16000);
    assert_eq!(u16::from_le_bytes([b[34], b[35]]), 16, "16-bit");
    let data = u32::from_le_bytes(b[40..44].try_into().unwrap()) as f64;
    assert!((data / 2.0 / 16000.0 - 4.0).abs() < 0.03, "{} s", data / 32000.0);
    // The WAV reads back with the same silence.
    let w = json(&["audio", s(&out), "--json"]);
    assert_eq!(w["audio"]["codec"], "pcm_s16le");
    let sil = spans(&w["audio"]["silences"]);
    assert!(sil.len() == 1 && (sil[0].0 - 1.0).abs() < 0.05, "{sil:?}");
}

#[test]
fn info_and_analyze_report_the_audio_and_analyze_extracts_it() {
    let v = json(&["info", s(av_video()), "--json"]);
    assert_eq!(v["audio"]["codec"], "opus");
    assert_eq!(v["audio"]["channels"], 1);
    assert!(v["audio"]["silences"].is_array() && v["audio"]["peaks"].is_array());
    let dir = t("analyze_wav");
    let wav = dir.join("a.wav");
    let m = json(&["analyze", s(av_video()), "--out", s(&dir.join("out")), "--extract-wav", s(&wav), "--json"]);
    assert_eq!(m["audio"]["is_muted"], false);
    assert!(m["audio"]["wav"].as_str().unwrap().ends_with("a.wav"));
    assert!(std::fs::metadata(&wav).unwrap().len() > 4 * 48_000);
    // A video without sound says so.
    let silent = t("fixture_silent").join("silent.mp4");
    encode_av(&silent, 320, 240, 30, 30, bar, None);
    assert!(json(&["info", s(&silent), "--json"])["audio"].is_null());
    let (code, e) = json_any(&["audio", s(&silent), "--json"]);
    assert_eq!(code, Some(1));
    assert!(e["error"].as_str().unwrap().contains("no audio"), "{e}");
}

fn issues(m: &Value) -> Vec<(String, String, f64, f64)> {
    m["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (i["severity"].as_str().unwrap().to_string(), i["kind"].as_str().unwrap().to_string(), i["start_s"].as_f64().unwrap(), i["end_s"].as_f64().unwrap())
        })
        .collect()
}

#[test]
fn qa_passes_a_clean_render() {
    let p = t("qa_clean").join("clean.mp4");
    encode_av(&p, 320, 240, 30, 120, bar, Some(&sound(4.0, |t| sine(t, 330.0, 0.3))));
    let (code, m) = json_any(&["qa", s(&p), "--json"]);
    assert_eq!(code, Some(0));
    assert_eq!(m["status"], "PASS", "{}", m["issues"]);
    assert_eq!(m["video"]["frames_decoded"], 120);
}

#[test]
fn qa_warns_with_exact_times_for_black_freeze_and_flash() {
    let p = t("qa_warn").join("warn.mp4");
    // 6 s: black 2.0-2.5 s, frozen 3.0-4.0 s, one magenta frame at 5.0 s.
    let mut step = 0u32;
    encode_av(
        &p,
        320,
        240,
        30,
        180,
        |f, img| {
            if !(90..120).contains(&f) {
                step += 1;
            }
            bar(step, img);
            if (60..75).contains(&f) {
                fill(img, 0, 0, 320, 240, [0, 0, 0]);
            }
            if f == 150 {
                fill(img, 0, 0, 320, 240, [230, 30, 220]);
            }
        },
        Some(&sound(6.0, |t| sine(t, 330.0, 0.3))),
    );
    let (code, m) = json_any(&["qa", s(&p), "--json"]);
    assert_eq!(code, Some(0), "WARN exits 0");
    assert_eq!(m["status"], "WARN");
    let is = issues(&m);
    let find = |k: &str| is.iter().find(|i| i.1 == k).unwrap_or_else(|| panic!("no {k} in {is:?}")).clone();
    let b = find("black_gap");
    assert!(b.0 == "warn" && (b.2 - 2.0).abs() < 0.04 && (b.3 - 2.5).abs() < 0.04, "{b:?}");
    let fz = find("freeze");
    assert!((fz.2 - 3.0).abs() < 0.07 && (fz.3 - 4.0).abs() < 0.07, "{fz:?}");
    let fl = find("flash");
    assert!((fl.2 - 5.0).abs() < 0.02, "{fl:?}");
    assert!(m["issues"].to_string().contains("magenta"), "{}", m["issues"]);
    assert_eq!(is.len(), 3, "{is:?}");
}

#[test]
fn qa_fails_long_black_muted_audio_and_a_duration_mismatch_with_exit_status_3() {
    let p = t("qa_fail").join("fail.mp4");
    // 8 s of video, black from 2.0 s to 5.5 s; 9.5 s of digital silence as the audio.
    encode_av(
        &p,
        320,
        240,
        30,
        240,
        |f, img| {
            bar(f, img);
            if (60..165).contains(&f) {
                fill(img, 0, 0, 320, 240, [0, 0, 0]);
            }
        },
        Some(&sound(9.5, |_| 0.0)),
    );
    let (code, m) = json_any(&["qa", s(&p), "--json"]);
    assert_eq!(code, Some(3));
    assert_eq!(m["status"], "FAIL");
    let is = issues(&m);
    for k in ["black_gap", "muted_audio", "duration_mismatch"] {
        assert!(is.iter().any(|i| i.0 == "fail" && i.1 == k), "no failing {k}: {is:?}");
    }
    let b = is.iter().find(|i| i.1 == "black_gap").unwrap();
    assert!((b.2 - 2.0).abs() < 0.04 && (b.3 - 5.5).abs() < 0.04, "{b:?}");
    // Fails come first.
    assert_eq!(is[0].0, "fail");
    // The text form names the verdict too.
    let out = run(&["qa", s(&p)]);
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("FAIL"));
}

#[test]
fn qa_audio_expectations_are_explicit() {
    let p = t("qa_noaudio").join("noaudio.mp4");
    encode_av(&p, 320, 240, 30, 60, bar, None);
    let (code, m) = json_any(&["qa", s(&p), "--json"]);
    assert_eq!((code, m["status"].as_str()), (Some(0), Some("WARN")));
    assert_eq!(issues(&m)[0].1, "no_audio");
    let (code, m) = json_any(&["qa", s(&p), "--no-audio", "--json"]);
    assert_eq!((code, m["status"].as_str()), (Some(0), Some("PASS")));
    let (code, m) = json_any(&["qa", s(&p), "--require-audio", "--json"]);
    assert_eq!((code, m["status"].as_str()), (Some(3), Some("FAIL")));
}

#[test]
fn a_codec_or_container_this_build_cannot_decode_is_a_clean_structured_error() {
    let dir = t("unsupported");
    // An HEVC track: the same file with the sample entry renamed.
    let src = dir.join("h264.mp4");
    encode_av(&src, 320, 240, 30, 10, bar, None);
    let mut b = std::fs::read(&src).unwrap();
    let stsd = b.windows(4).position(|w| w == b"stsd").unwrap();
    let at = stsd + b[stsd..].windows(4).position(|w| w == b"avc1").unwrap();
    b[at..at + 4].copy_from_slice(b"mp4v");
    let mp4v = dir.join("mpeg4.mp4");
    std::fs::write(&mp4v, &b).unwrap();
    for cmd in ["info", "analyze", "qa"] {
        let mut args = vec![cmd, s(&mp4v), "--json"];
        let out = dir.join("out");
        if cmd == "analyze" {
            args.extend(["--out", s(&out)]);
        }
        let (code, e) = json_any(&args);
        assert_eq!(code, Some(1), "{cmd}");
        assert_eq!(e["unsupported"]["kind"], "video", "{cmd}: {e}");
        assert_eq!(e["unsupported"]["detected"], "mpeg4", "{cmd}: {e}");
        assert!(e["error"].as_str().unwrap().contains("unsupported video codec `mpeg4`"), "{e}");
    }
    // A container this build does not read is named as such.
    let avi = dir.join("clip.avi");
    std::fs::write(&avi, b"RIFF\x10\0\0\0AVI LIST").unwrap();
    let (code, e) = json_any(&["info", s(&avi), "--json"]);
    assert_eq!(code, Some(1));
    assert_eq!(e["unsupported"]["kind"], "container");
    assert_eq!(e["unsupported"]["detected"], "avi");
    // A WebM that ends inside its EBML header is a truncated file, not an unknown one.
    let webm = dir.join("clip.webm");
    std::fs::write(&webm, [0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0x42, 0xF7, 0x81]).unwrap();
    let (code, e) = json_any(&["info", s(&webm), "--json"]);
    assert_eq!(code, Some(1));
    assert!(e["error"].as_str().unwrap().contains("truncated"), "{e}");
}

#[test]
fn the_binary_runs_with_an_empty_path() {
    // No ffmpeg, no ffprobe, no shell, no anything: every command must still work.
    let empty = t("empty_path");
    let dir = t("empty_path_out");
    let wav = dir.join("a.wav");
    let out = dir.join("an");
    let sheet = dir.join("s.png");
    let cases: Vec<Vec<&str>> = vec![
        vec!["info", s(av_video()), "--json"],
        vec!["analyze", s(av_video()), "--out", s(&out), "--json"],
        vec!["qa", s(av_video()), "--json"],
        vec!["audio", s(av_video()), "--wav", s(&wav), "--json"],
        vec!["inspect", s(av_video()), "--at", "1.0", "--out", s(&dir), "--json"],
        vec!["sheet", s(av_video()), "--out", s(&sheet), "--json"],
    ];
    for args in cases {
        let o = Command::new(BIN).args(&args).env_clear().env("PATH", &empty).output().unwrap();
        assert!(o.status.success() || o.status.code() == Some(3), "{args:?} failed without PATH: {}", String::from_utf8_lossy(&o.stderr));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert!(v.get("error").is_none(), "{args:?}: {v}");
    }
}

#[test]
fn the_sources_run_no_external_media_tool_and_the_repository_holds_no_scripts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let needle = concat!("Command::new(\"", "ff");
    let mut stack = vec![root.join("crates")];
    let mut checked = 0;
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let text = std::fs::read_to_string(&p).unwrap();
                assert!(!text.contains(needle), "{} runs an FFmpeg tool", p.display());
                checked += 1;
            }
        }
    }
    assert!(checked > 20);
    // The binary needs no scripting runtime: no Python, shell or JavaScript anywhere in the repository,
    // except the FFmpeg-compatibility harness (tests/compat, scripts/compat.sh), a developer
    // tool that runs FFmpeg as the oracle next to retina and is never built into the binary,
    // the scripts that measured the filter reference vectors, and the standalone documentation site.
    let dev_tools = [root.join("tests").join("compat"), root.join("scripts"), root.join("crates/retina/tests/fixtures/filters"), root.join("site")];
    let mut stack = vec![root.clone()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if name != "target" && name != ".git" && !dev_tools.contains(&p) {
                    stack.push(p);
                }
            } else {
                let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("");
                assert!(!["py", "sh", "js", "mjs", "ts", "bash"].contains(&ext), "{} is not Rust", p.display());
            }
        }
    }
}
