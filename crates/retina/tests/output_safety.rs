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

/// Runs `motion workload` into `out`, held before publishing each name in `gates` (in the order
/// the workload publishes: clip.mp4, events.jsonl, session.json). While it waits at a gate,
/// `act(name)` plays the other writer. The gates are FIFOs: opening one for writing returns once
/// the workload has reached it, so the race is exact and no sleep is involved.
fn workload_raced(case: &Path, out: &Path, record: bool, gates: &[&str], mut act: impl FnMut(&str)) -> Output {
    use std::process::Stdio;
    let tmpdir = case.join("tmp");
    std::fs::create_dir_all(&tmpdir).unwrap();
    let prefix = case.join("gate");
    for g in gates {
        let p = std::ffi::CString::new(format!("{}.{g}", prefix.display())).unwrap();
        // SAFETY: a valid C string.
        assert_eq!(unsafe { libc::mkfifo(p.as_ptr(), 0o600) }, 0);
    }
    let mut args = vec!["motion", "workload", "--out", s(out), "--seconds", "0.5", "--fps", "30", "--size", "32x32", "--json"];
    if record {
        args.push("--record");
    }
    let mut child = Command::new(BIN)
        .args(&args)
        .env("RETINA_WORKLOAD_GATE", &prefix)
        .env("TMPDIR", &tmpdir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for g in gates {
        let path = PathBuf::from(format!("{}.{g}", prefix.display()));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(std::fs::OpenOptions::new().write(true).open(&path));
        });
        match rx.recv_timeout(std::time::Duration::from_secs(120)) {
            Ok(f) => {
                let f = f.unwrap();
                act(g);
                drop(f);
            }
            Err(_) => {
                let _ = child.kill();
                let o = child.wait_with_output().unwrap();
                panic!("the workload never reached the {g} gate: {}", err(&o));
            }
        }
    }
    let o = child.wait_with_output().unwrap();
    // The clip is encoded among the temporary files first: nothing of it may stay there.
    assert!(walk(&tmpdir).is_empty(), "temporary files left: {:?}", walk(&tmpdir));
    o
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// F1 (review of 8e6dfe6): a file another writer creates in the workload's directory during the
/// run is never replaced, followed or removed. The run fails (exit 1), names the file, removes
/// only what it published itself, and keeps the session last.
#[test]
fn workload_never_replaces_a_late_file() {
    let dir = tmp("output_safety", "workload_race");
    let refused = |o: &Output, name: &str| {
        assert_eq!(code(o), 1, "{}", err(o));
        let e = err(o);
        assert!(e.contains(name) && e.contains("created by another writer"), "{e}");
    };

    // A regular session.json appears while the run records nothing.
    let c = dir.join("late-session");
    let out = c.join("out");
    let o = workload_raced(&c, &out, false, &["session.json"], |_| std::fs::write(out.join("session.json"), "theirs\n").unwrap());
    refused(&o, "session.json");
    assert_eq!(names(&out), ["session.json"]);
    assert_eq!(std::fs::read_to_string(out.join("session.json")).unwrap(), "theirs\n");

    // events.jsonl appears while recording: the clip already published goes again.
    let c = dir.join("late-events");
    let out = c.join("out");
    let o = workload_raced(&c, &out, true, &["events.jsonl"], |_| {
        assert!(out.join("clip.mp4").is_file());
        std::fs::write(out.join("events.jsonl"), "theirs\n").unwrap()
    });
    refused(&o, "events.jsonl");
    assert_eq!(names(&out), ["events.jsonl"]);
    assert_eq!(std::fs::read_to_string(out.join("events.jsonl")).unwrap(), "theirs\n");

    // A dangling link at clip.mp4: nothing is created where it points.
    let c = dir.join("late-link");
    let out = c.join("out");
    let victim = c.join("victim.mp4");
    let o = workload_raced(&c, &out, true, &["clip.mp4"], |_| std::os::unix::fs::symlink(&victim, out.join("clip.mp4")).unwrap());
    refused(&o, "clip.mp4");
    assert!(std::fs::symlink_metadata(&victim).is_err(), "the link was followed");
    assert!(std::fs::symlink_metadata(out.join("clip.mp4")).unwrap().file_type().is_symlink());
    assert_eq!(names(&out), ["clip.mp4"]);

    // A link at session.json to an existing file: the file keeps its bytes.
    let c = dir.join("late-link-existing");
    let out = c.join("out");
    std::fs::create_dir_all(&c).unwrap();
    std::fs::write(c.join("keep.json"), "{\"keep\":1}\n").unwrap();
    let before = hashes(&c);
    let o = workload_raced(&c, &out, false, &["session.json"], |_| std::os::unix::fs::symlink(c.join("keep.json"), out.join("session.json")).unwrap());
    refused(&o, "session.json");
    assert_eq!(hashes(&c).get("keep.json"), before.get("keep.json"));
    assert_eq!(names(&out), ["session.json"]);

    // A directory at session.json: refused the same way, the directory stays.
    let c = dir.join("late-dir");
    let out = c.join("out");
    let o = workload_raced(&c, &out, false, &["session.json"], |_| std::fs::create_dir(out.join("session.json")).unwrap());
    refused(&o, "session.json");
    assert!(out.join("session.json").is_dir());
    assert_eq!(names(&out), ["session.json"]);

    // The other writer replaces the clip this run published, then takes session.json: the run
    // removes its own events.jsonl and leaves the other writer's clip.
    let c = dir.join("replaced-then-conflict");
    let out = c.join("out");
    std::fs::create_dir_all(&c).unwrap();
    let o = workload_raced(&c, &out, true, &["events.jsonl", "session.json"], |g| match g {
        "events.jsonl" => {
            std::fs::write(c.join("theirs.mp4"), "their clip\n").unwrap();
            std::fs::rename(c.join("theirs.mp4"), out.join("clip.mp4")).unwrap();
        }
        _ => {
            assert!(out.join("events.jsonl").is_file());
            std::fs::write(out.join("session.json"), "theirs\n").unwrap()
        }
    });
    refused(&o, "session.json");
    assert_eq!(names(&out), ["clip.mp4", "session.json"]);
    assert_eq!(std::fs::read_to_string(out.join("clip.mp4")).unwrap(), "their clip\n");
    assert_eq!(std::fs::read_to_string(out.join("session.json")).unwrap(), "theirs\n");

    // Another writer's unrelated file: no conflict, the session is complete, the file is kept.
    let c = dir.join("unrelated");
    let out = c.join("out");
    let o = workload_raced(&c, &out, true, &["session.json"], |_| std::fs::write(out.join("notes.txt"), "mine\n").unwrap());
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(names(&out), ["clip.mp4", "events.jsonl", "notes.txt", "session.json"]);
    assert_eq!(std::fs::read_to_string(out.join("notes.txt")).unwrap(), "mine\n");

    // The directory is moved away and a link to another one takes its name: the session goes
    // into the directory the run opened, wherever it is now; the other one stays empty.
    let c = dir.join("swapped");
    let out = c.join("out");
    std::fs::create_dir_all(c.join("elsewhere")).unwrap();
    let o = workload_raced(&c, &out, false, &["events.jsonl"], |_| {
        std::fs::rename(&out, c.join("moved")).unwrap();
        std::os::unix::fs::symlink(c.join("elsewhere"), &out).unwrap();
    });
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(names(&c.join("moved")), ["events.jsonl", "session.json"]);
    assert!(names(&c.join("elsewhere")).is_empty());

    // No race: complete sessions with and without recording.
    for (name, record, want) in [("plain", false, vec!["events.jsonl", "session.json"]), ("recorded", true, vec!["clip.mp4", "events.jsonl", "session.json"])] {
        let c = dir.join(name);
        let out = c.join("out");
        let o = workload_raced(&c, &out, record, &[], |_| {});
        assert_eq!(code(&o), 0, "{}", err(&o));
        assert_eq!(names(&out), want);
        let v: Value = serde_json::from_slice(&std::fs::read(out.join("session.json")).unwrap()).unwrap();
        assert_eq!(v["media"].is_string(), record);
    }
    no_leftovers(&dir);
}

