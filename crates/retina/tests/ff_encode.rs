//! Family C of the FFmpeg-compatible command line (encode, cut, export), end to end on the
//! `retina` binary. No FFmpeg: inputs come from Retina's own `lavfi` test source and outputs
//! are read back with `retina probe` and Retina's decoders.

mod common;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_retina");

fn tmp(name: &str) -> PathBuf {
    common::bounded();
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("retina_ff_encode").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(dir: &Path, args: &[&str]) {
    let o = Command::new(BIN).args(args).current_dir(dir).output().unwrap();
    assert!(o.status.success(), "retina {args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

fn run_stdin(dir: &Path, args: &[&str], input: &[u8]) {
    let mut c = Command::new(BIN).args(args).current_dir(dir).stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    use std::io::Write;
    c.stdin.take().unwrap().write_all(input).unwrap();
    let o = c.wait_with_output().unwrap();
    assert!(o.status.success(), "retina {args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

/// (codec, width, height, frames counted) of the first video stream, by `retina probe`.
fn probe(path: &Path) -> (String, u64, u64, u64) {
    let o = Command::new(BIN)
        .args([
            "probe",
            "-v",
            "error",
            "-count_frames",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,width,height,nb_read_frames",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(o.status.success(), "probe {}: {}", path.display(), String::from_utf8_lossy(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let s = &v["streams"][0];
    let n = |k: &str| s[k].as_u64().or_else(|| s[k].as_str().and_then(|x| x.parse().ok())).unwrap_or(0);
    (s["codec_name"].as_str().unwrap_or("").to_string(), n("width"), n("height"), n("nb_read_frames"))
}

/// 24 frames of the test source as numbered PNGs.
fn frames(dir: &Path) {
    run(dir, &["-v", "error", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=24:duration=1", "-frames:v", "24", "f_%04d.png"]);
}

/// Encode the PNG sequence with `args` (encoder options and the output name).
fn from_seq(d: &Path, args: &[&str]) {
    let mut a = vec!["-v", "error", "-y", "-framerate", "24", "-i", "f_%04d.png"];
    a.extend_from_slice(args);
    run(d, &a);
}

#[test]
fn png_sequence_to_mp4_webm_mkv() {
    let d = tmp("seq");
    frames(&d);
    from_seq(&d, &["-c:v", "libx264", "-crf", "20", "-g", "12", "-pix_fmt", "yuv420p", "a.mp4"]);
    assert_eq!(probe(&d.join("a.mp4")), ("h264".into(), 320, 240, 24));
    from_seq(&d, &["-c:v", "libx264", "a.mkv"]);
    assert_eq!(probe(&d.join("a.mkv")), ("h264".into(), 320, 240, 24));
    // A bit rate, baseline profile and -fs.
    from_seq(&d, &["-c:v", "libx264", "-b:v", "300k", "-maxrate", "300k", "-profile:v", "baseline", "b.mp4"]);
    assert_eq!(probe(&d.join("b.mp4")).3, 24);
    from_seq(&d, &["-c:v", "libx264", "-qp", "0", "-fs", "8k", "c.mp4"]);
    let n = probe(&d.join("c.mp4")).3;
    assert!(n > 0 && n < 24, "-fs kept {n} frames");
    assert!(std::fs::metadata(d.join("c.mp4")).unwrap().len() < 12_000);
    // libvpx is built on Linux and macOS only (Windows builds have no VP8/VP9 encoder).
    if cfg!(windows) {
        return;
    }
    from_seq(&d, &["-c:v", "libvpx-vp9", "-crf", "32", "-b:v", "0", "-deadline", "realtime", "-cpu-used", "8", "a.webm"]);
    assert_eq!(probe(&d.join("a.webm")), ("vp9".into(), 320, 240, 24));
    from_seq(&d, &["-c:v", "libvpx", "-b:v", "500k", "a8.webm"]);
    assert_eq!(probe(&d.join("a8.webm")), ("vp8".into(), 320, 240, 24));
}

/// Bytes of every packet of the first video stream, by `retina probe`.
fn packet_sizes(path: &Path) -> Vec<u64> {
    let o = Command::new(BIN)
        .args(["probe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=size", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    assert!(o.status.success(), "probe {}: {}", path.display(), String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap().lines().filter_map(|l| l.trim().parse().ok()).collect()
}

/// `-fs` holds for the packets: the file keeps those that fit under the limit, never the one
/// that crossed it (its size depends on the encoder's threads, so a crossing packet made the
/// file's size depend on the CPU count) nor those an encoder still held in its look-ahead
/// (VP9's lag, flushed at the end).
#[test]
fn fs_keeps_only_the_packets_under_the_limit() {
    let d = tmp("fs");
    frames(&d);
    let mut cases: Vec<(&str, Vec<&str>)> = vec![("h.mp4", vec!["-c:v", "libx264", "-qp", "0"]), ("h.mkv", vec!["-c:v", "libx264", "-qp", "0"])];
    if !cfg!(windows) {
        cases.push(("v9.webm", vec!["-c:v", "libvpx-vp9", "-crf", "20", "-b:v", "0", "-deadline", "good", "-cpu-used", "8"]));
        cases.push(("v8.webm", vec!["-c:v", "libvpx", "-b:v", "2M"]));
    }
    for (name, enc) in cases {
        // Without the limit; the limit is then the first (key) frame and half of the others.
        let full = format!("full_{name}");
        let mut a = enc.clone();
        a.push(&full);
        from_seq(&d, &a);
        let all = packet_sizes(&d.join(&full));
        let lim = all[0] + all[1..].iter().sum::<u64>() / 2;
        let lim_s = lim.to_string();

        let mut a = enc.clone();
        a.extend_from_slice(&["-fs", &lim_s, name]);
        from_seq(&d, &a);
        let got = packet_sizes(&d.join(name));
        let sum: u64 = got.iter().sum();
        assert!(got.len() > 1 && got.len() < all.len(), "{name}: {} of {} packets", got.len(), all.len());
        assert!(sum <= lim, "{name}: packets {sum} bytes over -fs {lim}: {got:?}");
        // The packets are those of the run without the limit, and the next one would not have
        // fitted: the limit is used, not undershot.
        assert_eq!(got[..], all[..got.len()], "{name}");
        assert!(sum + all[got.len()] > lim, "{name}: stopped early at {sum} bytes ({got:?} of {all:?})");
        // Only the container's index and headers come on top.
        let file = std::fs::metadata(d.join(name)).unwrap().len();
        assert!(file <= lim + 2_000, "{name}: file {file} bytes for -fs {lim}");
    }
}

#[test]
fn glob_start_number_pipe_and_raw_inputs() {
    let d = tmp("inputs");
    frames(&d);
    run(&d, &["-v", "error", "-y", "-framerate", "24", "-pattern_type", "glob", "-i", "f_*.png", "-c:v", "libx264", "g.mp4"]);
    assert_eq!(probe(&d.join("g.mp4")).3, 24);
    run(&d, &["-v", "error", "-y", "-framerate", "24", "-start_number", "5", "-i", "f_%04d.png", "-c:v", "libx264", "s.mp4"]);
    assert_eq!(probe(&d.join("s.mp4")).3, 20);
    // image2pipe: the PNG files one after the other on stdin.
    let mut cat = vec![];
    for i in 1..=24 {
        cat.extend(std::fs::read(d.join(format!("f_{i:04}.png"))).unwrap());
    }
    run_stdin(&d, &["-v", "error", "-y", "-f", "image2pipe", "-vcodec", "png", "-framerate", "24", "-i", "-", "-c:v", "libx264", "p.mp4"], &cat);
    assert_eq!(probe(&d.join("p.mp4")), ("h264".into(), 320, 240, 24));
    // rawvideo: RGBA frames of a stated size.
    run(&d, &["-v", "error", "-y", "-i", "p.mp4", "-pix_fmt", "rgba", "-f", "rawvideo", "frames.rgba"]);
    let raw = std::fs::read(d.join("frames.rgba")).unwrap();
    assert_eq!(raw.len(), 320 * 240 * 4 * 24);
    run_stdin(
        &d,
        &["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", "320x240", "-framerate", "24", "-i", "-", "-c:v", "libx264", "r.mp4"],
        &raw,
    );
    assert_eq!(probe(&d.join("r.mp4")).3, 24);
}

#[test]
fn gif_with_palette_has_at_most_the_palette() {
    let d = tmp("gif");
    frames(&d);
    run(
        &d,
        &[
            "-v",
            "error",
            "-y",
            "-framerate",
            "24",
            "-i",
            "f_%04d.png",
            "-vf",
            "fps=12,split[a][b];[a]palettegen=max_colors=32[p];[b][p]paletteuse=dither=bayer",
            "o.gif",
        ],
    );
    let bytes = std::fs::read(d.join("o.gif")).unwrap();
    let mut dec = gif::DecodeOptions::new();
    dec.set_color_output(gif::ColorOutput::Indexed);
    let mut r = dec.read_info(std::io::Cursor::new(bytes)).unwrap();
    let mut n = 0;
    while let Some(local) = r.read_next_frame().unwrap().map(|f| f.palette.clone()) {
        let pal = local.or_else(|| r.global_palette().map(|p| p.to_vec())).unwrap();
        assert!(pal.len() / 3 <= 32, "frame {n} has {} colours", pal.len() / 3);
        n += 1;
    }
    assert_eq!(n, 12);
}

#[test]
fn metadata_and_thumbnail() {
    let d = tmp("meta");
    frames(&d);
    run(&d, &["-v", "error", "-y", "-framerate", "24", "-i", "f_%04d.png", "-metadata", "title=Demo", "-c:v", "libx264", "t.mp4"]);
    let o = Command::new(BIN).args(["probe", "-v", "error", "-show_entries", "format_tags=title", "-of", "csv=p=0"]).arg(d.join("t.mp4")).output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    let raw = std::fs::read(d.join("t.mp4")).unwrap();
    assert!(raw.windows(4).any(|w| w == b"Demo"), "title not written (probe said {text:?})");
    run(&d, &["-v", "error", "-y", "-framerate", "24", "-i", "f_%04d.png", "-vf", "thumbnail=n=8,scale=160:-2", "-frames:v", "1", "th.png"]);
    assert!(d.join("th.png").exists());
}

#[test]
fn output_ss_starts_mp4_video_on_the_encoders_tick_in_whole_milliseconds() {
    // av1_opus.webm: 24 fps in Matroska's 1/1000. With `-ss 0.97` the first picture kept (1.000 s)
    // is 0.72 of a tick after the cut: FFmpeg's frame sync puts it on tick 1 (0.041667 s) and its
    // MP4 muxer writes that delay as an empty edit of whole milliseconds rounded down (41 ms;
    // ffprobe: 0.041016 in the track's 1/12288). Retina used to round the tick to the source's
    // milliseconds first (0.042 s, then 0.457667 s long). Measured with FFmpeg 8.
    let dir = tmp("output_ss_tick");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/av1_opus.webm");
    run(&dir, &["-v", "error", "-y", "-i", src.to_str().unwrap(), "-ss", "0.97", "-t", "0.5", "out.mp4"]);
    let o = Command::new(BIN)
        .args(["probe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=start_time,duration", "-of", "csv=p=0", "out.mp4"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let line = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let v: Vec<f64> = line.split(',').map(|x| x.parse().unwrap()).collect();
    assert!((v[0] - 0.041).abs() < 0.0005 && (v[1] - 0.458333).abs() < 0.0005, "start, duration: {line} (FFmpeg: 0.041016, 0.458333)");
}
