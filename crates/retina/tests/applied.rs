//! What a command asks for is applied, or the command stops and names it (exit 69, or 1 for a
//! value FFmpeg rejects too): nothing that changes the output is dropped in silence in these cases.
//! The registry's tests check that every filter option is read; these check
//! the pictures and the sound.

mod common;
use common::{s, tmp, BIN};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn retina(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN).current_dir(dir).args(["-v", "error", "-y"]).args(args).stdin(Stdio::null()).output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> Vec<u8> {
    let o = retina(dir, args);
    assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    o.stdout
}

/// The command fails with `code`, says `says` and writes no `out.*`.
fn stops(dir: &Path, args: &[&str], code: i32, says: &str) {
    let o = retina(dir, args);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(code), "{args:?}: {err}");
    assert!(err.contains(says), "{args:?} does not say {says:?}: {err}");
    let left: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).filter(|n| n.to_string_lossy().starts_with("out.")).collect();
    assert!(left.is_empty(), "{args:?} left {left:?}");
}

const W: usize = 32;
const H: usize = 16;

/// `logo.rgba`: red, 32x16; the left half is transparent, then a column block at half, then solid.
fn logo(d: &Path) -> Vec<&'static str> {
    let px: Vec<u8> = (0..W * H)
        .flat_map(|i| {
            [
                255,
                0,
                0,
                if i % W < 16 {
                    0
                } else if i % W < 24 {
                    128
                } else {
                    255
                },
            ]
        })
        .collect();
    std::fs::write(d.join("logo.rgba"), px).unwrap();
    vec!["-f", "rawvideo", "-pix_fmt", "rgba", "-s", "32x16", "-i", "logo.rgba"]
}

/// One sample per region of the logo: transparent, half, solid.
fn three(px: &[u8]) -> [[u8; 4]; 3] {
    [6, 20, 28].map(|x| px[(8 * W + x) * 4..][..4].try_into().unwrap())
}

