//! What each FFmpeg option does to the file, or that the command says it does nothing:
//! `ff/options.rs` has the table, docs/REFERENCE.md shows it.

mod common;
use common::{s, tmp, BIN};
use retina::media::mp4::{Kind, Mp4};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// 60 frames of 160x120 at 25 fps made by a generated source, with a tone and some tags.
fn source(dir: &Path) -> PathBuf {
    let p = dir.join("in.mp4");
    let o = ff(
        dir,
        &[
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=25:duration=2.4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2.4",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "-metadata",
            "title=Un título",
            "-metadata",
            "artist=A",
            "-metadata:s:a:0",
            "language=fra",
            "-metadata:s:v:0",
            "language=deu",
            s(&p),
        ],
    );
    assert!(o.status.success(), "{}", err(&o));
    p
}

fn ff(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN).current_dir(dir).args(args).output().unwrap()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

/// Encode 2 s of the source with `opts` into `name`; its log at the warning level.
fn encode(dir: &Path, opts: &[&str], name: &str) -> (Mp4, String) {
    let mut a = vec!["-v", "warning", "-y", "-i", "in.mp4", "-t", "2"];
    a.extend(opts);
    a.push(name);
    let o = ff(dir, &a);
    assert!(o.status.success(), "{opts:?}: {}", err(&o));
    (Mp4::open(&dir.join(name)).unwrap(), err(&o))
}

fn keys(m: &Mp4) -> Vec<usize> {
    m.video().unwrap().samples.iter().enumerate().filter(|(_, s)| s.sync).map(|(i, _)| i).collect()
}

fn lang(m: &Mp4, k: Kind) -> String {
    String::from_utf8_lossy(&m.tracks.iter().find(|t| t.kind == k).unwrap().language).to_string()
}

