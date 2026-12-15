//! Where outputs go: no job loses an input or a file that was there, and a pipe gets the bytes.
//! Each case checks the exit code and the bytes of every file that
//! existed before, and that nothing unfinished is left next to them.

mod common;
use common::{s, tmp, BIN};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn retina(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN).current_dir(dir).args(["-v", "error"]).args(args).stdin(Stdio::null()).output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> Output {
    let o = retina(dir, args);
    assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    o
}

/// Every file of a directory and its bytes.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let name = |e: &std::fs::DirEntry| e.file_name().to_string_lossy().into_owned();
    std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()).map(|e| (name(&e), std::fs::read(e.path()).unwrap_or_default())).collect()
}

/// The command fails with `code` and the directory is as it was, byte for byte.
fn keeps(dir: &Path, args: &[&str], code: i32, says: &str) {
    let before = files(dir);
    let o = retina(dir, args);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(code), "{args:?}: {err}");
    assert!(err.contains(says), "{args:?}: {err}");
    let after = files(dir);
    assert!(before == after, "{args:?} changed the directory: {:?} -> {:?}", before.keys(), after.keys());
}

/// `in.mp4`: one second of picture and sound.
fn clip(d: &Path) {
    let src = ["-y", "-f", "lavfi", "-i", "testsrc2=s=160x90:r=25:d=1", "-f", "lavfi", "-i", "sine=d=1"];
    ok(d, &[&src[..], &["-c:v", "libx264", "-c:a", "aac", "in.mp4"]].concat());
    #[cfg(retina_libvpx)]
    ok(d, &["-y", "-i", "in.mp4", "-c:v", "libvpx-vp9", "-c:a", "libopus", "in.webm"]);
    #[cfg(not(retina_libvpx))]
    std::fs::write(d.join("in.webm"), include_bytes!("fixtures/vp9_opus_ts0.1.webm")).unwrap();
    ok(d, &["-y", "-i", "in.mp4", "in.mkv"]);
}

const SAME: &str = "same as Input #0";

#[test]
fn an_output_that_is_an_input_is_refused_by_every_route() {
    let d = tmp("outputs", "same");
    clip(&d);
    let mut names = vec!["in.mp4".to_string(), "./in.mp4".into(), "file:in.mp4".into(), s(&d.join("in.mp4")).to_string()];
    std::fs::hard_link(d.join("in.mp4"), d.join("hard.mp4")).unwrap();
    names.push("hard.mp4".into());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("in.mp4", d.join("sym.mp4")).unwrap();
        names.push("sym.mp4".into());
    }
    let jobs: &[&[&str]] = &[
        &["-t", "0.5"],
        &["-c", "copy"],
        &["-c", "copy", "-t", "0.5"],
        &["-an", "-c", "copy"],
        &["-vn", "-c", "copy"],
        &["-map", "0:a", "-c", "copy"],
        &["-c:a", "copy"],
    ];
    for n in &names {
        for j in jobs {
            keeps(&d, &[&["-y", "-i", "in.mp4"], *j, &[n.as_str()]].concat(), 1, SAME);
        }
    }
    // The muxers that write through an existing name.
    for e in ["webm", "mkv"] {
        let (a, b) = (format!("in.{e}"), format!("hard.{e}"));
        std::fs::hard_link(d.join(&a), d.join(&b)).unwrap();
        keeps(&d, &["-y", "-i", &a, "-t", "0.2", &b], 1, SAME);
    }
    // A second output, a clip of a concat list, and the files written beside the output.
    keeps(&d, &["-y", "-i", "in.mp4", "-t", "0.2", "a.mp4", "-t", "0.2", "in.mp4"], 1, SAME);
    std::fs::write(d.join("l.txt"), "file 'in.mp4'\nfile 'in.mp4'\n").unwrap();
    for c in [&["-c", "copy"][..], &[]] {
        keeps(&d, &[&["-y", "-f", "concat", "-i", "l.txt"], c, &["in.mp4"]].concat(), 1, SAME);
    }
    let null = ["-f", "null", "-"];
    keeps(&d, &[&["-i", "in.mp4", "-vf", "metadata=print:file=in.mp4"][..], &null].concat(), 1, SAME);
    keeps(&d, &[&["-i", "in.mp4", "-i", "in.mp4", "-lavfi", "psnr=stats_file=in.mp4"][..], &null].concat(), 1, SAME);
    keeps(&d, &[&["-progress", "in.mp4", "-i", "in.mp4"][..], &null].concat(), 1, SAME);
    // Pictures: the numbered output would replace the numbered input.
    ok(&d, &["-i", "in.mp4", "-frames:v", "3", "p%d.png"]);
    keeps(&d, &["-y", "-i", "p%d.png", "-vf", "hflip", "p%d.png"], 1, SAME);
}