#[test]
fn a_logo_keeps_its_transparency_in_yuva420p() {
    let d = tmp("applied", "yuva");
    let src = logo(&d);
    let gray = ["-f", "lavfi", "-i", "color=gray:s=32x16:d=0.1:r=10"];
    for format in ["format=yuva420p", "format=rgba", "null"] {
        let g = format!("[1:v]{format}[l];[0:v][l]overlay");
        let b = ok(&d, &[&gray[..], &src, &["-filter_complex", &g, "-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]].concat());
        let at = |x: usize| -> [u8; 3] { b[(8 * W + x) * 3..][..3].try_into().unwrap() };
        let (clear, half, solid) = (at(6), at(20), at(28));
        assert!(clear.iter().all(|&v| v.abs_diff(128) < 6), "{format}: {clear:?}");
        assert!(half[0] > 170 && half[0] < 215 && half[1] > 45 && half[1] < 90, "{format}: {half:?}");
        assert!(solid[0] > 235 && solid[1] < 20, "{format}: {solid:?}");
    }
}

#[test]
fn pictures_keep_their_alpha_in_every_format_that_has_it() {
    let d = tmp("applied", "alpha");
    let src = logo(&d);
    for (name, opts) in [
        ("out.png", &[][..]),
        #[cfg(retina_libvpx)]
        ("out.webm", &["-c:v", "libvpx-vp9", "-crf", "10"]),
    ] {
        ok(&d, &[&src[..], opts, &["-frames:v", "1", name]].concat());
        let decoder: &[&str] = if name.ends_with("webm") { &["-c:v", "libvpx-vp9"] } else { &[] };
        let b = ok(&d, &[decoder, &["-i", name, "-frames:v", "1", "-pix_fmt", "rgba", "-f", "rawvideo", "-"]].concat());
        let [clear, half, solid] = three(&b);
        assert!(clear[3] < 8 && half[3].abs_diff(128) < 8 && solid[3] > 247, "{name} {opts:?}: {clear:?} {half:?} {solid:?}");
        assert!(solid[0] > 235 && solid[1] < 25, "{name} {opts:?}: {solid:?}");
    }
    // Retina does not read WebP or GIF: their headers say that a picture has alpha.
    let write = |opts: &[&str], name: &str| {
        ok(&d, &[&src[..], opts, &["-frames:v", "1", name]].concat());
        std::fs::read(d.join(name)).unwrap()
    };
    let b = write(&["-lossless", "1"], "out.webp");
    assert!(&b[12..16] == b"VP8L" && b[24] & 0x10 != 0, "{:x?}", &b[..32]);
    let b = write(&["-q:v", "90"], "out.webp");
    assert!(&b[12..16] == b"VP8X" && b[20] & 0x10 != 0 && b.windows(4).any(|w| w == b"ALPH"), "{:x?}", &b[..40]);
    // Without a palette of its own FFmpeg's GIF is opaque too.
    let b = write(&["-filter_complex", "split[a][b];[a]palettegen[p];[b][p]paletteuse"], "out.gif");
    assert!(b.windows(4).any(|w| w[..3] == [0x21, 0xF9, 4] && w[3] & 1 == 1), "{:x?}", &b[..40]);
}

#[cfg(not(retina_libvpx))]
#[test]
fn webm_encoding_names_the_missing_encoder() {
    let d = tmp("applied", "no-libvpx");
    let src = logo(&d);
    for opts in [&[][..], &["-c:v", "libvpx-vp9"]] {
        stops(&d, &[&src[..], opts, &["-frames:v", "1", "out.webm"]].concat(), 69, "VP8/VP9 encoding needs libvpx");
    }
}

const FONT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/DejaVuSansMono.ttf");

#[test]
fn text_is_drawn_with_the_font_asked_for() {
    let d = tmp("applied", "font");
    let font = d.join("f.ttf");
    std::fs::copy(FONT, &font).unwrap();
    let base = ["-f", "lavfi", "-i", "color=black:s=320x80:d=0.1:r=10", "-vf"];
    let draw = |vf: &str| ok(&d, &[&base[..], &[vf, "-frames:v", "1", "-pix_fmt", "gray", "-f", "rawvideo", "-"]].concat());
    let usual = draw("drawtext=text=Wide iii:fontsize=40:fontcolor=white:x=5:y=20");
    let mono = draw("drawtext=fontfile=f.ttf:text=Wide iii:fontsize=40:fontcolor=white:x=5:y=20");
    let width = |p: &[u8]| (0..320).filter(|x| (0..80).any(|y| p[y * 320 + x] > 128)).max().unwrap();
    assert!(width(&mono) > width(&usual) + 20, "{} {}", width(&mono), width(&usual));
    // The invisible marks that a copied text carries are not drawn.
    let marks = draw("drawtext=text=\u{200e}Wi\u{200b}de\u{ad} iii\u{feff}:fontsize=40:fontcolor=white:x=5:y=20");
    assert!(marks == usual, "an invisible character was drawn");

    std::fs::write(d.join("s.srt"), "1\n00:00:00,000 --> 00:00:02,000\n你好\n").unwrap();
    std::fs::write(d.join("a.srt"), "1\n00:00:00,000 --> 00:00:02,000\nمرحبا\n").unwrap();
    let no = |vf: &str, code, says| stops(&d, &[&base[..], &[vf, "-frames:v", "1", "out.png"]].concat(), code, says);
    no("subtitles=s.srt", 69, "U+4F60");
    no("subtitles=a.srt", 69, "shaping");
    no("drawtext=text=你好:fontsize=40", 69, "U+4F60");
    no("drawtext=font=No Such Family:text=a", 69, "No Such Family");
    no("drawtext=fontfile=nothere.ttf:text=a", 1, "nothere.ttf");
}

#[test]
fn a_value_that_would_be_replaced_is_named() {
    let d = tmp("applied", "values");
    ok(&d, &["-f", "lavfi", "-i", "testsrc2=s=64x48:r=10:d=0.3", "-f", "lavfi", "-i", "sine=d=0.3", "in.mp4"]);
    let video: &[(&[&str], i32, &str)] = &[
        (&["-c:v", "libx264", "-preset", "bogus"], 1, "preset bogus"),
        (&["-c:v", "h264_nvenc"], 69, "h264_nvenc"),
        (&["-c:v", "libx265"], 69, "libx265"),
        (&["-sws_flags", "spline", "-vf", "scale=32:24"], 69, "spline"),
        (&["-vf", "scale=32:24:flags=gauss"], 69, "gauss"),
        (&["-vf", "scale=32:24:interl=1"], 69, "interl"),
        (&["-vf", "drawtext=text=a:nothing=1"], 1, "nothing"),
        (&["-c:a", "libmp3lame", "-sample_fmt", "bogus"], 1, "bogus"),
    ];
    for (args, code, says) in video {
        let args = [&["-i", "in.mp4"], *args, &["out.mp4"]].concat();
        let o = retina(&d, &args);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!([*code, 69].contains(&o.status.code().unwrap()), "{args:?}: {:?} {err}", o.status.code());
        assert!(err.contains(says), "{args:?}: {err}");
        assert!(!d.join("out.mp4").exists(), "{args:?}");
    }
    stops(&d, &["-display_rotation", "90", "-i", "in.mp4", "out.mp4"], 69, "display_rotation");
}

#[test]
fn scale_reads_the_range_and_the_matrix_it_is_given() {
    let d = tmp("applied", "range");
    // One luma and one chroma value: 4:2:0, 16x16.
    std::fs::write(d.join("in.yuv"), [vec![200u8; 256], vec![90; 64], vec![170; 64]].concat()).unwrap();
    let get = |vf: &str| {
        let b = ok(&d, &["-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", "16x16", "-i", "in.yuv", "-vf", vf, "-f", "rawvideo", "-"]);
        [b[0], b[256], b[320]]
    };
    // As ffmpeg 8 gives them.
    assert_eq!(get("scale=16:16"), [200, 90, 170]);
    assert_eq!(get("scale=in_range=full"), [188, 95, 165]);
    assert_eq!(get("scale=in_range=pc:out_range=tv"), [188, 95, 165]);
    assert_eq!(get("scale=out_range=full"), [214, 84, 175]);
    assert_eq!(get("scale=out_color_matrix=bt601"), [200, 90, 170]);
    assert_ne!(get("scale=in_color_matrix=bt709"), [200, 90, 170]);
}

fn samples(d: &Path, args: &[&str]) -> usize {
    ok(d, &[args, &["-f", "s16le", "-"]].concat()).len() / 2
}

#[test]
fn a_gap_in_the_sound_is_filled_and_a_start_is_kept() {
    let d = tmp("applied", "async");
    ok(&d, &["-f", "lavfi", "-i", "sine=r=48000:d=1", "a.wav"]);
    let af = |f: &str| samples(&d, &["-i", "a.wav", "-af", f]);
    // Half a second of silence goes in front of a late start, or inside a hole.
    assert_eq!(af("asetpts=PTS+0.5/TB,aresample=async=1:first_pts=0"), 72000);
    assert_eq!(af("aselect='lt(t,0.4)+gt(t,0.6)',aresample=async=1") / 100, 480);
    // A start within min_comp is only relabelled.
    assert_eq!(af("aresample=first_pts=20"), 48000);
    assert_eq!(af("aresample=first_pts=4800"), 43200);
    assert_eq!(af("aresample=osr=8000"), 8000);
    assert_eq!(af("aresample=16000:osr=8000"), 16000);
}

#[test]
fn padding_ends_with_what_bounds_the_output() {
    let d = tmp("applied", "pads");
    let src = ["-f", "lavfi", "-i", "color=red:s=32x32:r=10:d=1", "-f", "lavfi", "-i", "sine=r=48000:d=0.2"];
    let seconds = |args: &[&str]| {
        let mut a = src.to_vec();
        a.extend(args);
        a.push("out.mp4");
        ok(&d, &a);
        let o =
            Command::new(BIN).current_dir(&d).args(["probe", "-v", "error", "-show_entries", "stream=duration", "-of", "csv=p=0", "out.mp4"]).output().unwrap();
        let t: Vec<f64> = String::from_utf8(o.stdout).unwrap().lines().map(|l| l.trim_matches(',').parse().unwrap()).collect();
        t.try_into().unwrap()
    };
    let near = |got: [f64; 2], want: f64| assert!(got.iter().all(|t| (t - want).abs() < 0.03), "{got:?} for {want}");
    near(seconds(&["-af", "apad", "-shortest"]), 1.0);
    near(seconds(&["-vf", "tpad=stop_mode=clone:stop_duration=1", "-af", "apad", "-shortest"]), 2.0);
    near(seconds(&["-af", "apad", "-vf", "tpad=stop=-1:stop_mode=clone", "-t", "65"]), 65.0);
    std::fs::remove_file(d.join("out.mp4")).unwrap();
    stops(&d, &[&src[..], &["-af", "apad", "out.mp4"]].concat(), 1, "pads without end");
}

#[test]
fn a_probe_level_hides_messages_and_never_the_answer() {
    let d = tmp("applied", "probe");
    ok(&d, &["-f", "lavfi", "-i", "testsrc2=s=64x48:r=10:d=0.3", "in.mp4"]);
    for level in ["0", "8", "16", "24", "32", "quiet", "error", "repeat+error", "+level+warning"] {
        let o = Command::new(BIN).current_dir(&d).args(["probe", "-v", level, "-show_entries", "stream=width", "-of", "csv=p=0", "in.mp4"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "64", "-v {level}");
        assert_eq!(o.status.code(), Some(0), "-v {level}");
        if level != "32" {
            assert!(o.stderr.is_empty(), "-v {level}: {}", String::from_utf8_lossy(&o.stderr));
        }
    }
}

#[test]
fn start_at_zero_moves_a_late_file_to_zero() {
    let d = tmp("applied", "zero");
    let late = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vp9_opus_ts5.webm");
    let first = |args: &[&str]| {
        let b = ok(&d, &[args, &["-i", s(&late), "-an", "-frames:v", "1", "-f", "framemd5", "-"]].concat());
        let t = String::from_utf8(b).unwrap();
        t.lines().find(|l| !l.starts_with('#')).unwrap().split(',').nth(2).unwrap().trim().parse::<i64>().unwrap()
    };
    let (zero, kept) = (first(&["-copyts", "-start_at_zero"]), first(&["-copyts"]));
    assert!(zero < kept && zero <= 1, "{zero} {kept}");
}

/// A file of a known kind that Retina lacks is 69, as a missing option is: a script falls back to
/// FFmpeg on it. A file that is no media file is an error.
#[test]
fn an_input_of_a_kind_retina_lacks_is_named() {
    let d = tmp("applied", "inputs");
    let files: [(&str, &[u8], i32, &str); 6] = [
        ("a.avi", b"RIFF\x00\x01\x00\x00AVI LIST", 69, "`avi`"),
        ("a.ts", b"\x47\x40\x11\x10\x00\x42\xf0\x25\x00\x01\xc1\x00", 69, "`mpeg-ts`"),
        ("a.gif", b"GIF89a\x01\x00\x01\x00\x00\x00\x00", 69, "`gif`"),
        ("a.webp", b"RIFF\x00\x01\x00\x00WEBPVP8 ", 69, "`webp`"),
        ("a.bmp", b"BM\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00", 69, "a.bmp"),
        ("a.mp4", &[7; 64], 1, "`unknown`"),
    ];
    for (name, bytes, code, says) in files {
        std::fs::write(d.join(name), bytes).unwrap();
        stops(&d, &["-i", name, "out.mp4"], code, says);
        let o = Command::new(BIN).current_dir(&d).args(["probe", "-v", "error", "-show_streams", name]).output().unwrap();
        assert_eq!(o.status.code(), Some(code), "probe {name}: {}", String::from_utf8_lossy(&o.stderr));
    }
}

/// Retina keeps 8 of a source's 10 bits: bytes whose number a reader counts on are not written
/// short, and an encoded output says it.
#[test]
fn ten_bits_are_not_made_eight_in_silence() {
    let d = tmp("applied", "depth");
    let at = |f: &str| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(f);
    let deep = at("hevc10_blur.mp4");
    stops(&d, &["-i", s(&at("vp9_444_10bit.webm")), "-an", "-frames:v", "1", "-f", "rawvideo", "out.x"], 69, "10-bit 4:4:4");
    for format in ["rawvideo", "framemd5", "md5", "nut"] {
        stops(&d, &["-i", s(&deep), "-an", "-frames:v", "1", "-f", format, "out.x"], 69, "-pix_fmt yuv420p");
        ok(&d, &["-i", s(&deep), "-an", "-frames:v", "1", "-pix_fmt", "yuv420p", "-f", format, "-"]);
        ok(&d, &["-i", s(&deep), "-an", "-frames:v", "1", "-vf", "format=yuv420p", "-f", format, "-"]);
    }
    let says = |args: &[&str]| {
        let o = Command::new(BIN).current_dir(&d).args(["-v", "warning", "-y", "-i", s(&deep), "-an", "-frames:v", "1"]).args(args).output().unwrap();
        assert!(o.status.success(), "{args:?}");
        String::from_utf8_lossy(&o.stderr).contains("the source is 10-bit 4:2:0")
    };
    assert!(says(&["out.mp4"]) && says(&["out.png"]));
    assert!(!says(&["out.jpg"]) && !says(&["-pix_fmt", "yuv420p", "out.mp4"]));
}

fn png_file(path: &Path, w: u32, h: u32, color: png::ColorType, depth: png::BitDepth, palette: Option<(&[u8], &[u8])>, data: &[u8]) {
    let mut e = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path).unwrap()), w, h);
    e.set_color(color);
    e.set_depth(depth);
    if let Some((rgb, alpha)) = palette {
        e.set_palette(rgb.to_vec());
        e.set_trns(alpha.to_vec());
    }
    e.write_header().unwrap().write_image_data(data).unwrap();
}

/// Every kind of PNG gives its own pixels: a palette was refused, 1-bit gray was read as bytes
/// and gray with alpha lost the alpha. Raw bytes in a layout Retina does not have are refused.
#[test]
fn every_kind_of_png_is_read_with_its_alpha() {
    use png::{BitDepth::*, ColorType::*};
    let d = tmp("applied", "png");
    let at = |n: &str| d.join(n);
    // 8x1: red clear, green half, blue solid, then red solid again and again.
    let pal: (&[u8], &[u8]) = (&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 0, 0], &[0, 128, 255, 255]);
    png_file(&at("pal8.png"), 8, 1, Indexed, Eight, Some(pal), &[0, 1, 2, 3, 3, 3, 3, 3]);
    png_file(&at("pal2.png"), 8, 1, Indexed, Two, Some(pal), &[0b00_01_10_11, 0xFF]);
    png_file(&at("one.png"), 8, 1, Grayscale, One, None, &[0b1010_0000]);
    png_file(&at("ya.png"), 2, 1, GrayscaleAlpha, Eight, None, &[200, 10, 90, 255]);
    png_file(&at("deep.png"), 2, 1, Rgb, Sixteen, None, &[10, 0, 20, 0, 30, 0, 40, 0, 50, 0, 60, 0]);
    let px = |n: &str| ok(&d, &["-i", n, "-pix_fmt", "rgba", "-f", "rawvideo", "-"]);
    for n in ["pal8.png", "pal2.png"] {
        assert_eq!(px(n)[..16], [255, 0, 0, 0, 0, 255, 0, 128, 0, 0, 255, 255, 255, 0, 0, 255], "{n}");
    }
    assert_eq!(px("one.png")[..16], [255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255]);
    assert_eq!(px("ya.png"), [200, 200, 200, 10, 90, 90, 90, 255]);
    assert_eq!(px("deep.png"), [10, 20, 30, 255, 40, 50, 60, 255]);
    for (n, says) in [("pal8.png", "pal8"), ("one.png", "monob"), ("ya.png", "ya8"), ("deep.png", "rgb48be")] {
        stops(&d, &["-i", n, "-f", "rawvideo", "out.raw"], 69, says);
    }
    // A JPEG's own planes.
    ok(&d, &["-f", "lavfi", "-i", "testsrc2=s=64x48:d=0.1:r=10", "-frames:v", "1", "a.jpg"]);
    assert_eq!(ok(&d, &["-i", "a.jpg", "-f", "rawvideo", "-"]).len(), 64 * 48 * 3 / 2);
}

