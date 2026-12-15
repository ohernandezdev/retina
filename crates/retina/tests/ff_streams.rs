//! Which streams an output gets, in what order and with which tags.
//! The expected selections are FFmpeg 8.0.1's on the same files; a stream it would write and
//! Retina cannot must stop the command with exit 69 and be named.

mod common;
use common::{tmp, BIN};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN).current_dir(dir).args(["-v", "warning", "-y"]).args(args).stdin(Stdio::null()).output().unwrap()
}

/// `kind:language:title` of every stream of a file, in order, as `retina probe` lists them.
fn streams(dir: &Path, name: &str) -> Vec<String> {
    let args = ["probe", "-v", "error", "-show_entries", "stream=codec_type:stream_tags=language,title", "-of", "json", name];
    let o = Command::new(BIN).current_dir(dir).args(args).output().unwrap();
    assert!(o.status.success(), "{name}: {}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let tag = |s: &serde_json::Value, k: &str| s["tags"][k].as_str().unwrap_or("").to_string();
    v["streams"].as_array().unwrap().iter().map(|s| format!("{}:{}:{}", &s["codec_type"].as_str().unwrap()[..1], tag(s, "language"), tag(s, "title"))).collect()
}

fn tag(dir: &Path, name: &str, key: &str) -> String {
    let entries = format!("format_tags={key}:stream_tags={key}");
    let args = ["probe", "-v", "error", "-show_entries", &entries, "-of", "default=nw=1:nk=1", name];
    String::from_utf8(Command::new(BIN).current_dir(dir).args(args).output().unwrap().stdout).unwrap().trim().to_string()
}

/// Links the fixtures under short names.
fn setup(name: &str) -> PathBuf {
    let d = tmp("ff_streams", name);
    for (from, to) in [("streams.mp4", "m.mp4"), ("streams.mkv", "m.mkv"), ("cover.mp3", "cover.mp3")] {
        std::fs::copy(fixture(from), d.join(to)).unwrap();
    }
    let o = run(&d, &["-i", "m.mp4", "-map", "0:v:0", "-map", "0:a:0", "-c", "copy", "one.mp4"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    d
}

#[test]
fn every_stream_ffmpeg_selects_is_written_or_named() {
    let d = setup("select");
    // (arguments, the streams written) or (arguments, what the refusal names).
    let cases: &[(&str, Result<&[&str], &str>)] = &[
        // The streams marked as default: the first picture and the first sound.
        ("-i m.mp4 o.mp4", Ok(&["v:eng:", "a:eng:"])),
        ("-i m.mp4 -c copy o.mp4", Ok(&["v:eng:", "a:eng:"])),
        ("-i m.mkv -sn o.mkv", Ok(&["v:eng:Angle", "a:eng:Speech"])),
        ("-i m.mkv o.wav", Ok(&["a::"])),
        // Matroska and WebM take a subtitle by themselves; MP4 does not.
        ("-i m.mkv o.mkv", Err("stream #0:5, subtitle (subrip, eng)")),
        ("-i m.mkv o.webm", Err("stream #0:5, subtitle (subrip, eng)")),
        ("-i m.mkv o.ogg", Err("hold no video here")),
        // -map of everything, of a kind, of one.
        ("-i m.mp4 -map 0 -c copy o.mp4", Err("stream #0:1, video (h264, deu)")),
        ("-i m.mp4 -map 0:v:0 -map 0:a -c copy o.mp4", Err("stream #0:3, audio (aac, spa): only the first audio track")),
        ("-i m.mp4 -map 0:v:0 -map 0:a -c:a aac o.mp4", Err("stream #0:3, audio (aac, spa)")),
        ("-i m.mp4 -map 0:v:0 -map 0:a -c:v copy -c:a aac o.mp4", Err("stream #0:3, audio (aac, spa)")),
        ("-i m.mp4 -map 0:a:1 o.wav", Err("stream #0:3, audio (aac, spa)")),
        ("-i m.mp4 -map 0:v:0 -map 0:s -c copy o.mp4", Err("stream #0:5, subtitle (mov_text, eng)")),
        ("-i m.mp4 -map 0:v:0 -map 0:v:0 o.mp4", Err("2 video streams")),
        ("-i m.mkv -filter_complex [0:a:1]volume=2[a] -map [a] o.wav", Err("stream #0:3, audio (aac, spa)")),
        ("-i m.mp4 -map 0:0 -map 0:2 -c copy o.mp4", Ok(&["v:eng:", "a:eng:"])),
        ("-i m.mp4 -map 0 -map -0:s -map -0:v:1 -map -0:3 -map -0:4 o.mp4", Ok(&["v:eng:", "a:eng:"])),
        ("-i m.mp4 -map 0:m:language:eng -sn o.mp4", Ok(&["v:eng:", "a:eng:"])),
        ("-i m.mp4 -map 0:v:0 -map 0:a:7? o.mp4", Ok(&["v:eng:"])),
        // The order of the maps is the order of the tracks, copied or not.
        ("-i one.mp4 -map 0:a -map 0:v -c copy o.mp4", Ok(&["a:eng:", "v:eng:"])),
        ("-i one.mp4 -map 0:a -map 0:v o.mp4", Ok(&["a:eng:", "v:eng:"])),
        ("-i one.mp4 -map 0:a -map 0:v o.mkv", Ok(&["a:eng:", "v:eng:"])),
        ("-i one.mp4 -map 0:a -map 0:v -c:v copy -c:a aac o.mp4", Ok(&["a:eng:", "v:eng:"])),
        // An output of the complex graph without a name joins what is mapped.
        ("-i one.mp4 -filter_complex [0:v]hflip -map 0:a o.mp4", Ok(&["v::", "a:eng:"])),
        // A cover is a picture: FLAC and Ogg would hold it.
        ("-i cover.mp3 o.wav", Ok(&["a::"])),
        ("-i cover.mp3 o.flac", Err("cover picture (mjpeg)")),
        ("-i cover.mp3 -vn o.flac", Ok(&["a::"])),
        ("-i cover.mp3 o.m4a", Err("cover picture (mjpeg)")),
        // Formats that hold one stream here.
        ("-i one.mp4 -f framemd5 o.txt", Err("leave the sound out with -an")),
        ("-i one.mp4 -map 0 o.wav", Err("hold no video")),
        // The sound alone, copied.
        ("-i one.mp4 -vn -c:a copy o.m4a", Ok(&["a:eng:"])),
    ];
    for (line, want) in cases {
        let args: Vec<&str> = line.split(' ').collect();
        let out = args.last().unwrap();
        let _ = std::fs::remove_file(d.join(out));
        let o = run(&d, &args);
        let err = String::from_utf8_lossy(&o.stderr);
        match want {
            Ok(want) => {
                assert!(o.status.success(), "{line}: {err}");
                let got: Vec<String> = streams(&d, out).iter().map(|s| s.replace(":und:", "::")).collect();
                assert_eq!(&got, want, "{line}");
            }
            Err(names) => {
                assert_eq!(o.status.code(), Some(69), "{line}: {err}");
                assert!(err.contains(names), "{line}: {err}");
                assert!(!d.join(out).exists(), "{line} left a file");
            }
        }
    }
}

/// An option with a specifier reaches the stream it names and no other.
#[test]
fn options_reach_the_stream_they_name() {
    let d = setup("options");
    let tagged = |args: &str, want: &[&str]| {
        let args: Vec<&str> = args.split(' ').collect();
        let o = run(&d, &[&["-i", "one.mp4"], &args[..]].concat());
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(streams(&d, args.last().unwrap()), want, "{args:?}");
        String::from_utf8_lossy(&o.stderr).into_owned()
    };
    for copy in ["-c copy", "-c:v libx264 -c:a aac"] {
        tagged(&format!("-map 0:a {copy} -metadata:s:0 language=spa o.mp4"), &["a:spa:"]);
        tagged(&format!("-map 0:a {copy} -metadata:s:a:0 language=spa o.mp4"), &["a:spa:"]);
        tagged(&format!("-map 0:a -map 0:v {copy} -metadata:s:0 language=spa o.mp4"), &["a:spa:", "v:eng:"]);
        tagged(&format!("-map 0:v -map 0:a {copy} -metadata:s:1 language=spa o.mp4"), &["v:eng:", "a:spa:"]);
        let err = tagged(&format!("{copy} -metadata:s:v:1 language=spa o.mp4"), &["v:eng:", "a:eng:"]);
        assert!(err.contains("no stream of the output matches: -metadata:s:v:1"), "{err}");
    }
    tagged("-metadata:s:1 title=Voice o.mkv", &["v:eng:", "a:eng:Voice"]);

    // Key frames of a 10-picture encode, forced at 0.3 and 0.6 s.
    let keys = |opt: &str| -> usize {
        let o = run(&d, &["-i", "one.mp4", "-an", "-c:v", "libx264", opt, "0.3,0.6", "k.mp4"]);
        assert!(o.status.success(), "{opt}: {}", String::from_utf8_lossy(&o.stderr));
        let p = Command::new(BIN).current_dir(&d).args(["probe", "-v", "error", "-show_entries", "packet=flags", "-of", "csv=p=0", "k.mp4"]).output().unwrap();
        String::from_utf8(p.stdout).unwrap().lines().filter(|l| l.starts_with('K')).count()
    };
    for (opt, n) in [("", 3), (":0", 3), (":v", 3), (":v:0", 3), (":v:1", 1), (":1", 1), (":a", 1)] {
        assert_eq!(keys(&format!("-force_key_frames{opt}")), n, "-force_key_frames{opt}");
    }
    // Encoder settings, colour tags and sizes.
    let size = |opt: &str, v: &str| {
        assert!(run(&d, &["-i", "one.mp4", "-an", opt, v, "s.mp4"]).status.success(), "{opt}");
        std::fs::metadata(d.join("s.mp4")).unwrap().len()
    };
    let (low, plain) = (size("-crf:v:0", "45"), size("-crf:v:1", "45"));
    assert!(low < plain, "{low} {plain}");
    assert_eq!(size("-crf:0", "45"), low);
    let tagged = |args: &[&str]| {
        assert!(run(&d, &[&["-i", "one.mp4", "-an"], args, &["c.mp4"]].concat()).status.success());
        std::fs::read(d.join("c.mp4")).unwrap()
    };
    let (none, hit) = (tagged(&[]), tagged(&["-color_primaries", "bt2020"]));
    assert!(none != hit);
    assert!(tagged(&["-color_primaries:v:0", "bt2020"]) == hit && tagged(&["-color_primaries:v:1", "bt2020"]) == none);
    // Forms that are not read say so; nonsense is an error.
    for (spec, code) in [("p:1", 69), ("m:language:eng", 69), ("x", 1), ("v:z", 1)] {
        assert_eq!(run(&d, &["-i", "one.mp4", &format!("-crf:{spec}"), "20", "s.mp4"]).status.code(), Some(code), "{spec}");
    }
}

#[test]
fn tags_come_along_and_are_written_where_the_format_has_them() {
    let d = setup("tags");
    let set = ["-metadata", "title=Tour", "-metadata", "artist=Group", "-metadata", "track=3/9"];
    for out in ["t.wav", "t.flac", "t.opus", "t.m4a", "t.mkv"] {
        let o = run(&d, &[&["-i", "one.mp4", "-vn"], &set[..], &[out]].concat());
        assert!(o.status.success(), "{out}: {}", String::from_utf8_lossy(&o.stderr));
        for (k, v) in [("title", "Tour"), ("artist", "Group"), ("track", "3/9")] {
            assert_eq!(tag(&d, out, k), v, "{out} {k}");
        }
        // And back: the tags of a sound file reach the next one (an Ogg file's are its stream's,
        // which WAV has no place for, as in FFmpeg).
        if out != "t.opus" {
            assert!(run(&d, &["-i", out, "back.flac"]).status.success());
            assert_eq!(tag(&d, "back.flac", "artist"), "Group", "{out}");
        }
    }
    assert!(run(&d, &["-i", "cover.mp3", "-vn", "c.m4a"]).status.success());
    assert_eq!((tag(&d, "c.m4a", "title"), tag(&d, "c.m4a", "comment"), tag(&d, "c.m4a", "track")), ("Tour".into(), "c".into(), "3/9".into()));
    assert!(run(&d, &["-i", "cover.mp3", "-vn", "-map_metadata", "-1", "c.m4a"]).status.success());
    assert_eq!(tag(&d, "c.m4a", "title"), "");
}

/// `-stream_loop` was read and not applied.
#[test]
fn a_looped_input_plays_again() {
    let d = setup("loop");
    let seconds = |name: &str| -> f64 {
        let a = ["probe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", name];
        String::from_utf8(Command::new(BIN).current_dir(&d).args(a).output().unwrap().stdout).unwrap().trim().parse().unwrap()
    };
    for (args, want) in [
        ("-stream_loop 2 -i one.mp4 o.mp4", 3.0),
        ("-stream_loop 2 -i one.mp4 -c copy o.mp4", 3.0),
        ("-stream_loop -1 -i one.mp4 -t 2.5 o.mp4", 2.5),
        ("-stream_loop -1 -t 2.5 -i one.mp4 o.mp4", 2.5),
        ("-stream_loop -1 -i cover.mp3 -i one.mp4 -map 1:v -map 0:a -c:v copy -shortest o.mp4", 1.0),
        ("-stream_loop 1 -i cover.mp3 o.wav", 2.0),
    ] {
        let o = run(&d, &args.split(' ').collect::<Vec<_>>());
        assert!(o.status.success(), "{args}: {}", String::from_utf8_lossy(&o.stderr));
        let got = seconds(args.split(' ').next_back().unwrap());
        assert!((got - want).abs() < 0.25, "{args}: {got}");
    }
}