#[test]
fn a_failed_job_keeps_the_file_that_was_there() {
    let d = tmp("outputs", "kept");
    clip(&d);
    for e in ["mp4", "mkv", "webm", "gif", "webp", "nut", "png", "jpg", "bmp", "wav", "flac", "opus", "aac", "m4a", "yuv"] {
        let name = format!("old.{e}");
        std::fs::write(d.join(&name), b"somebody's file").unwrap();
        let alone: &[&str] = if e == "nut" { &["-an"] } else { &[] };
        let sound = matches!(e, "wav" | "flac" | "opus" | "aac" | "m4a");
        // Refused at once; refused by a filter; fails at the 6th frame, with the output open.
        keeps(&d, &["-y", "-i", "gone.mp4", &name], 1, "No such file");
        let bad = if sound { ["-af", "atempo=0.001"] } else { ["-vf", "crop=9999:9999"] };
        keeps(&d, &[&["-y", "-i", "in.mp4"], alone, &bad[..], &[&name]].concat(), 1, "");
        if e == "webm" && !cfg!(retina_libvpx) {
            // The missing encoder stops the job before the sixth frame.
            keeps(&d, &["-y", "-i", "in.mp4", &name], 69, "VP8/VP9 encoding needs libvpx");
        } else if !sound {
            let late = ["-vf", "drawtext=text='%{eif\\:if(gt(n\\,5)\\,1/0\\,n)\\:q}'"];
            keeps(&d, &[&["-y", "-i", "in.mp4"], alone, &late, &[&name]].concat(), 1, "");
        }
        keeps(&d, &["-i", "in.mp4", &name], 1, "already exists");
        keeps(&d, &["-n", "-i", "in.mp4", &name], 1, "already exists");
    }
    // Copies Retina refuses: the destination was removed before the refusal.
    keeps(&d, &["-y", "-i", "in.mp4", "-map", "0:a", "-c", "copy", "-t", "0.5", "old.mp4"], 69, "unsupported");
    keeps(&d, &["-y", "-i", "in.mp4", "-c", "copy", "-vf", "hflip", "old.mp4"], 1, "cannot be used together");
    // One bad output: the good one is not delivered either.
    keeps(&d, &["-y", "-i", "in.mp4", "old.mkv", "-vf", "crop=9999:9999", "old.mp4"], 1, "");
    // Numbered pictures and statistics.
    ok(&d, &["-i", "in.mp4", "-frames:v", "8", "n%d.png"]);
    std::fs::write(d.join("stats.txt"), b"old statistics").unwrap();
    keeps(&d, &["-i", "in.mp4", "-vf", "metadata=print:file=stats.txt,drawtext=text='%{eif\\:if(gt(n\\,5)\\,1/0\\,n)\\:q}'", "n%d.png"], 1, "");
    // Success replaces it, through a symlink too, and keeps its permissions.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::os::unix::fs::symlink("old.mp4", d.join("link.mp4")).unwrap();
        std::fs::set_permissions(d.join("old.mp4"), std::fs::Permissions::from_mode(0o640)).unwrap();
        ok(&d, &["-y", "-i", "in.mp4", "-c", "copy", "link.mp4"]);
        let m = std::fs::metadata(d.join("old.mp4")).unwrap();
        assert!(m.len() > 1000 && m.permissions().mode() & 0o777 == 0o640);
        assert!(std::fs::symlink_metadata(d.join("link.mp4")).unwrap().file_type().is_symlink());
    }
}

/// `timeout` and Ctrl-C: the old file stays and the unfinished one goes.
#[cfg(unix)]
#[test]
fn a_stopped_job_leaves_nothing_behind() {
    let d = tmp("outputs", "stopped");
    std::fs::write(d.join("old.mp4"), b"somebody's file").unwrap();
    for sig in [libc::SIGTERM, libc::SIGINT] {
        let mut c = Command::new(BIN)
            .current_dir(&d)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:d=1000", "old.mp4"])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let t0 = std::time::Instant::now();
        while files(&d).len() < 2 {
            assert!(t0.elapsed().as_secs() < 60, "no output was opened");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        unsafe { libc::kill(c.id() as i32, sig) };
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(c.wait().unwrap().signal(), Some(sig));
        assert_eq!(files(&d), BTreeMap::from([("old.mp4".to_string(), b"somebody's file".to_vec())]));
    }
}

#[test]
fn a_pipe_gets_the_bytes() {
    let d = tmp("outputs", "pipe");
    clip(&d);
    let before = files(&d);
    let cases: &[(&[&str], &[u8])] = &[
        (&["-frames:v", "1", "-f", "image2pipe", "-c:v", "png"], b"\x89PNG"),
        (&["-frames:v", "2", "-f", "image2pipe"], b"\xff\xd8\xff"),
        (&["-f", "image2", "-frames:v", "1", "-c:v", "bmp"], b"BM"),
        #[cfg(not(retina_libvpx))]
        (&["-vn", "-f", "webm"], b"\x1a\x45\xdf\xa3"),
        #[cfg(retina_libvpx)]
        (&["-f", "webm"], b"\x1a\x45\xdf\xa3"),
        (&["-f", "matroska"], b"\x1a\x45\xdf\xa3"),
        (&["-f", "gif"], b"GIF89a"),
        (&["-f", "webp"], b"RIFF"),
        (&["-f", "nut", "-c:v", "rawvideo", "-an"], b"nut/multimedia container"),
        (&["-f", "wav"], b"RIFF"),
        (&["-f", "flac"], b"fLaC"),
        (&["-f", "ogg", "-vn"], b"OggS"),
        (&["-f", "adts"], b"\xff"),
        (&["-f", "framemd5", "-an"], b"#format"),
        (&["-f", "md5", "-an"], b"MD5="),
        (&["-f", "rawvideo", "-frames:v", "1"], b""),
        (&["-f", "s16le"], b""),
    ];
    for (a, magic) in cases {
        for to in ["-", "pipe:1", "pipe:"] {
            let o = ok(&d, &[&["-i", "in.mp4"], *a, &[to]].concat());
            assert!(o.stdout.len() > 30 && o.stdout.starts_with(magic), "{a:?} {to}: {} bytes", o.stdout.len());
        }
        assert!(files(&d) == before, "{a:?} made a file: {:?}", files(&d).keys());
    }
    // MP4 needs a file that can go back, as FFmpeg says.
    for c in [&["-c", "copy"][..], &[]] {
        keeps(&d, &[&["-i", "in.mp4"], c, &["-f", "mp4", "-"]].concat(), 1, "non seekable");
    }
    // A device takes any format and is still a device.
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        for c in [&["-c", "copy"][..], &[]] {
            ok(&d, &[&["-y", "-i", "in.mp4"], c, &["-f", "mp4", "/dev/null"]].concat());
        }
        assert!(std::fs::metadata("/dev/null").unwrap().file_type().is_char_device());
    }
    // file: is the other spelling of a name, on both sides.
    ok(&d, &["-i", "file:in.mp4", "-frames:v", "1", "file:a.png"]);
    assert!(d.join("a.png").exists());
}

