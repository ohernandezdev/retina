//! Event files and workload sessions never destroy inputs or other outputs (review of 1dfc6a7:
//! B1, B5, R1, R6). Every case runs the real command line on disposable synthetic inputs in a
//! fresh directory and compares SHA-256 before and after. Write failures are injected with a
//! file size limit on the child (RLIMIT_FSIZE, SIGXFSZ ignored), never by renaming over a device.
#![cfg(unix)]
mod common;
use common::*;
use serde_json::Value;
use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn hashes(dir: &Path) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for e in walk(dir) {
        if std::fs::symlink_metadata(&e).unwrap().is_file() {
            m.insert(e.strip_prefix(dir).unwrap().display().to_string(), retina::util::sha256_file(&e).unwrap());
        }
    }
    m
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if std::fs::symlink_metadata(&p).unwrap().is_dir() {
            v.extend(walk(&p));
        } else {
            v.push(p);
        }
    }
    v
}

/// The same command with a file size limit on what it writes.
fn run_limited(args: &[&str], fsize: u64) -> Output {
    let mut c = Command::new(BIN);
    c.args(args);
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        c.pre_exec(move || {
            let lim = libc::rlimit { rlim_cur: fsize, rlim_max: fsize };
            libc::setrlimit(libc::RLIMIT_FSIZE, &lim);
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            Ok(())
        });
    }
    c.output().unwrap()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// No staged leftovers (`.name.retina-<pid>-<n>`) in `dir`.
fn no_leftovers(dir: &Path) {
    for e in walk(dir) {
        let n = e.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!n.contains(".retina-"), "leftover {}", e.display());
    }
}

fn session(dir: &Path) -> PathBuf {
    retina::motion::rm02::write_set(&dir.join("set")).unwrap();
    dir.join("set")
}

/// B1/B5: cadence refuses every input as the event file (exit 2, nothing changed), by any name.
#[test]
fn cadence_never_writes_events_over_its_inputs() {
    let dir = tmp("output_safety", "cadence_inputs");
    let set = session(&dir);
    let a = dir.join("A");
    std::fs::rename(set.join("hold-intended"), &a).unwrap();
    std::fs::hard_link(a.join("clip.webm"), dir.join("hard.webm")).unwrap();
    std::os::unix::fs::symlink(a.join("session.json"), dir.join("link.json")).unwrap();
    std::os::unix::fs::symlink(a.join("events.jsonl"), dir.join("link.jsonl")).unwrap();
    let before = hashes(&dir);
    let dotted = format!("{}/../A/session.json", a.display());
    for target in [
        a.join("session.json"),
        a.join("events.jsonl"),
        a.join("clip.webm"),
        dir.join("hard.webm"),
        dir.join("link.json"),
        dir.join("link.jsonl"),
        PathBuf::from(&dotted),
    ] {
        let o = run(&["motion", "cadence", s(&a), "--json", "--repeat-events", s(&target)]);
        assert_eq!(code(&o), 2, "{}: {}", target.display(), err(&o));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(v["usage"], Value::Bool(true));
        assert!(!v["error"].as_str().unwrap().contains("decoded"), "{v}");
    }
    // A --media override and a bare video are inputs too.
    let bare = dir.join("bare.webm");
    std::fs::copy(a.join("clip.webm"), &bare).unwrap();
    let before_bare = retina::util::sha256_file(&bare).unwrap();
    let o = run(&["motion", "cadence", s(&bare), "--json", "--repeat-events", s(&bare)]);
    assert_eq!(code(&o), 2);
    assert_eq!(retina::util::sha256_file(&bare).unwrap(), before_bare);
    let mut after = hashes(&dir);
    after.remove("bare.webm");
    assert_eq!(before, after);
    no_leftovers(&dir);
}

/// B1: an image sequence's files are inputs, whatever their number.
#[test]
fn cadence_never_writes_events_over_a_sequence_frame() {
    let dir = tmp("output_safety", "sequence");
    let labels = retina::motion::fixtures::write_set(&dir.join("set")).unwrap();
    let _ = labels;
    let g = dir.join("set/gaps");
    let frame = std::fs::read_dir(g.join("frames")).unwrap().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "png")).unwrap();
    let before = hashes(&g);
    let o = run(&["motion", "cadence", s(&g), "--json", "--repeat-events", s(&frame)]);
    // An image sequence has no pixel evidence, but the name is still refused before anything.
    assert_eq!(code(&o), 2, "{}", err(&o));
    assert_eq!(before, hashes(&g));
}

