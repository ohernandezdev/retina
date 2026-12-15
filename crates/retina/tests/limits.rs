//! Hostile sizes and option values fail with a clear error instead of exhausting memory,
//! overflowing the stack or crashing. Each command runs with
//! its address space capped (Linux) and a time limit, so a regression fails the test instead of
//! taking the machine down.

mod common;
use common::{s, tmp, BIN};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Address space allowed to each command: far below what the unbounded cases needed (one
/// reached 55 GB), far above what a correct run uses.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const CAP_BYTES: u64 = 4 << 30;

fn capped(dir: &Path, args: &[&str]) -> Output {
    let mut c = Command::new(BIN);
    c.current_dir(dir).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // Linux only: macOS rejects RLIMIT_AS (EINVAL), Windows has no such limit; there the
    // commands run uncapped (the fixed code needs little memory either way).
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        c.pre_exec(|| {
            let lim = libc::rlimit { rlim_cur: CAP_BYTES as libc::rlim_t, rlim_max: CAP_BYTES as libc::rlim_t };
            if libc::setrlimit(libc::RLIMIT_AS, &lim) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = c.spawn().unwrap();
    // Drain the pipes on threads so a chatty child cannot block on a full pipe.
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let to = std::thread::spawn(move || {
        let mut v = vec![];
        std::io::Read::read_to_end(&mut out, &mut v).ok();
        v
    });
    let te = std::thread::spawn(move || {
        let mut v = vec![];
        std::io::Read::read_to_end(&mut err, &mut v).ok();
        v
    });
    let t0 = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if t0.elapsed() > Duration::from_secs(300) {
            child.kill().ok();
            panic!("retina {} ran over 300 s", args.join(" "));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Output { status, stdout: to.join().unwrap(), stderr: te.join().unwrap() }
}

/// The command fails cleanly (exit code 1, no signal) with `msg` in its error.
fn fails_with(dir: &Path, args: &[&str], msg: &str) {
    let o = capped(dir, args);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "retina {}: {:?}\n{err}", args.join(" "), o.status);
    assert!(err.contains(msg), "retina {}: expected '{msg}' in:\n{err}", args.join(" "));
}

fn ok(dir: &Path, args: &[&str]) -> Output {
    let o = capped(dir, args);
    assert!(o.status.success(), "retina {}: {:?}\n{}", args.join(" "), o.status, String::from_utf8_lossy(&o.stderr));
    o
}

/// A small H.264 clip made by Retina itself.
fn clip(dir: &Path) -> &'static str {
    ok(dir, &["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=gray:s=64x48:d=1:r=25", "-c:v", "libx264", "in.mp4"]);
    "in.mp4"
}

#[test]
fn huge_picture_sizes_are_refused_before_any_allocation() {
    let d = tmp("limits", "sizes");
    let i = clip(&d);
    std::fs::write(d.join("raw.yuv"), vec![0u8; 1024]).unwrap();
    for (args, msg) in [
        (vec!["-f", "lavfi", "-i", "color=s=100000x100000:d=0.04", "-frames:v", "1", "o1.png"], "Picture size 100000x100000 is invalid"),
        // FFmpeg's rule: 16000x16000 passes, 16384x16384 does not.
        (vec!["-f", "lavfi", "-i", "color=s=16384x16384:d=0.04", "-frames:v", "1", "o2.png"], "Picture size 16384x16384 is invalid"),
        (vec!["-i", i, "-vf", "pad=40000:40000", "-frames:v", "1", "o3.png"], "Picture size 40000x40000 is invalid"),
        (vec!["-i", i, "-vf", "tile=300x300", "-frames:v", "1", "o4.png"], "Picture size 19200x14400 is invalid"),
        (vec!["-filter_complex", "color=s=64x48:d=1,tile=400x400", "-frames:v", "1", "o5.png"], "Picture size 25600x19200 is invalid"),
        (vec!["-f", "rawvideo", "-s", "65536x65536", "-i", "raw.yuv", "-frames:v", "1", "o6.png"], "Picture size 65536x65536 is invalid"),
    ] {
        let mut a = vec!["-hide_banner", "-y"];
        a.extend(args.iter().copied());
        fails_with(&d, &a, msg);
        let out = a.last().unwrap();
        assert!(!d.join(out).exists(), "{out} was created");
    }
}

#[test]
fn drawtext_font_size_is_bounded() {
    let d = tmp("limits", "drawtext");
    let i = clip(&d);
    // fontsize=100000 was an out-of-bounds write in the rasteriser (SIGSEGV).
    fails_with(&d, &["-y", "-i", i, "-vf", "drawtext=fontsize=100000:text=A", "-frames:v", "1", "d1.png"], "fontsize 100000 is out of range");
    fails_with(&d, &["-y", "-i", i, "-vf", "drawtext=fontsize=nan:text=A", "-frames:v", "1", "d2.png"], "invalid value");
    // A long string at a large size would need a mask larger than any picture.
    let long = format!("drawtext=fontsize=4000:text={}", "W".repeat(200));
    fails_with(&d, &["-y", "-i", i, "-vf", &long, "-frames:v", "1", "d3.png"], "too large to draw");
    // The largest size, and sizes that draw nothing, still work.
    ok(&d, &["-v", "error", "-y", "-i", i, "-vf", "drawtext=fontsize=4096:text=W", "-frames:v", "1", "d4.png"]);
    ok(&d, &["-v", "error", "-y", "-i", i, "-vf", "drawtext=fontsize=0:text=A", "-frames:v", "1", "d5.png"]);
    ok(&d, &["-v", "error", "-y", "-i", i, "-vf", "drawtext=fontsize=-5:text=A", "-frames:v", "1", "d6.png"]);
}

#[test]
fn deep_and_long_expressions_do_not_overflow_the_stack() {
    let d = tmp("limits", "expr");
    let i = clip(&d);
    let deep = format!("select={}1{}", "not(".repeat(20_000), ")".repeat(20_000));
    std::fs::write(d.join("deep.txt"), deep).unwrap();
    fails_with(&d, &["-y", "-i", i, "-filter_script:v", "deep.txt", "-frames:v", "1", "e1.png"], "nested deeper than 99");
    // 200,000 terms: a flat chain, evaluated without recursion per term.
    let long = format!("select={}", vec!["1"; 200_000].join("+"));
    std::fs::write(d.join("long.txt"), long).unwrap();
    ok(&d, &["-v", "error", "-y", "-i", i, "-filter_script:v", "long.txt", "-frames:v", "1", "e2.png"]);
}

#[test]
fn extreme_rates_and_lengths_stay_bounded() {
    let d = tmp("limits", "rates");
    // fps=1e308 saturates at FFmpeg's 1001000 fps; the repeats are emitted in chunks.
    // 40,040 repeats of a 320x240 picture: 4.6 GB at once, over the cap, without the chunks.
    // (The source is inside the graph, so the scale cannot move ahead of fps.)
    let o = ok(
        &d,
        &["-v", "error", "-filter_complex", "color=s=320x240:d=0.04:r=25,fps=1e308,scale=16:16", "-t", "0.04", "-f", "rawvideo", "-pix_fmt", "gray", "-"],
    );
    assert_eq!(o.stdout.len(), 40_040 * 256);
    // apad's padding is pulled while -t still wants it.
    ok(&d, &["-v", "error", "-y", "-f", "lavfi", "-i", "sine=d=0.5", "-af", "apad=whole_dur=1000000000", "-t", "1", "a.wav"]);
    let n = std::fs::metadata(d.join("a.wav")).unwrap().len();
    assert!((88_000..90_000).contains(&n), "a.wav is {n} bytes");
}

#[test]
fn long_paddings_go_downstream_in_chunks() {
    let d = tmp("limits", "paddings");
    // 1,500 1080p pictures: 4.7 GB at once.
    let v = "color=s=1920x1080:d=0.04:r=25";
    let o = ok(&d, &["-v", "error", "-filter_complex", &format!("{v},tpad=start_duration=60,scale=16:16"), "-f", "rawvideo", "-pix_fmt", "gray", "-"]);
    assert_eq!(o.stdout.len(), 1501 * 256);
    // A start padding without end, stopped by -t.
    let o = ok(&d, &["-v", "error", "-f", "lavfi", "-i", v, "-vf", "tpad=start=1000000000,scale=16:16", "-t", "2", "-f", "rawvideo", "-pix_fmt", "gray", "-"]);
    assert_eq!(o.stdout.len(), 50 * 256);
    for f in ["adelay=99999999", "adelay=99999999|0"] {
        let o = ok(
            &d,
            &["-v", "error", "-f", "lavfi", "-i", "sine=d=0.5:r=48000", "-af", &format!("aformat=channel_layouts=stereo,{f}"), "-t", "2", "-f", "s16le", "-"],
        );
        assert_eq!(o.stdout.len(), 96_000 * 4, "{f}");
    }
    // concat fills the shorter sound of a segment with silence: 10 hours of it, 13 GB at once.
    let g = "[0]setpts=PTS+36000/TB[v];[v][1][2][3]concat=n=2:v=1:a=1[v2][a]";
    let (video, sound) = ("color=s=16x16:r=1:d=2", "sine=d=0.5:r=48000");
    let inputs: Vec<&str> = [video, sound, video, sound].iter().flat_map(|i| ["-f", "lavfi", "-i", i]).collect();
    ok(&d, &[&["-v", "error"], &inputs[..], &["-filter_complex", g, "-map", "[a]", "-map", "[v2]", "-f", "null", "-"]].concat());
    // psnr: the frames of a longer reference are compared as they come, not held.
    let g = "color=s=640x360:r=25:d=0.4[a];color=s=640x360:r=25:d=600[b];[a][b]psnr";
    let o = ok(&d, &["-filter_complex", g, "-f", "null", "-"]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("average:inf"));
    // A finite padding of more than a minute has its own end.
    let o = ok(&d, &["-v", "error", "-f", "lavfi", "-i", "sine=d=0.5:r=8000", "-af", "apad=pad_dur=300", "-f", "s16le", "-"]);
    assert_eq!(o.stdout.len(), (4_000 + 2_400_000) * 2);
    fails_with(&d, &["-v", "error", "-f", "lavfi", "-i", "sine=d=0.5:r=8000", "-af", "apad", "-f", "null", "-"], "pads without end");
}

#[test]
fn filter_sizes_and_counts_are_bounded() {
    let d = tmp("limits", "counts");
    let i = clip(&d);
    for (f, msg) in [
        ("split=100000", "at most 1024"),
        ("hstack=inputs=100000", "at most 1024"),
        ("tile=2x2:margin=-1", "out of range"),
        ("tile=2x2:padding=99999", "out of range"),
        ("drawtext=text=A:borderw=99999999", "at most 256"),
        ("drawtext=text='%{eif\\:1\\:d\\:70000}'", "at most 4096"),
        ("drawtext=text='%{eif\\:1\\:d\\:abc}'", "invalid number of positions"),
        ("drawtext=text='%{eif\\:1\\:q}'", "invalid format 'q'"),
    ] {
        fails_with(&d, &["-v", "error", "-i", i, "-filter_complex", f, "-f", "null", "-"], msg);
    }
    let a = ["-v", "error", "-f", "lavfi", "-i", "sine=d=0.5"];
    for (f, msg) in [("asetnsamples=n=2000000000", "do not fit in memory"), ("aresample=1e300", "out of range"), ("aresample=-1", "out of range")] {
        fails_with(&d, &[&a[..], &["-af", f, "-f", "null", "-"]].concat(), msg);
    }
    fails_with(&d, &["-v", "error", "-filter_complex", "anullsrc=n=1e18:d=1", "-t", "1", "-f", "null", "-"], "out of range");
    // Formats with 14 or 16-bit sizes (a 70000 wide GIF panicked, a JPEG was 4464 wide).
    for (f, msg) in [("o.gif", "GIF pictures are at most 65535"), ("o.jpg", "JPEG pictures are at most 65500"), ("o.webp", "WebP pictures are at most 16383")] {
        fails_with(&d, &["-v", "error", "-y", "-f", "lavfi", "-i", "color=s=70000x16:d=0.04", f], msg);
    }
    // Files that never end.
    #[cfg(unix)]
    for f in ["subtitles=/dev/zero", "drawtext=textfile=/dev/zero"] {
        fails_with(&d, &["-v", "error", "-i", i, "-vf", f, "-f", "null", "-"], "larger than the");
    }
    ok(&d, &["-v", "error", "-y", "-i", i, "-vf", "drawtext=text='%{eif\\:n\\:d\\:12}'", "-frames:v", "1", "w.png"]);
}

#[test]
fn option_values_out_of_range_are_errors() {
    let d = tmp("limits", "options");
    let i = clip(&d);
    fails_with(&d, &["-y", "-i", i, "-c:v", "libx264", "-crf", "-1000", "c.mp4"], "Error setting option crf to value -1000");
    fails_with(&d, &["-y", "-i", i, "-c:v", "libvpx-vp9", "-crf", "64", "c.webm"], "Error setting option crf to value 64");
    fails_with(&d, &["-threads", "two", "-i", i, "-f", "null", "-"], "Invalid value 'two' for option 'threads'");
    fails_with(&d, &["-i", i, "-threads", "-1", "-f", "null", "-"], "out of range");
    ok(&d, &["-v", "error", "-threads", "auto", "-i", i, "-f", "null", "-"]);
}

#[test]
fn an_output_over_its_own_input_is_refused() {
    let d = tmp("limits", "same");
    let i = clip(&d);
    let before = std::fs::read(d.join(i)).unwrap();
    fails_with(&d, &["-y", "-i", i, "-t", "0.5", i], "same as Input #0");
    fails_with(&d, &["-y", "-i", i, "-t", "0.5", &format!("./{i}")], "same as Input #0");
    assert_eq!(std::fs::read(d.join(i)).unwrap(), before);
}

#[test]
fn concat_lists_follow_the_safe_default() {
    let d = tmp("limits", "concat");
    let i = clip(&d);
    let abs = d.join(i);
    std::fs::write(d.join("abs.txt"), format!("file '{}'\n", s(&abs))).unwrap();
    std::fs::write(d.join("up.txt"), "file '../concat/in.mp4'\n").unwrap();
    std::fs::write(d.join("ok.txt"), format!("file '{i}'\n")).unwrap();
    fails_with(&d, &["-f", "concat", "-i", "abs.txt", "-f", "null", "-"], "Unsafe file name");
    fails_with(&d, &["-f", "concat", "-i", "up.txt", "-f", "null", "-"], "Unsafe file name");
    ok(&d, &["-v", "error", "-f", "concat", "-safe", "0", "-i", "abs.txt", "-f", "null", "-"]);
    ok(&d, &["-v", "error", "-f", "concat", "-i", "ok.txt", "-f", "null", "-"]);
    // The clips are opened in turn: -t stops after the first few of 5,000 (25 s before).
    std::fs::write(d.join("many.txt"), format!("file '{i}'\n").repeat(5000)).unwrap();
    let t0 = Instant::now();
    ok(&d, &["-v", "error", "-f", "concat", "-i", "many.txt", "-t", "2.5", "-f", "null", "-"]);
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    std::fs::write(d.join("gone.txt"), format!("file '{i}'\nfile 'gone.mp4'\n")).unwrap();
    fails_with(&d, &["-v", "error", "-f", "concat", "-i", "gone.txt", "-f", "null", "-"], "gone.mp4: No such file");
}

/// A PNG header claiming `w`x`h` (RGB, 8 bits) with a few rows of data.
fn png_header(w: u32, h: u32) -> Vec<u8> {
    fn chunk(t: &[u8], d: &[u8]) -> Vec<u8> {
        let mut c = (d.len() as u32).to_be_bytes().to_vec();
        c.extend_from_slice(t);
        c.extend_from_slice(d);
        let mut h = crc32fast::Hasher::new();
        h.update(t);
        h.update(d);
        c.extend_from_slice(&h.finalize().to_be_bytes());
        c
    }
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::fast());
    std::io::Write::write_all(&mut z, &vec![0u8; 4 * (w as usize * 3 + 1)]).unwrap();
    let mut f = b"\x89PNG\r\n\x1a\n".to_vec();
    f.extend(chunk(b"IHDR", &ihdr));
    f.extend(chunk(b"IDAT", &z.finish().unwrap()));
    f.extend(chunk(b"IEND", &[]));
    f
}

#[test]
fn image_inputs_are_held_to_the_picture_size_rule() {
    let d = tmp("limits", "images");
    std::fs::write(d.join("huge.png"), png_header(100_000, 100_000)).unwrap();
    std::fs::write(d.join("p16384.png"), png_header(16384, 16384)).unwrap();
    fails_with(&d, &["-y", "-i", "huge.png", "o1.png"], "Picture size 100000x100000 is invalid");
    fails_with(&d, &["-y", "-i", "p16384.png", "o2.png"], "Picture size 16384x16384 is invalid");
    // A JPEG whose frame header says 16384x16384 (the decoder's own limit lets it through; its
    // entropy decoder then overflowed).
    ok(&d, &["-v", "error", "-y", "-f", "lavfi", "-i", "color=s=64x48:d=0.04", "-frames:v", "1", "small.jpg"]);
    let mut j = std::fs::read(d.join("small.jpg")).unwrap();
    let sof = j.windows(2).position(|w| w == [0xFF, 0xC0]).expect("baseline SOF0");
    j[sof + 5..sof + 9].copy_from_slice(&[0x40, 0x00, 0x40, 0x00]);
    std::fs::write(d.join("j16384.jpg"), j).unwrap();
    fails_with(&d, &["-y", "-i", "j16384.jpg", "o3.png"], "Picture size 16384x16384 is invalid");
}

/// A minimal 48 kHz mono s16 WAV.
fn wav(path: &Path, samples: u32) {
    let mut b = b"RIFF".to_vec();
    b.extend((36 + samples * 2).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    for v in [1u16, 1] {
        b.extend(v.to_le_bytes());
    }
    b.extend(48000u32.to_le_bytes());
    b.extend(96000u32.to_le_bytes());
    for v in [2u16, 16] {
        b.extend(v.to_le_bytes());
    }
    b.extend(b"data");
    b.extend((samples * 2).to_le_bytes());
    b.resize(44 + samples as usize * 2, 0);
    std::fs::write(path, b).unwrap();
}

#[test]
fn audio_rates_are_checked_before_they_are_narrowed() {
    let d = tmp("limits", "ar");
    wav(&d.join("a.wav"), 480);
    // 4295015296 = 2^32 + 48000 became 48000 Hz without a word.
    for bad in ["4295015296", "2147483648", "-1", "abc", "48000.5"] {
        let o = capped(&d, &["-v", "error", "-y", "-i", "a.wav", "-ar", bad, "o.wav"]);
        let e = String::from_utf8_lossy(&o.stderr).to_string();
        assert_eq!(o.status.code(), Some(1), "-ar {bad}: {e}");
        assert!(e.contains("ar") && e.contains(bad) && !e.contains("bit rate"), "-ar {bad}: {e}");
        assert!(!d.join("o.wav").exists());
    }
    for (good, rate) in [("44100", 44100u32), ("44.1k", 44100), ("48k", 48000), ("8000", 8000), ("0", 48000)] {
        let o = capped(&d, &["-v", "error", "-y", "-i", "a.wav", "-ar", good, "o.wav"]);
        assert!(o.status.success(), "-ar {good}: {}", String::from_utf8_lossy(&o.stderr));
        let b = std::fs::read(d.join("o.wav")).unwrap();
        assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), rate, "-ar {good}");
    }
}

#[test]
fn a_truncated_wav_is_damaged_not_unsupported() {
    let d = tmp("limits", "wav");
    wav(&d.join("a.wav"), 480);
    let whole = std::fs::read(d.join("a.wav")).unwrap();
    std::fs::write(d.join("t.wav"), &whole[..20]).unwrap();
    std::fs::write(d.join("text.wav"), b"not a sound file at all").unwrap();
    for args in [vec!["-i", "t.wav", "-f", "null", "-"], vec!["info", "t.wav", "--json"]] {
        let o = capped(&d, &args);
        let e = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert_eq!(o.status.code(), Some(1), "{e}");
        assert!(e.contains("damaged: the file ends inside its header") && !e.contains("unsupported"), "{e}");
    }
    let o = capped(&d, &["-i", "text.wav", "-f", "null", "-"]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("unsupported container"));
}