/// F1/F3: a run that fails removes the directories it created, and only while they are empty.
#[test]
fn a_failed_workload_removes_only_what_it_created() {
    let dir = tmp("output_safety", "workload_fail");
    let tmpdir = dir.join("tmp");
    std::fs::create_dir_all(&tmpdir).unwrap();
    std::fs::create_dir_all(dir.join("keep")).unwrap();
    std::fs::write(dir.join("keep/old.txt"), "old\n").unwrap();
    let out = dir.join("keep/n1/n2/n3");
    let args = ["motion", "workload", "--out", s(&out), "--seconds", "0.5", "--fps", "30", "--size", "32x32", "--record"];
    let o = run_limited(&args, 0);
    assert_eq!(code(&o), 1, "{}", err(&o));
    assert_eq!(names(&dir.join("keep")), ["old.txt"]);
    assert_eq!(std::fs::read_to_string(dir.join("keep/old.txt")).unwrap(), "old\n");
    // An existing empty directory stays, empty.
    let empty = dir.join("empty");
    std::fs::create_dir(&empty).unwrap();
    let args = ["motion", "workload", "--out", s(&empty), "--seconds", "0.5", "--fps", "30", "--size", "32x32"];
    let o = run_limited(&args, 0);
    assert_eq!(code(&o), 1, "{}", err(&o));
    assert!(names(&dir.join("empty")).is_empty());
    no_leftovers(&dir);
}