/// B5: an event file that cannot be written fails the command (exit 1) and names it; a device
/// is written through, never replaced.
#[test]
fn event_write_failures_fail_the_command() {
    let dir = tmp("output_safety", "write_failures");
    let set = session(&dir);
    let a = set.join("hold-intended");
    let o = run(&["motion", "cadence", s(&a), "--json", "--repeat-events", "/dev/full"]);
    assert_eq!(code(&o), 1, "{}", err(&o));
    assert!(err(&o).contains("/dev/full"), "{}", err(&o));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("could not be decoded"));
    use std::os::unix::fs::FileTypeExt;
    assert!(std::fs::metadata("/dev/full").unwrap().file_type().is_char_device());
    let o = run(&["motion", "cadence", s(&a), "--json", "--repeat-events", "/dev/null"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(std::fs::metadata("/dev/null").unwrap().file_type().is_char_device());
    for n in ["-", "/dev/stdout"] {
        let o = run(&["qa", s(&a.join("clip.webm")), "--json", "--no-audio", "--repeat-details", "--repeat-events", n]);
        assert_eq!(code(&o), 2, "{n}");
    }
    // A write that fails part way (a file size limit): exit 1, the old file stays, no leftover.
    let clip = dir.join("many.webm");
    let frames: Vec<_> = (0..150).map(|i| retina::gen::repeats::bar(if i % 5 == 4 { i - 1 } else { i }, 96, 64)).collect();
    retina::gen::repeats::write_webm(&clip, &frames, 30, None, None).unwrap();
    let keep = dir.join("keep.ndjson");
    std::fs::write(&keep, "previous contents\n").unwrap();
    for args in [
        vec!["qa", s(&clip), "--json", "--no-audio", "--repeat-details", "--repeat-events", s(&keep)],
        vec!["inspect", s(&clip), "--frames", "0..150", "--stats-only", "--json", "--repeat-details", "--repeat-events", s(&keep)],
    ] {
        let o = run_limited(&args, 512);
        assert_eq!(code(&o), 1, "{args:?}: {}", err(&o));
        assert!(err(&o).contains("repeat events") || err(&o).contains("keep.ndjson"), "{}", err(&o));
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "previous contents\n");
    }
    no_leftovers(&dir);
}