fn probe(dir: &Path, file: &str, entries: &str) -> String {
    let o = Command::new(BIN).current_dir(dir).args(["probe", "-v", "error", "-show_entries", entries, "-of", "csv=p=0", file]).output().unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

#[test]
fn key_frames_colour_and_shape() {
    let d = tmp("ff_options", "video");
    source(&d);
    let x264 = ["-c:v", "libx264"];
    let with = |o: &[&str], n: &str| encode(&d, &[&x264[..], o].concat(), n).0;
    assert_eq!(keys(&with(&[], "base.mp4")), [0]);
    assert_eq!(keys(&with(&["-force_key_frames", "expr:gte(t,n_forced*0.5)"], "e.mp4")), [0, 13, 25, 38]);
    assert_eq!(keys(&with(&["-force_key_frames", "0.5,1.2"], "t.mp4")), [0, 13, 30]);
    assert_eq!(keys(&with(&["-x264-params", "keyint=20:scenecut=0"], "k.mp4")), [0, 20, 40]);
    with(&["-aspect", "16:9"], "a.mp4");
    assert_eq!(probe(&d, "a.mp4", "stream=sample_aspect_ratio,display_aspect_ratio").lines().next(), Some("4:3,16:9"));
    with(&["-colorspace", "bt709", "-color_range", "pc"], "c.mp4");
    assert_eq!(probe(&d, "c.mp4", "stream=color_range,color_space").lines().next(), Some("pc,bt709"));
    // The picture is converted with its tag: decoded to RGB, both look the same.
    let rgb = |f: &str| {
        let o = ff(&d, &["-v", "error", "-i", f, "-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]);
        assert!(o.status.success(), "{}", err(&o));
        o.stdout
    };
    let (a, b) = (rgb("base.mp4"), rgb("c.mp4"));
    let mean = a.iter().zip(&b).map(|(x, y)| x.abs_diff(*y) as f64).sum::<f64>() / a.len() as f64;
    assert!(mean < 4.0, "mean difference {mean}");
}

#[test]
fn container_options_and_tags() {
    let d = tmp("ff_options", "container");
    source(&d);
    // The source's tags and languages stay, as with FFmpeg's default -map_metadata.
    let (m, _) = encode(&d, &["-c:v", "libx264"], "keep.mp4");
    assert_eq!((lang(&m, Kind::Video), lang(&m, Kind::Audio)), ("deu".into(), "fra".into()));
    let tags = |f: &str| retina::media::tags::global(&d.join(f));
    assert_eq!(tags("keep.mp4"), [("title".into(), "Un título".into()), ("artist".into(), "A".into())]);
    for copy in [false, true] {
        let c: &[&str] = if copy { &["-c", "copy"] } else { &["-c:v", "libx264"] };
        let name = if copy { "copy.mp4" } else { "enc.mp4" };
        let o = [
            c,
            &[
                "-metadata:s:a:0",
                "language=spa",
                "-metadata",
                "title=T",
                "-metadata",
                "artist=",
                "-brand",
                "mp42",
                "-tag:v",
                "avc3",
                "-video_track_timescale",
                "600",
            ],
        ]
        .concat();
        let (m, _) = encode(&d, &o, name);
        assert_eq!((lang(&m, Kind::Video), lang(&m, Kind::Audio)), ("deu".into(), "spa".into()), "{name}");
        assert_eq!(tags(name), [("title".into(), "T".into())], "{name}");
        assert_eq!(&m.major_brand, b"mp42");
        let v = m.video().unwrap();
        assert_eq!((v.timescale, &v.entry().fourcc), (600, b"avc3"), "{name}");
        assert_eq!(v.samples.iter().map(|s| s.duration).sum::<u32>(), 1200, "{name}");
        let (m, _) = encode(&d, &[c, &["-map_metadata", "-1"]].concat(), name);
        assert_eq!((lang(&m, Kind::Video), lang(&m, Kind::Audio), tags(name).len()), ("und".into(), "und".into(), 0), "{name}");
    }
    // A codec name that is not the stream's, as FFmpeg refuses it.
    let o = ff(&d, &["-v", "error", "-y", "-i", "in.mp4", "-c", "copy", "-tag:v", "hvc1", "bad.mp4"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("Tag hvc1 incompatible") && !d.join("bad.mp4").exists(), "{}", err(&o));
}

#[test]
fn ignored_options_say_so_and_the_rest_stops() {
    let d = tmp("ff_options", "ignored");
    source(&d);
    // Tuning of an encoder Retina does not have: one line, at the warning level.
    let (_, log) = encode(
        &d,
        &["-c:v", "libx264", "-preset", "veryfast", "-tune", "film", "-refs", "3", "-bf", "2", "-crf", "20", "-maxrate", "2M", "-bufsize", "4M"],
        "t.mp4",
    );
    assert_eq!(log.lines().count(), 1, "{log}");
    for o in ["-tune film", "-refs 3", "-bf 2", "-bufsize 4M", "-maxrate 2M"] {
        assert!(log.contains(o), "{o}: {log}");
    }
    assert!(!log.contains("preset"), "{log}");
    let o = ff(&d, &["-v", "error", "-y", "-i", "in.mp4", "-t", "0.2", "-c:v", "libx264", "-tune", "film", "t.mp4"]);
    assert!(o.status.success() && o.stderr.is_empty(), "{}", err(&o));
    // Options that change nothing in the file: not a word.
    let quiet = [
        "-c:v",
        "libx264",
        "-threads",
        "2",
        "-strict",
        "-2",
        "-max_muxing_queue_size",
        "999",
        "-flags",
        "+global_header",
        "-fflags",
        "+genpts",
        "-movflags",
        "+faststart",
        "-sc_threshold",
        "0",
        "-bf",
        "0",
    ];
    assert_eq!(encode(&d, &quiet, "q.mp4").1, "");
    // Options that would change it: 69, named, and no file.
    for (opt, v) in [
        ("-movflags", "frag_keyframe+empty_moov"),
        ("-flags", "+ildct"),
        ("-profile:v", "high10"),
        ("-disposition:a:0", "0"),
        ("-map_chapters", "0"),
        ("-use_editlist", "0"),
        ("-frag_duration", "1000"),
        ("-metadata:c:0", "title=x"),
        ("-fpsmax", "10"),
        ("-colorspace", "ycgco"),
    ] {
        let o = ff(&d, &["-v", "error", "-y", "-i", "in.mp4", "-c:v", "libx264", opt, v, "no.mp4"]);
        assert_eq!(o.status.code(), Some(69), "{opt} {v}: {}", err(&o));
        assert!(err(&o).contains(opt.split(':').next().unwrap()), "{opt}: {}", err(&o));
        assert!(!d.join("no.mp4").exists(), "{opt}");
    }
    // Options after the last file.
    let o = ff(&d, &["-v", "warning", "-y", "-i", "in.mp4", "-t", "0.2", "-c:v", "libx264", "t.mp4", "-crf", "10"]);
    assert!(o.status.success() && err(&o).contains("Trailing option(s) found in the command: -crf 10"), "{}", err(&o));
}

#[test]
fn a_file_with_no_output_is_described() {
    let d = tmp("ff_options", "banner");
    source(&d);
    let o = ff(&d, &["-hide_banner", "-i", "in.mp4"]);
    let e = err(&o);
    assert_eq!(o.status.code(), Some(1), "{e}");
    for part in [
        "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'in.mp4':",
        "    title           : Un título",
        "  Duration: 00:00:02.4",
        "Stream #0:0[0x1](deu): Video: h264",
        "160x120",
        "25 fps",
        "Stream #0:1[0x2](fra): Audio: aac (LC)",
        "44100 Hz, mono",
        "At least one output file must be specified",
    ] {
        assert!(e.contains(part), "no {part:?} in:\n{e}");
    }
    let o = Command::new(BIN).current_dir(&d).args(["probe", "in.mp4"]).output().unwrap();
    assert_eq!(o.status.code(), Some(0));
    assert!(o.stdout.is_empty() && err(&o).starts_with("Input #0") && !err(&o).contains("At least"), "{}", err(&o));
    let o = Command::new(BIN).current_dir(&d).args(["probe", "-v", "error", "in.mp4"]).output().unwrap();
    assert!(o.status.success() && o.stderr.is_empty());
}

#[test]
fn lavfi_sources_refuse_what_they_do_not_know() {
    let d = tmp("ff_options", "lavfi");
    for (i, msg) in [
        ("color=foo=1:d=1", "option 'foo'"),
        ("sine=beep_factor=4:d=1", "option 'beep_factor'"),
        ("color=red:d=1,scale=8:8", "without filters"),
        ("mandelbrot=d=1", "'mandelbrot'"), // refused by name before reading options
    ] {
        let o = Command::new(BIN).current_dir(&d).args(["-v", "error", "-f", "lavfi", "-i", i, "-t", "0.1", "-f", "null", "-"]).output().unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(69), "{i}: {err}");
        assert!(err.contains(msg), "{i}: {err}");
    }
    // Positional values, and FFmpeg's frame count (1.01 s at 25 fps: 26 frames).
    let o = Command::new(BIN).current_dir(&d).args(["-v", "error", "-f", "lavfi", "-i", "color=red:16x16:d=1.01", "-f", "rawvideo", "-"]).output().unwrap();
    assert_eq!(o.stdout.len(), 26 * 384);
}

#[test]
fn headerless_pcm_takes_the_sound_of_the_file() {
    let d = tmp("ff_options", "pcm");
    let make = ["-v", "error", "-f", "lavfi", "-i", "color=s=16x16:d=0.5", "-f", "lavfi", "-i", "sine=d=0.5:r=48000", "-c:a", "flac", "a.mp4"];
    assert!(Command::new(BIN).current_dir(&d).args(make).status().unwrap().success());
    for (f, bytes) in [("u8", 1), ("s16le", 2), ("s24le", 3), ("s32le", 4), ("f32le", 4), ("f64le", 8)] {
        let o = Command::new(BIN).current_dir(&d).args(["-v", "error", "-i", "a.mp4", "-f", f, "-"]).output().unwrap();
        assert_eq!(o.stdout.len(), 24_000 * bytes, "{f}: {}", String::from_utf8_lossy(&o.stderr));
    }
}