/// F5 (review of 8e6dfe6): when cadence compares no pictures (an image sequence, a session
/// without media), requested events are reported as not written, with the
/// reason, and an existing file at that name keeps its bytes.
#[test]
fn cadence_says_when_no_events_were_written() {
    let dir = tmp("output_safety", "no_events");
    retina::motion::fixtures::write_set(&dir.join("set")).unwrap();
    let set = session(&dir);
    let nomedia = dir.join("nomedia");
    std::fs::create_dir_all(&nomedia).unwrap();
    let mut m: Value = serde_json::from_slice(&std::fs::read(set.join("hold-intended/session.json")).unwrap()).unwrap();
    m.as_object_mut().unwrap().remove("media");
    m.as_object_mut().unwrap().remove("anchors");
    std::fs::write(nomedia.join("session.json"), serde_json::to_string_pretty(&m).unwrap()).unwrap();
    std::fs::copy(set.join("hold-intended/events.jsonl"), nomedia.join("events.jsonl")).unwrap();
    let keep = dir.join("keep.ndjson");
    std::fs::write(&keep, "old\n").unwrap();
    for (input, extra, why) in [(dir.join("set/gaps"), None, "image sequences"), (nomedia.clone(), None::<&str>, "no media")] {
        let mut args = vec!["motion", "cadence", s(&input), "--json", "--repeat-events", s(&keep)];
        args.extend(extra);
        let o = run(&args);
        assert_eq!(code(&o), 0, "{}: {}", input.display(), err(&o));
        let r: Value = serde_json::from_slice(&o.stdout).unwrap();
        let rd = &r["repeat_details"];
        assert_eq!(rd["events_written"], Value::Bool(false), "{}: {rd}", input.display());
        let w = rd["events_why"].as_str().unwrap_or_default();
        assert!(w.contains(why) && w.contains("not written"), "{w}");
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "old\n");
    }
    // --timing-only with --repeat-events is a usage error.
    let o = run(&["motion", "cadence", s(&set.join("hold-intended")), "--json", "--timing-only", "--repeat-events", s(&keep)]);
    assert_eq!(code(&o), 2, "{}", err(&o));
    assert_eq!(std::fs::read_to_string(&keep).unwrap(), "old\n");
    // Pictures compared: the events are written and the flag is absent.
    let o = run(&["motion", "cadence", s(&set.join("hold-intended")), "--json", "--repeat-events", s(&keep)]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let r: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(r["repeat_details"].get("events_written").is_none());
    assert_ne!(std::fs::read_to_string(&keep).unwrap(), "old\n");
    no_leftovers(&dir);
}