/// A phone's JPEG is turned as its Exif orientation says; a PNG's is left as it is (as FFmpeg).
#[test]
fn a_jpeg_is_turned_as_its_orientation_says() {
    let d = tmp("applied", "exif");
    // 32x16: red on the left, blue on the right, white along the top.
    let mut px = vec![];
    for y in 0..16 {
        (0..32).for_each(|x| {
            px.extend(if y < 4 {
                [255u8, 255, 255]
            } else if x < 16 {
                [255, 0, 0]
            } else {
                [0, 0, 255]
            })
        });
    }
    png_file(&d.join("a.png"), 32, 16, png::ColorType::Rgb, png::BitDepth::Eight, None, &px);
    ok(&d, &["-i", "a.png", "-q:v", "2", "a.jpg"]);
    let plain = std::fs::read(d.join("a.jpg")).unwrap();
    let tag = |turn: u8, big: bool| {
        let tiff: Vec<u8> = if big {
            [&b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0"[..], &[turn, 0, 0, 0, 0, 0, 0]].concat()
        } else {
            [&b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0"[..], &[turn, 0, 0, 0, 0, 0, 0, 0]].concat()
        };
        let body = [&b"Exif\0\0"[..], &tiff].concat();
        [&plain[..2], &[0xFF, 0xE1, 0, body.len() as u8 + 2], &body, &plain[2..]].concat()
    };
    // Where the white edge and the red half are once turned: (width, height, white, red).
    let want = [
        (1, 32, 'T', 'L'),
        (2, 32, 'T', 'R'),
        (3, 32, 'B', 'R'),
        (4, 32, 'B', 'L'),
        (5, 16, 'L', 'T'),
        (6, 16, 'R', 'T'),
        (7, 16, 'R', 'B'),
        (8, 16, 'L', 'B'),
    ];
    for (turn, w, white, red) in want {
        for big in [false, true] {
            std::fs::write(d.join("t.jpg"), tag(turn, big)).unwrap();
            let got = ok(&d, &["-i", "t.jpg", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]);
            let h = 512 / w;
            assert_eq!(got.len(), 512 * 3);
            let at = |x: usize, y: usize| [got[(y * w + x) * 3], got[(y * w + x) * 3 + 1], got[(y * w + x) * 3 + 2]].map(|v| v > 128);
            let edge = |side: char, along: usize| match side {
                'T' => at(along, 1),
                'B' => at(along, h - 2),
                'L' => at(1, along),
                _ => at(w - 2, along),
            };
            assert_eq!(edge(white, 8), [true; 3], "orientation {turn}");
            // The red half, on the side across from the white edge.
            let far = match white {
                'T' => 'B',
                'B' => 'T',
                'L' => 'R',
                _ => 'L',
            };
            let (r, b) = if matches!(red, 'L' | 'T') { (4, 27) } else { (27, 4) };
            assert_eq!((edge(far, r), edge(far, b)), ([true, false, false], [false, false, true]), "orientation {turn}");
        }
    }
}

/// Pictures of several sizes: FFmpeg scales them to the first; Retina asks for the filter.
#[test]
fn a_picture_of_another_size_is_named_not_written() {
    let d = tmp("applied", "sizes");
    for (i, size) in ["64x48", "32x48", "64x48"].iter().enumerate() {
        ok(&d, &["-f", "lavfi", "-i", &format!("testsrc2=s={size}:d=0.1:r=10"), "-frames:v", "1", &format!("s{i}.png")]);
    }
    for out in [&["out.mp4"][..], &["-f", "rawvideo", "out.yuv"], &["out.gif"], &["o%d.png"]] {
        stops(&d, &[&["-framerate", "2", "-i", "s%d.png"], out].concat(), 69, "scale=64:48");
    }
    let got = ok(&d, &["-framerate", "2", "-i", "s%d.png", "-vf", "scale=64:48", "-pix_fmt", "yuv420p", "-f", "rawvideo", "-"]);
    assert_eq!(got.len(), 3 * 64 * 48 * 3 / 2);
}

/// `fade` to a colour leaves rgb24, so raw bytes after it are rgb24 (FFmpeg negotiates it).
#[test]
fn raw_bytes_after_a_coloured_fade_are_rgb24() {
    let d = tmp("applied", "fade");
    ok(&d, &["-f", "lavfi", "-i", "testsrc2=s=64x48:d=0.5:r=10", "in.mp4"]);
    let src = ["-i", "in.mp4"];
    let len = |fade: &str| ok(&d, &[&src[..], &["-vf", fade, "-f", "rawvideo", "-"]].concat()).len();
    assert_eq!(len("fade=in:0:3:color=red"), 5 * 64 * 48 * 3);
    assert_eq!(len("fade=in:0:3"), 5 * 64 * 48 * 3 / 2);
}

fn probe(d: &Path, args: &[&str]) -> String {
    let o = Command::new(BIN).current_dir(d).args(["probe", "-v", "error"]).args(args).output().unwrap();
    assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}

/// A speed change reaches every container: twice as fast drops pictures to keep the rate,
/// half as fast the same pictures over twice the time (each number is FFmpeg's).
#[test]
fn a_speed_change_is_in_every_container() {
    let d = tmp("applied", "speed");
    ok(&d, &["-f", "lavfi", "-i", "testsrc2=s=64x48:r=10:d=2", "in.mp4"]);
    for out in [
        "out.mp4",
        "out.mkv",
        #[cfg(retina_libvpx)]
        "out.webm",
        "out.gif",
        "out.nut",
    ] {
        let frames = |args: &[&str]| {
            ok(&d, &[&["-y", "-i", "in.mp4"], args, &[out]].concat());
            if out == "out.gif" {
                // One graphic control extension per picture.
                let gif = std::fs::read(d.join(out)).unwrap();
                return gif.windows(4).filter(|w| *w == [0x21, 0xF9, 4, 4] || *w == [0x21, 0xF9, 4, 5]).count().to_string();
            }
            if out == "out.nut" {
                // Raw pictures and a few bytes around each.
                return (std::fs::metadata(d.join(out)).unwrap().len() / (64 * 48 * 3 / 2)).to_string();
            }
            probe(&d, &["-count_frames", "-select_streams", "v:0", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0", out]).trim().to_string()
        };
        assert_eq!(frames(&["-vf", "setpts=0.5*PTS"]), "12", "{out}");
        assert_eq!(frames(&["-vf", "setpts=2*PTS"]), "20", "{out}");
        assert_eq!(frames(&["-vf", "setpts=2*PTS", "-fps_mode", "cfr"]), "39", "{out} cfr");
    }
    let raw = |args: &[&str]| ok(&d, &[&["-i", "in.mp4"], args, &["-f", "rawvideo", "-"]].concat()).len() / (64 * 48 * 3 / 2);
    assert_eq!((raw(&["-vf", "setpts=0.5*PTS"]), raw(&["-vf", "setpts=2*PTS"])), (12, 39));
}

/// A copied Matroska track starts when it did: no delay for B-frames, what a track starts after
/// the other is kept, and a file that starts at 5 s starts at 0 (the numbers are FFmpeg's).
#[test]
fn a_copied_track_keeps_its_start() {
    let d = tmp("applied", "copy");
    let at = |f: &str| s(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(f)).to_string();
    let starts = |f: &str, args: &[&str]| {
        ok(&d, &[&["-y", "-i", &at(f)], args, &["out.mp4"]].concat());
        probe(&d, &["-show_entries", "stream=start_time", "-of", "csv=p=0", "out.mp4"])
            .split_whitespace()
            .map(|v| v.parse::<f64>().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(starts("h264_sar64x45.mkv", &["-c", "copy"]), [0.0]);
    for f in ["vp9_opus_ts5.webm", "vp9_opus_ts0.1.webm", "av1_opus.webm"] {
        assert_eq!(starts(f, &["-c", "copy"]), [0.007, 0.0], "{f}");
        assert_eq!(starts(f, &["-c:v", "copy", "-c:a", "aac"]), [0.007, 0.0], "{f}");
    }
    assert_eq!(starts("mediarecorder_vp9_opus.webm", &["-c", "copy"]), [0.0, 0.033]);
}