/// R1: analyze refuses its other outputs and its output directory; a late failure (after the
/// events were written to their staging file) leaves the old file byte for byte.
#[test]
fn analyze_events_are_staged_and_kept_off_other_outputs() {
    let dir = tmp("output_safety", "analyze");
    let set = session(&dir);
    let clip = set.join("hold-intended/clip.webm");
    let keep = dir.join("keep.ndjson");
    std::fs::write(&keep, "previous contents\n").unwrap();
    // The WAV fails after the scan (no audio track): exit 1, the events file is untouched.
    let o = run(&[
        "analyze",
        s(&clip),
        "--scan",
        "full",
        "--profile",
        "general",
        "--json",
        "--out",
        s(&dir.join("J")),
        "--repeat-details",
        "--repeat-events",
        s(&keep),
        "--extract-wav",
        s(&dir.join("J.wav")),
    ]);
    assert_eq!(code(&o), 1, "{}", err(&o));
    assert_eq!(std::fs::read_to_string(&keep).unwrap(), "previous contents\n");
    // A failure while writing the images, late in the run: the same.
    let o = run_limited(
        &["analyze", s(&clip), "--scan", "full", "--profile", "general", "--json", "--out", s(&dir.join("K")), "--repeat-details", "--repeat-events", s(&keep)],
        1024,
    );
    assert_eq!(code(&o), 1, "{}", err(&o));
    assert_eq!(std::fs::read_to_string(&keep).unwrap(), "previous contents\n");
    // The output directory, its manifest and the WAV are refused before anything is written.
    std::fs::create_dir_all(dir.join("H")).unwrap();
    std::fs::write(dir.join("H/manifest.json"), "{}").unwrap();
    for (out, ev, wav) in [("H", "H/manifest.json", None), ("H", "H/new.ndjson", None), ("N", "N/manifest.json", None), ("W", "w.wav", Some("w.wav"))] {
        let mut args = vec!["analyze".to_string(), s(&clip).into(), "--scan".into(), "full".into(), "--json".into(), "--out".into(), s(&dir.join(out)).into()];
        args.extend(["--repeat-details".into(), "--repeat-events".into(), s(&dir.join(ev)).into()]);
        if let Some(w) = wav {
            args.extend(["--extract-wav".into(), s(&dir.join(w)).into()]);
        }
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = run(&a);
        assert_eq!(code(&o), 2, "{ev}: {}", err(&o));
    }
    assert_eq!(std::fs::read_to_string(dir.join("H/manifest.json")).unwrap(), "{}");
    assert!(!dir.join("N").exists() && !dir.join("W").exists() && !dir.join("w.wav").exists());
    // A successful run publishes the events.
    let o = run(&["analyze", s(&clip), "--scan", "full", "--json", "--out", s(&dir.join("OK")), "--repeat-details", "--repeat-events", s(&keep)]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(std::fs::read_to_string(&keep).unwrap().contains("exact_adjacent"));
    no_leftovers(&dir);
}

/// A finished QA check publishes its events whatever its verdict (here FAIL, exit 3).
#[test]
fn a_completed_qa_verdict_publishes_its_events() {
    let dir = tmp("output_safety", "qa_verdict");
    // An H.264 MP4 whose sample table outlives its data: frames past the cut do not decode.
    let clip = dir.join("clip.mp4");
    encode_av(&clip, 64, 48, 30, 60, bar, None);
    let bytes = std::fs::read(&clip).unwrap();
    let cut = dir.join("cut.mp4");
    std::fs::write(&cut, &bytes[..bytes.len() * 7 / 10]).unwrap();
    let ev = dir.join("ev.ndjson");
    std::fs::write(&ev, "old\n").unwrap();
    let o = run(&["qa", s(&cut), "--json", "--no-audio", "--repeat-details", "--repeat-events", s(&ev)]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((code(&o), v["status"].as_str()), (3, Some("FAIL")), "{v}");
    let text = std::fs::read_to_string(&ev).unwrap();
    assert!(text != "old\n" && text.contains("unknown_pair"), "{text}");
    no_leftovers(&dir);
}

/// R6: the workload writes only into a new or empty directory.
#[test]
fn workload_refuses_unsafe_destinations() {
    let dir = tmp("output_safety", "workload");
    let set = session(&dir);
    let w = set.join("hold-intended");
    let before = hashes(&w);
    let args = |out: &Path| {
        vec![
            "motion".to_string(),
            "workload".into(),
            "--out".into(),
            s(out).into(),
            "--seconds".into(),
            "0.5".into(),
            "--fps".into(),
            "30".into(),
            "--size".into(),
            "64x48".into(),
        ]
    };
    let go = |out: &Path| {
        let a = args(out);
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        run(&a)
    };
    assert_eq!(code(&go(&w)), 2);
    assert_eq!(before, hashes(&w));
    std::os::unix::fs::symlink(&w, dir.join("link")).unwrap();
    assert_eq!(code(&go(&dir.join("link"))), 2);
    std::fs::write(dir.join("file"), "x").unwrap();
    assert_eq!(code(&go(&dir.join("file"))), 2);
    assert_eq!(std::fs::read_to_string(dir.join("file")).unwrap(), "x");
    assert_eq!(before, hashes(&w));
    // Bad settings: refused, and no directory is made.
    let o = run(&["motion", "workload", "--out", s(&dir.join("bad")), "--seconds", "100"]);
    assert_eq!(code(&o), 2);
    assert!(!dir.join("bad").exists());
    // A new directory and an empty one are fine.
    assert_eq!(code(&go(&dir.join("new"))), 0);
    std::fs::create_dir(dir.join("empty")).unwrap();
    assert_eq!(code(&go(&dir.join("empty"))), 0);
    let s1: Value = serde_json::from_slice(&std::fs::read(dir.join("new/session.json")).unwrap()).unwrap();
    assert_eq!(s1["target_rate"], serde_json::json!({"num": 30, "den": 1}));
    no_leftovers(&dir);
}