/// `cat FILE | retina -i -`, for files and for a list; a probe too.
#[test]
fn a_file_on_standard_input_is_read() {
    let d = tmp("outputs", "stdin");
    clip(&d);
    ok(&d, &["-i", "in.mp4", "-vn", "in.wav"]);
    ok(&d, &["-i", "in.mp4", "-frames:v", "1", "in.png"]);
    std::fs::write(d.join("l.txt"), "file 'in.mp4'\nfile 'in.mp4'\n").unwrap();
    let before = files(&d);
    let piped = |from: &str, args: &[&str]| {
        let stdin = std::fs::File::open(d.join(from)).unwrap();
        let o = Command::new(BIN).current_dir(&d).args(args).stdin(stdin).output().unwrap();
        assert!(o.status.success(), "{from} {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        o.stdout
    };
    for from in ["in.mp4", "in.mkv", "in.webm"] {
        let direct = ok(&d, &["-i", from, "-an", "-f", "framemd5", "-"]).stdout;
        for name in ["-", "pipe:", "pipe:0"] {
            assert!(piped(from, &["-v", "error", "-i", name, "-an", "-f", "framemd5", "-"]) == direct, "{from} {name}");
        }
        assert!(String::from_utf8_lossy(&piped(from, &["probe", "-v", "error", "-show_entries", "format=filename,nb_streams", "-"]))
            .contains("pipe:\nnb_streams=2"));
    }
    piped("in.mp4", &["-v", "error", "-y", "-i", "-", "-c", "copy", "in.mkv.mp4"]);
    assert!(piped("in.wav", &["-v", "error", "-i", "-", "-f", "s16le", "-"]).len() > 40_000);
    assert!(piped("in.png", &["-v", "error", "-i", "-", "-f", "rawvideo", "-"]).len() >= 160 * 90);
    piped("l.txt", &["-v", "error", "-y", "-f", "concat", "-i", "-", "-c", "copy", "in.mkv.mp4"]);
    std::fs::remove_file(d.join("in.mkv.mp4")).unwrap();
    assert!(files(&d) == before);
}

#[test]
fn a_percent_sign_does_not_hide_an_existing_file() {
    let d = tmp("outputs", "percent");
    ok(&d, &["-f", "lavfi", "-i", "testsrc2=s=64x48:r=10:d=0.2", "in.mp4"]);
    std::fs::write(d.join("at 50%.mp4"), b"kept").unwrap();
    std::fs::write(d.join("50%d.mp4"), b"kept").unwrap();
    for name in ["at 50%.mp4", "50%d.mp4"] {
        keeps(&d, &["-i", "in.mp4", name], 1, "already exists");
        ok(&d, &["-y", "-i", "in.mp4", name]);
        assert!(std::fs::read(d.join(name)).unwrap().len() > 400, "{name}");
    }
    // In a picture's name too; %d and %% are the only codes.
    let made = |name: &str| {
        let dir = d.join("made");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let at = format!("made/{name}");
        let one = if name.contains("%d") || name.contains("%3d") { "2" } else { "1" };
        ok(&d, &["-i", "in.mp4", "-frames:v", one, &at]);
        files(&dir).into_keys().collect::<Vec<_>>()
    };
    assert_eq!(made("a 50%.png"), ["a 50%.png"]);
    assert_eq!(made("c%%_%d.png"), ["c%_1.png", "c%_2.png"]);
    assert_eq!(made("e%3d.png"), ["e001.png", "e002.png"]);
    assert_eq!(made("f%d_%d.png"), ["f1_1.png", "f2_2.png"]);
    ok(&d, &["-y", "-i", "in.mp4", "-frames:v", "1", "at 50%.png"]);
    ok(&d, &["-y", "-i", "at 50%.png", "back.png"]);
}

/// What a name leads to decides, not where it is: ordinary files under /dev/shm and behind
/// /proc/self/cwd are files, and an open descriptor is written where it stands.
#[cfg(target_os = "linux")]
#[test]
fn files_under_dev_and_proc_are_files() {
    let here = tmp("outputs", "places");
    let shm = Path::new("/dev/shm").join(format!("retina-test-{}", std::process::id()));
    std::fs::create_dir_all(&shm).unwrap();
    for (d, name) in [(&shm, s(&shm).to_string()), (&here, "/proc/self/cwd".to_string())] {
        let at = |f: &str| format!("{name}/{f}");
        clip(d);
        keeps(d, &["-y", "-i", "in.mp4", "-t", "0.5", &at("in.mp4")], 1, SAME);
        keeps(d, &["-y", "-i", "in.mp4", "-c", "copy", &at("in.mp4")], 1, SAME);
        std::fs::write(d.join("old.wav"), vec![7u8; 3_000_000]).unwrap();
        keeps(d, &["-i", "in.mp4", &at("old.wav")], 1, "already exists");
        keeps(d, &["-n", "-i", "in.mp4", &at("old.wav")], 1, "already exists");
        keeps(d, &["-y", "-i", "in.mp4", "-vf", "nosuch", &at("new.mp4")], 69, "nosuch");
        ok(d, &["-y", "-i", "in.mp4", &at("old.wav")]);
        ok(d, &["-i", "in.mp4", "fresh.wav"]);
        assert!(files(d)["old.wav"] == files(d)["fresh.wav"], "{name}: the old bytes are still there");
        ok(d, &["-i", "in.mp4", "-c", "copy", &at("made.mp4")]);
        ok(d, &["-i", &at("made.mp4"), "-f", "null", "-"]);
    }
    std::fs::remove_dir_all(&shm).unwrap();

    // `retina -i - ... in.mp4 < in.mp4`, and standard output that is the input.
    let d = &here;
    let before = files(d);
    let run = |args: &[&str], out: Stdio| {
        let mut o = Command::new(BIN);
        let o = o.current_dir(d).args(["-v", "error"]).args(args).stdin(std::fs::File::open(d.join("in.mp4")).unwrap()).stdout(out).output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let (code, err) = run(&["-y", "-i", "-", "-t", "0.5", "in.mp4"], Stdio::null());
    assert!(code == Some(1) && err.contains(SAME), "{code:?} {err}");
    let input = std::fs::OpenOptions::new().append(true).open(d.join("in.mp4")).unwrap();
    let (code, err) = run(&["-i", "in.mp4", "-f", "wav", "-"], input.into());
    assert!(code == Some(1) && err.contains(SAME), "{code:?} {err}");
    assert!(files(d) == before);

    // Bytes that were in the descriptor's file before stay in front.
    let to = d.join("log");
    for name in ["-", "/dev/stdout", "/dev/fd/1", "/proc/self/fd/1"] {
        std::fs::write(&to, b"head").unwrap();
        let log = std::fs::OpenOptions::new().append(true).open(&to).unwrap();
        let (code, err) = run(&["-y", "-i", "in.mp4", "-f", "wav", name], log.into());
        assert!(code == Some(0), "{name}: {err}");
        assert!(std::fs::read(&to).unwrap().starts_with(b"headRIFF"), "{name}");
    }
}

/// A short MP4 for CLI checks, also on builds without VP8/VP9 encoding.
fn source(name: &str) -> std::path::PathBuf {
    let d = tmp("outputs", name);
    ok(&d, &["-f", "lavfi", "-i", "testsrc2=s=96x64:r=12:d=2", "-f", "lavfi", "-i", "sine=d=2", "in.mp4"]);
    d
}

#[test]
fn auxiliary_inputs_survive_even_with_overwrite() {
    let d = source("aux");
    for (name, body) in [("filter", "hflip"), ("graph", "[0:v]hflip"), ("cue", "1\n00:00:00,000 --> 00:00:01,000\nHello\n")] {
        std::fs::write(d.join(name), body).unwrap();
    }
    std::fs::hard_link(d.join("cue"), d.join("alias")).unwrap();
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/DejaVuSansMono.ttf"), d.join("face.ttf")).unwrap();
    for (opt, arg, path) in [
        ("-vf", "drawtext=text=OK:fontfile=face.ttf", "face.ttf"),
        ("-filter_script:v", "filter", "filter"),
        ("-filter_complex_script", "graph", "graph"),
        ("-vf", "drawtext=textfile=cue", "alias"),
        ("-vf", "subtitles=cue", "cue"),
    ] {
        for report in ["-retina_json", "-progress"] {
            for mode in ["-n", "-y"] {
                keeps(&d, &[mode, "-i", "in.mp4", opt, arg, report, path, "-f", "null", "-"], 1, "");
            }
        }
        keeps(&d, &["-y", "-i", "in.mp4", opt, arg, "-frames:v", "1", "-c:v", "png", "-f", "image2", path], 1, "same as");
    }
}

#[test]
fn destinations_are_reserved_once_and_respect_no_overwrite() {
    let d = source("destinations");
    std::fs::write(d.join("old"), "old").unwrap();
    std::fs::hard_link(d.join("old"), d.join("alias")).unwrap();
    for option in ["-progress", "-retina_json"] {
        for mode in [&["-n"][..], &[]] {
            keeps(&d, &[mode, &["-i", "in.mp4", option, "old", "-f", "null", "-"]].concat(), 1, "already exists");
        }
        keeps(&d, &["-y", "-i", "in.mp4", option, "./out.mp4", "out.mp4"], 1, "destination");
        keeps(&d, &["-y", "-i", "in.mp4", option, "x1.png", "-frames:v", "1", "x%d.png"], 1, "destination");
        keeps(&d, &["-y", "-i", "in.mp4", option, "old", "-vf", "metadata=print:file=alias", "-f", "null", "-"], 1, "destination");
    }
    keeps(&d, &["-y", "-i", "in.mp4", "-progress", "file:old", "-retina_json", "alias", "-f", "null", "-"], 1, "destination");
    keeps(&d, &["-y", "-i", "in.mp4", "-progress", "pipe:1", "-f", "gif", "-"], 1, "destination");
    keeps(&d, &["-y", "-i", "in.mp4", "out.mp4", "./out.mp4"], 1, "destination");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing.json", d.join("link")).unwrap();
        keeps(&d, &["-y", "-i", "in.mp4", "-progress", "link", "-retina_json", "missing.json", "-f", "null", "-"], 1, "destination");
    }
}

#[test]
fn a_late_failure_preserves_media_and_reports() {
    let d = source("late");
    for name in ["old.png", "keep.txt"] {
        std::fs::write(d.join(name), "old").unwrap();
    }
    #[cfg(target_os = "linux")]
    for reverse in [false, true] {
        let (a, b) = (&["-frames:v", "1", "old.png"][..], &["-frames:v", "1", "-f", "gif", "/dev/full"][..]);
        let (a, b) = if reverse { (b, a) } else { (a, b) };
        keeps(&d, &[&["-y", "-i", "in.mp4", "-progress", "keep.txt"][..], a, b].concat(), 1, "No space");
    }
    keeps(&d, &["-y", "-i", "in.mp4", "-progress", "keep.txt", "-retina_json", "missing/report.json", "-frames:v", "1", "old.png"], 1, "");
}

#[test]
fn pure_copy_reports_the_staged_output() {
    let d = source("copy-reports");
    for name in ["p", "j"] {
        std::fs::write(d.join(name), "stale").unwrap();
    }
    let out = ok(&d, &["-i", "in.mp4", "-c", "copy", "-progress", "pipe:1", "copy.mp4"]);
    assert!(out.stdout.ends_with(b"progress=end\n"));
    ok(&d, &["-i", "in.mp4", "-c", "copy", "-t", "1", "-retina_json", "file:cut.json", "cut.mp4"]);
    let cut: serde_json::Value = serde_json::from_slice(&files(&d)["cut.json"]).unwrap();
    assert_eq!(cut["outputs"][0]["video_frames"], 12);
    assert!(cut["outputs"][0]["audio_samples"].as_u64().unwrap() > 40000);
    assert_eq!(cut["events"], serde_json::json!([]));
    #[cfg(target_os = "linux")]
    keeps(&d, &["-y", "-i", "in.mp4", "-c", "copy", "-retina_json", "/dev/full", "copy.mp4"], 1, "No space");
    for c in ["copy", "libx264"] {
        ok(&d, &["-y", "-i", "in.mp4", "-c:v", c, "-an", "-progress", "file:p", "-retina_json", "j", "out.mp4"]);
        let progress = std::fs::read_to_string(d.join("p")).unwrap();
        assert!(progress.contains("frame=24\n") && progress.ends_with("progress=end\n"), "{progress}");
        let report: serde_json::Value = serde_json::from_slice(&files(&d)["j"]).unwrap();
        let o = &report["outputs"][0];
        assert_eq!(o["path"], "out.mp4");
        assert_eq!(o["video_frames"], 24);
        assert_eq!(o["bytes"], files(&d)["out.mp4"].len());
        assert!(!d.join("file:p").exists());
    }
    keeps(&d, &["-y", "-i", "in.mp4", "-c", "copy", "-progress", "p", "-retina_json", "missing/j", "out.mp4"], 1, "");
}

#[test]
fn unknown_switches_cannot_eat_an_output() {
    let d = source("switches");
    for flag in ["-bitexact", "-copyinkf", "-unknown_flag"] {
        keeps(&d, &["-i", "in.mp4", flag, "b.mp4"], 69, flag);
        keeps(&d, &["-i", "in.mp4", "a.mp4", flag, "b.mp4"], 69, flag);
        keeps(&d, &["-i", "in.mp4", "a.mp4", flag], 69, flag);
    }
    ok(&d, &["-i", "in.mp4", "a.mp4", "-an", "b.mp4"]);
    assert!(d.join("a.mp4").exists() && d.join("b.mp4").exists());
}

#[test]
fn fdk_is_never_an_alias_for_aac() {
    let d = source("fdk");
    for file in ["out.m4a", "out.mkv", "out.aac"] {
        keeps(&d, &["-i", "in.mp4", "-vn", "-c:a", "libfdk_aac", file], 69, "libfdk_aac");
        ok(&d, &["-i", "in.mp4", "-vn", "-c:a", "aac", file]);
    }
}

#[test]
fn invalid_loop_counts_and_crf_are_rejected() {
    let d = source("numbers");
    for value in ["-2", "65536", "99999"] {
        keeps(&d, &["-i", "in.mp4", "-frames:v", "3", "-loop", value, "a.gif"], 1, "loop");
    }
    for value in ["inf", "NaN", "1e90", "-2"] {
        keeps(&d, &["-i", "in.mp4", "-crf", value, "a.mp4"], 1, "crf");
    }
    for value in ["-1", "0", "65535"] {
        ok(&d, &["-y", "-i", "in.mp4", "-frames:v", "3", "-loop", value, "a.gif"]);
        let bytes = std::fs::read(d.join("a.gif")).unwrap();
        let loops = bytes.windows(15).find(|b| b.starts_with(b"NETSCAPE2.0")).map(|b| u16::from_le_bytes([b[13], b[14]]));
        assert_eq!(loops, value.parse::<u16>().ok());
    }
    ok(&d, &["-i", "in.mp4", "-crf", "9999", "a.mp4"]);
}

#[test]
fn copied_video_and_normalised_aac_negotiate_a_rate() {
    let d = source("normalise");
    for (rate, want) in [(&[][..], "96000"), (&["-ar", "48000"], "48000")] {
        ok(&d, &[&["-y", "-i", "in.mp4", "-c:v", "copy", "-af", "loudnorm"][..], rate, &["out.mp4"]].concat());
        let probe = Command::new(BIN).current_dir(&d).args(["probe", "-v", "error", "-show_streams", "-of", "json", "out.mp4"]).output().unwrap();
        let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        assert_eq!(info["streams"][0]["nb_frames"], "24");
        assert_eq!(info["streams"][1]["sample_rate"], want);
    }
    let result = ok(&d, &["-y", "-v", "info", "-i", "in.mp4", "-c:v", "copy", "-af", "loudnorm", "-retina_json", "j", "-progress", "pipe:1", "out.mp4"]);
    assert!(result.stdout.starts_with(b"frame=24\n"));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Audio: 96000 Hz"));
    let report: serde_json::Value = serde_json::from_slice(&files(&d)["j"]).unwrap();
    assert_eq!(report["outputs"][0]["video_frames"], 24);
    keeps(&d, &["-y", "-i", "in.mp4", "-c:v", "copy", "-af", "loudnorm", "-ar", "192000", "out.mp4"], 69, "192000");
}

#[test]
fn encoder_discovery_matches_this_binary() {
    let d = source("caps");
    let list = |args: &[&str]| {
        let out = Command::new(BIN).current_dir(&d).args(args).output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let enc = list(&["-encoders"]);
    assert_eq!(list(&["-loglevel", "warning", "-encoders"]), enc);
    assert!(list(&["-v", "error", "-h", "encoder=aac"]).starts_with("Encoder aac "));
    assert!(!list(&["-formats"]).contains("DE nut "));
    assert!(list(&["-h", "demuxer=nut"]).is_empty());
    assert!(enc.contains("libx264") && enc.contains("aac"));
    assert!(!enc.contains("libx264rgb"));
    for file in ["out.mp4", "out.mkv"] {
        keeps(&d, &["-i", "in.mp4", "-c:v", "libx264rgb", file], 69, "libx264rgb");
    }
    assert!(list(&["-h", "encoder=libx264rgb"]).is_empty());
    assert!(list(&["-formats"]).contains("DE image2pipe"));
    assert!(list(&["-h", "muxer=image2pipe"]).contains("Muxer image2pipe"));
    for name in ["libvpx", "libvpx-vp9"] {
        let out = retina(&d, &["-y", "-i", "in.mp4", "-an", "-c:v", name, "v.webm"]);
        assert_eq!(out.status.success(), enc.split_whitespace().any(|s| s == name));
        if !out.status.success() {
            assert_eq!(out.status.code(), Some(69));
        }
    }
    for line in enc.lines().filter(|l| l.starts_with(" V..... ") || l.starts_with(" A..... ")) {
        let name = line.split_whitespace().nth(1).unwrap();
        if name == "=" {
            continue;
        }
        assert!(list(&["-h", &format!("encoder={name}")]).starts_with(&format!("Encoder {name} ")));
        let ext = match name {
            "libx264" | "libopenh264" => "mp4",
            "libvpx" | "libvpx-vp9" => "webm",
            "mjpeg" => "jpg",
            "libwebp" | "libwebp_anim" => "webp",
            "rawvideo" => "yuv",
            "aac" => "m4a",
            "libopus" => "opus",
            n if n.starts_with("pcm_") => "wav",
            n => n,
        };
        let file = format!("test.{ext}");
        let args = if line.starts_with(" V") { &["-an", "-frames:v", "1", "-c:v"][..] } else { &["-vn", "-c:a"][..] };
        ok(&d, &[&["-y", "-i", "in.mp4"][..], args, &[name, &file]].concat());
        assert!(!files(&d)[&file].is_empty());
    }
}

#[test]
fn ass_fallback_does_not_hide_a_font_collision() {
    let d = source("ass-collision");
    std::fs::write(d.join("sub.ass"), r#"[Script Info]
ScriptType: v4.00+
PlayResX: 384
PlayResY: 288

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,DejaVu Sans Mono,20,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,20,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.50,0:00:03.00,Default,,0,0,0,,Demo

"#).unwrap();
    let font = d.join("face.ttf");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/DejaVuSansMono.ttf"), &font).unwrap();
    keeps(&d, &["-y", "-i", "in.mp4", "-vf", "ass=sub.ass:fontsdir=.", "-retina_json", "face.ttf", "-f", "null", "-"], 1, "same as");
}

#[test]
fn a_whole_copy_beside_an_encode_preserves_the_tracks() {
    let d = source("multi-copy");
    std::fs::write(d.join("preserve.mp4"), b"keep").unwrap();
    for video_only in [true, false] {
        let copy = if video_only { &["-an", "-c", "copy", "preserve.mp4"][..] } else { &["-c", "copy", "preserve.mp4"][..] };
        let audio = &["-vn", "sound.m4a"][..];
        let (first, second, idx) = if video_only { (copy, audio, 0usize) } else { (audio, copy, 1) };
        let result = ok(&d, &[&["-y", "-i", "in.mp4"][..], first, second, &["-retina_json", "j", "-progress", "pipe:1"]].concat());
        assert!(result.stdout.starts_with(b"frame=24\n"));
        let report: serde_json::Value = serde_json::from_slice(&files(&d)["j"]).unwrap();
        let stats = &report["outputs"][idx];
        assert_eq!(stats["path"], "preserve.mp4");
        assert_eq!(stats["video_frames"], 24);
        assert_eq!(stats["bytes"], files(&d)["preserve.mp4"].len());
        let probe = Command::new(BIN).current_dir(&d).args(["probe", "-v", "error", "-show_streams", "-of", "json", "preserve.mp4"]).output().unwrap();
        let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        let streams = info["streams"].as_array().unwrap();
        assert_eq!(streams[0]["codec_name"], "h264");
        assert_eq!(streams[0]["nb_frames"], "24");
        assert_eq!(streams.len(), if video_only { 1 } else { 2 });
        if !video_only {
            assert_eq!(streams[1]["codec_name"], "aac");
        }
    }
    keeps(&d, &["-y", "-i", "in.mp4", "-c", "copy", "preserve.mp4", "-vn", "-c:a", "libfdk_aac", "sound.m4a"], 69, "libfdk_aac");
}

#[cfg(target_os = "linux")]
#[test]
fn gif_flush_errors_cancel_the_job() {
    use std::os::unix::process::CommandExt;
    let d = source("flush");
    for name in ["old.png", "failed.gif"] {
        std::fs::write(d.join(name), b"keep").unwrap();
    }
    let before = files(&d);
    let mut cmd = Command::new(BIN);
    cmd.current_dir(&d).args(["-y", "-v", "error", "-i", "in.mp4", "-vf", "scale=16:16", "-frames:v", "1", "old.png", "-frames:v", "1", "failed.gif"]);
    // Only the child has the size limit. Its GIF fits the buffer but not the file.
    unsafe {
        cmd.pre_exec(|| {
            let limit = libc::rlimit { rlim_cur: 1024, rlim_max: 1024 };
            if libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR || libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(files(&d) == before);
}

#[cfg(target_os = "linux")]
#[test]
fn numbered_images_cannot_replace_a_fifo() {
    use std::os::unix::fs::FileTypeExt;
    let d = source("fifo");
    let path = d.join("job1.png");
    let c = std::ffi::CString::new(s(&path)).unwrap();
    // SAFETY: the name is a live NUL-terminated string.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let _reader = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
    for mode in ["-n", "-y"] {
        let out = retina(&d, &[mode, "-i", "in.mp4", "-frames:v", "1", "job%d.png"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(std::fs::metadata(&path).unwrap().file_type().is_fifo());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn progress_cannot_share_a_pipe_with_media() {
    let d = source("pipe-alias");
    std::os::unix::fs::symlink("/dev/stdout", d.join("stream")).unwrap();
    let out = retina(&d, &["-n", "-i", "in.mp4", "-progress", "stream", "-frames:v", "1", "-f", "image2pipe", "-"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn no_overwrite_still_applies_at_commit() {
    use std::io::Read;
    let d = source("late-create");
    for name in ["late.txt", "late.png"] {
        // Fill a pipe so the process has reserved the names but cannot commit.
        let mut child = Command::new(BIN)
            .current_dir(&d)
            .args([
                "-n",
                "-v",
                "error",
                "-i",
                "in.mp4",
                "-progress",
                "late.txt",
                "-frames:v",
                "1",
                "late.png",
                "-an",
                "-vf",
                "scale=640:360",
                "-f",
                "rawvideo",
                "-",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdout.as_mut().unwrap().read_exact(&mut [0]).unwrap();
        std::fs::write(d.join(name), b"keep").unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{name}");
        assert_eq!(std::fs::read(d.join(name)).unwrap(), b"keep");
        for file in ["late.txt", "late.png"] {
            let _ = std::fs::remove_file(d.join(file));
        }
    }
}

#[test]
fn empty_media_preserves_every_output_and_report() {
    let d = source("empty");
    for name in ["saved.mp4", "poster.png", "sound.m4a", "j", "progress"] {
        std::fs::write(d.join(name), b"keep").unwrap();
    }
    let job = &["-y", "-i", "in.mp4", "-c", "copy", "saved.mp4", "-progress", "progress", "-retina_json", "j"][..];
    for tail in [
        &["-ss", "100", "-frames:v", "1", "poster.png"][..],
        &["-ss", "100", "-vn", "sound.m4a"],
        &["-vf", "select=0", "-frames:v", "1", "poster.png"],
        &["-vf", "select=0", "p%d.png"],
    ] {
        keeps(&d, &[job, tail].concat(), 1, "empty");
    }
    ok(&d, &["-i", "in.mp4", "-an", "-vf", "select=0", "-f", "null", "-"]);
}

#[test]
fn contradictory_overwrite_flags_are_rejected_in_either_order() {
    let d = source("overwrite-flags");
    for name in ["old.mp4", "j"] {
        std::fs::write(d.join(name), b"keep").unwrap();
    }
    for (a, b) in [("-n", "-y"), ("-y", "-n")] {
        keeps(&d, &[a, "-i", "in.mp4", "-c", "copy", "old.mp4", b, "-retina_json", "j"], 1, "both -y and -n");
        keeps(&d, &[a, b, "-i", "in.mp4", "-frames:v", "1", "-f", "image2pipe", "-"], 1, "both -y and -n");
    }
    ok(&d, &["-n", "-n", "-i", "in.mp4", "-c", "copy", "new.mp4"]);
    ok(&d, &["-y", "-y", "-i", "in.mp4", "-c", "copy", "old.mp4"]);
}

#[test]
fn copied_audio_refuses_video_limits() {
    let d = source("copy-limits");
    std::fs::write(d.join("old.mp4"), b"keep").unwrap();
    ok(&d, &["-i", "in.mp4", "-an", "-t", "1", "short.mp4"]);
    for options in
        [&["-vf", "trim=duration=1", "-shortest"][..], &["-i", "short.mp4", "-map", "1:v", "-map", "0:a", "-shortest"], &["-frames:v", "2"], &["-fs", "3000"]]
    {
        keeps(&d, &[&["-y", "-i", "in.mp4"][..], options, &["-c:a", "copy", "old.mp4"]].concat(), 69, "-c:a copy");
    }
}

fn probe_streams(d: &Path) -> Vec<serde_json::Value> {
    let probe = Command::new(BIN).current_dir(d).args(["probe", "-v", "error", "-show_streams", "-of", "json", "out.mp4"]).output().unwrap();
    assert!(probe.status.success());
    let mut info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    serde_json::from_value(info["streams"].take()).unwrap()
}

#[test]
fn copy_keeps_the_intersection_of_input_and_output_windows() {
    let d = source("copy-window");
    for codec in ["-c", "-c:a"] {
        // An output seek before the input window cannot restore excluded packets.
        ok(&d, &["-y", "-ss", "0.5", "-i", "in.mp4", "-ss", "-0.25", "-t", "0.75", codec, "copy", "out.mp4"]);
        let streams = probe_streams(&d);
        assert_eq!(streams.len(), 2);
        for stream in streams {
            let time = |key: &str| stream[key].as_str().unwrap().parse::<f64>().unwrap();
            assert!(time("start_time").abs() < 0.001 && (time("duration") - 0.5).abs() < 0.04, "{codec}: {stream:?}");
        }
        ok(&d, &["-y", "-ss", "0.5", "-i", "in.mp4", "-ss", "0", "-t", "0.5", codec, "copy", "control.mp4"]);
        for stream in ["-an", "-vn"] {
            let digest = |file: &str| ok(&d, &["-i", file, stream, "-f", "md5", "-"]).stdout;
            assert_eq!(digest("out.mp4"), digest("control.mp4"), "{codec} {stream}");
        }
        for (input, output, want) in [
            (&["-t", "1"][..], &["-t", "1.75"][..], 1.0),
            (&["-ss", "0.25", "-t", "1"], &["-ss", "0.5", "-t", "1.5"], 0.5),
            (&["-ss", "0.25", "-to", "1.25"], &["-ss", "0.5"], 0.5),
            (&["-t", "1.5"], &["-ss", "0.25", "-to", "0.75"], 0.5),
            (&["-t", "1.5"], &["-t", "0.5"], 0.5),
        ] {
            ok(&d, &[&["-y"][..], input, &["-i", "in.mp4"], output, &[codec, "copy", "out.mp4"]].concat());
            let streams = probe_streams(&d);
            assert_eq!(streams.len(), 2);
            for s in streams {
                let duration: f64 = s["duration"].as_str().unwrap().parse().unwrap();
                assert!((duration - want).abs() < 0.04, "{codec} {input:?} {output:?}: {s}");
            }
        }
    }
}

#[test]
fn null_progress_counts_indexed_and_filtered_video() {
    let d = source("null-count");
    for (options, count) in [(&[][..], 24), (&["-frames:v", "2"], 2), (&["-vf", "null"], 24)] {
        let o = ok(&d, &[&["-y", "-v", "info", "-i", "in.mp4", "-an"][..], options, &["-progress", "pipe:1", "-retina_json", "j", "-f", "null", "-"]].concat());
        assert!(o.stdout.starts_with(format!("frame={count}\n").as_bytes()));
        assert!(String::from_utf8_lossy(&o.stderr).contains(&format!("frame={count:5} ")));
        let report: serde_json::Value = serde_json::from_slice(&files(&d)["j"]).unwrap();
        assert_eq!(report["outputs"][0]["video_frames"], count);
    }
}

#[test]
fn image_progress_counts_concrete_files() {
    let d = source("image-count");
    for (path, count, names) in [("p%d.png", "2", &["p1.png", "p2.png"][..]), ("one.png", "1", &["one.png"])] {
        let o = ok(&d, &["-y", "-i", "in.mp4", "-frames:v", count, "-retina_json", "j", "-progress", "pipe:1", path]);
        let result = files(&d);
        let size: usize = names.iter().map(|n| result[*n].len()).sum();
        assert!(size > 0);
        assert!(String::from_utf8_lossy(&o.stdout).contains(&format!("total_size={size}\n")));
        let report: serde_json::Value = serde_json::from_slice(&result["j"]).unwrap();
        assert_eq!(report["outputs"][0]["bytes"], size);
    }
}

#[test]
fn webp_loop_count_is_checked_and_written() {
    let d = source("webp-loop");
    for value in ["-1", "65536", "99999"] {
        keeps(&d, &["-i", "in.mp4", "-frames:v", "3", "-loop", value, "a.webp"], 1, "loop");
    }
    for value in ["0", "1", "65535"] {
        ok(&d, &["-y", "-i", "in.mp4", "-frames:v", "3", "-loop", value, "a.webp"]);
        let bytes = std::fs::read(d.join("a.webp")).unwrap();
        let anim = bytes.windows(14).find(|b| b.starts_with(b"ANIM")).unwrap();
        assert_eq!(u16::from_le_bytes([anim[12], anim[13]]), value.parse::<u16>().unwrap());
    }
}

#[test]
fn update_is_a_checked_boolean() {
    let d = source("update");
    ok(&d, &["-i", "in.mp4", "-frames:v", "2", "p%d.png"]);
    let frames = files(&d);
    assert!(frames["p1.png"] != frames["p2.png"]);
    for value in ["false", "0", "off", "no"] {
        keeps(&d, &["-i", "in.mp4", "-frames:v", "2", "-update", value, "last.png"], 1, "more than one picture");
    }
    keeps(&d, &["-i", "in.mp4", "-frames:v", "1", "-update", "garbage", "last.png"], 1, "update");
    for value in ["true", "1", "on", "yes"] {
        ok(&d, &["-y", "-i", "in.mp4", "-frames:v", "2", "-update", value, "last.png"]);
        assert!(files(&d)["last.png"] == frames["p2.png"]);
    }
}

#[test]
fn unqualified_codec_only_applies_to_selected_streams() {
    let d = source("codec-selection");
    for select in [&["-an"][..], &["-map", "0:v"]] {
        ok(&d, &[&["-y", "-i", "in.mp4"][..], select, &["-c", "libx264", "out.mp4"]].concat());
        let streams = probe_streams(&d);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0]["codec_name"], "h264");
        assert_eq!(streams[0]["nb_frames"], "24");
    }
    keeps(&d, &["-y", "-i", "in.mp4", "-c", "libx264", "out.mp4"], 69, "audio encoder");
}

#[test]
fn copied_cuts_refuse_absolute_timestamps() {
    let d = source("copy-absolute");
    std::fs::write(d.join("out.mp4"), b"keep").unwrap();
    for codec in ["-c:a", "-c"] {
        keeps(&d, &["-y", "-copyts", "-ss", "0.5", "-t", "1", "-i", "in.mp4", "-ss", "0.5", "-to", "1", codec, "copy", "out.mp4"], 69, "-copyts");
    }
}

#[test]
fn input_duration_takes_precedence_over_stop_time() {
    let d = source("duration-precedence");
    for codec in ["-c", "-c:a"] {
        for input in [["-t", "1", "-to", "0.5"], ["-to", "0.5", "-t", "1"]] {
            ok(&d, &[&["-y"][..], &input, &["-i", "in.mp4", codec, "copy", "out.mp4"]].concat());
            for stream in probe_streams(&d) {
                let duration: f64 = stream["duration"].as_str().unwrap().parse().unwrap();
                assert!((duration - 1.0).abs() < 0.04, "{codec}: {stream:?}");
            }
        }
    }
}

#[test]
fn zero_frame_limits_preserve_audio_and_filtered_images() {
    let d = source("zero-frames");
    for name in ["j", "out.m4a", "out.png"] {
        std::fs::write(d.join(name), b"keep").unwrap();
    }
    let job = &["-y", "-i", "in.mp4", "-retina_json", "j"][..];
    keeps(&d, &[job, &["-vn", "-frames:a", "0", "out.m4a"]].concat(), 1, "empty");
    for filter in ["reverse", "fps=6", "thumbnail=10"] {
        keeps(&d, &[job, &["-vf", filter, "-frames:v", "0", "out.png"]].concat(), 1, "empty");
    }
}

#[test]
fn shortest_reports_the_trimmed_audio() {
    let d = source("shortest-reports");
    let o = ok(&d, &["-i", "in.mp4", "-c:a", "aac", "-frames:v", "3", "-shortest", "-retina_json", "j", "-progress", "pipe:1", "out.mp4"]);
    for stream in probe_streams(&d) {
        let duration: f64 = stream["duration"].as_str().unwrap().parse().unwrap();
        assert!((duration - 0.25).abs() < 0.001, "{stream:?}");
    }
    let report: serde_json::Value = serde_json::from_slice(&files(&d)["j"]).unwrap();
    assert_eq!(report["outputs"][0]["audio_samples"], 11025);
    assert!(String::from_utf8_lossy(&o.stdout).contains("out_time_us=250000\n"));
}

#[test]
fn null_progress_sums_mapped_streams() {
    let d = source("null-maps");
    ok(&d, &["-i", "in.mp4", "-an", "-t", "1", "short.mp4"]);
    for (a, b) in [("0:v", "1:v"), ("1:v", "0:v")] {
        for (limit, frames) in [(&[][..], 36), (&["-frames:v", "2"], 4)] {
            let o = ok(
                &d,
                &[
                    &["-y", "-i", "in.mp4", "-i", "short.mp4", "-map", a, "-map", b][..],
                    limit,
                    &["-progress", "pipe:1", "-retina_json", "j", "-f", "null", "-"],
                ]
                .concat(),
            );
            assert!(o.stdout.starts_with(format!("frame={frames}\n").as_bytes()));
            let report: serde_json::Value = serde_json::from_slice(&files(&d)["j"]).unwrap();
            assert_eq!(report["outputs"][0]["video_frames"], frames);
        }
    }
}

#[test]
fn null_progress_includes_the_last_frame_duration() {
    let d = source("null-time");
    for (limit, end) in [(&[][..], 2000000), (&["-frames:v", "3"], 250000)] {
        let o = ok(&d, &[&["-i", "in.mp4", "-an"][..], limit, &["-progress", "pipe:1", "-f", "null", "-"]].concat());
        assert!(String::from_utf8_lossy(&o.stdout).contains(&format!("out_time_us={end}\n")));
    }
}

#[test]
fn image_pipe_counts_sent_bytes() {
    let d = source("pipe-size");
    let o = ok(&d, &["-i", "in.mp4", "-frames:v", "2", "-f", "image2pipe", "-c:v", "png", "-retina_json", "j", "-progress", "p", "pipe:1"]);
    assert!(!o.stdout.is_empty());
    let result = files(&d);
    let report: serde_json::Value = serde_json::from_slice(&result["j"]).unwrap();
    assert_eq!(report["outputs"][0]["bytes"], o.stdout.len());
    assert!(String::from_utf8_lossy(&result["p"]).contains(&format!("total_size={}\n", o.stdout.len())));
}
