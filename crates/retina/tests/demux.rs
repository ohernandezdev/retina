//! Damaged and hostile container fields: each must give a clean `{"error": ...}` quickly, never
//! a hang, a wrapped timestamp or misread audio. Nothing here runs an external program.

mod common;

use common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn t(name: &str) -> PathBuf {
    tmp("demux", name)
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
}

fn at(b: &[u8], needle: &[u8]) -> usize {
    b.windows(needle.len()).position(|w| w == needle).unwrap_or_else(|| panic!("{needle:02x?} not found"))
}

/// Run retina with a wall-clock limit; returns (exit code, stdout as JSON, elapsed).
fn run_bounded(args: &[&str], limit: Duration) -> (Option<i32>, Value, Duration) {
    let t0 = Instant::now();
    let mut child = Command::new(BIN).args(args).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if t0.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!("retina {args:?} still running after {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    let v = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: not JSON ({e}): {}", String::from_utf8_lossy(&out.stdout)));
    (out.status.code(), v, t0.elapsed())
}

/// WebM variants of `vp9_opus_ts5.webm`, each with one field damaged.
fn damaged_webms() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    let base = fixture("vp9_opus_ts5.webm");
    // TimestampScale: ID 2A D7 B1, a 1-byte size (0x83 = 3 bytes), the value 1,000,000.
    let ts = at(&base, &[0x2A, 0xD7, 0xB1, 0x83]) + 3;
    // Duration: ID 44 89, size 0x88 = 8 bytes.
    let dur = at(&base, &[0x44, 0x89, 0x88]) + 2;
    let mut cases = vec![];
    // Change one byte: the size 0x83 becomes 0xC1 (65 bytes). 0.6.0 read
    // the first 8 of them as a scale of ~1e18, every timestamp wrapped, and `info` and `qa`
    // ran for minutes at 1.5 GB.
    let mut b = base.clone();
    b[ts] = 0xC1;
    cases.push(("timestamp_scale_65_bytes", b, "unsigned integer element"));
    let mut b = base.clone();
    b[ts + 1..ts + 4].copy_from_slice(&[0, 0, 0]);
    cases.push(("timestamp_scale_zero", b, "TimestampScale 0"));
    let mut b = base.clone();
    b[dur] = 0x85;
    cases.push(("duration_5_byte_float", b, "float element"));
    cases
}

#[test]
fn damaged_webm_size_and_scale_fields_are_quick_clean_errors() {
    let dir = t("webm");
    for (name, bytes, says) in damaged_webms() {
        let p = dir.join(format!("{name}.webm"));
        std::fs::write(&p, &bytes).unwrap();
        for cmd in ["info", "qa"] {
            let (code, v, took) = run_bounded(&[cmd, s(&p), "--json"], Duration::from_secs(20));
            assert_eq!(code, Some(1), "{name} {cmd}: {v}");
            let msg = v["error"].as_str().unwrap_or_else(|| panic!("{name} {cmd}: {v}"));
            assert!(msg.contains(says), "{name} {cmd}: {msg}");
            assert!(took < Duration::from_secs(5), "{name} {cmd}: {took:?}");
        }
    }
}

#[test]
fn an_element_header_that_runs_past_its_parent_is_not_an_underflow() {
    // Info shrunk by 10 bytes: the Duration header now starts 1 byte before Info's end, so
    // `end - pos - header` would underflow (a panic in a debug build).
    let mut b = fixture("vp9_opus_ts5.webm");
    // The Info element itself (its ID also appears in the SeekHead), size 0xB0 = 48 bytes.
    let info = at(&b, &[0x15, 0x49, 0xA9, 0x66, 0xB0]) + 4;
    b[info] = 0xA6;
    let p = t("underflow").join("info_short.webm");
    std::fs::write(&p, &b).unwrap();
    let (code, v, _) = run_bounded(&["info", s(&p), "--json"], Duration::from_secs(20));
    assert!(matches!(code, Some(0) | Some(1)), "exit {code:?}: {v}");
}

#[test]
fn g711_audio_is_reported_unsupported_not_decoded_as_8_bit_pcm() {
    let dir = t("g711");
    let src = dir.join("opus.mp4");
    encode_av(&src, 64, 48, 10, 10, bar, Some(&sound(1.0, |t| sine(t, 440.0, 0.3))));
    let base = std::fs::read(&src).unwrap();
    for (fourcc, codec) in [(b"ulaw", "pcm_mulaw"), (b"alaw", "pcm_alaw")] {
        let mut b = base.clone();
        let stsd = b.windows(4).rposition(|w| w == b"stsd").unwrap();
        let e = stsd + at(&b[stsd..], b"Opus");
        b[e..e + 4].copy_from_slice(fourcc);
        let p = dir.join(format!("{codec}.mp4"));
        std::fs::write(&p, &b).unwrap();
        let (code, v, _) = run_bounded(&["audio", s(&p), "--json"], Duration::from_secs(20));
        assert_eq!(code, Some(1), "{codec}: {v}");
        assert_eq!(v["unsupported"]["kind"], "audio", "{codec}: {v}");
        assert_eq!(v["unsupported"]["detected"], codec, "{codec}: {v}");
    }
}
