//! RGB, RGBA and gray pictures through the filters and the raw output: they keep their layout,
//! their exact samples and their alpha (as FFmpeg 8 does, measured), and a raw output with no
//! -pix_fmt writes the format the filtergraph ends in.

mod common;
use common::{tmp, BIN};
use std::io::Write;
use std::process::{Command, Output, Stdio};

const W: usize = 6;
const H: usize = 5;

/// A picture whose every sample is different enough to see a wrong place or a lost alpha.
fn picture(n: usize) -> Vec<u8> {
    (0..W * H * n).map(|i| (i * 37 % 251) as u8).collect()
}

/// `retina -f rawvideo -pix_fmt <pix> -s 6x5 -i <picture> <args> -f rawvideo out`.
fn run(pix: &str, input: &[u8], args: &[&str]) -> (Output, Vec<u8>) {
    let d = tmp("ff_rgb", &format!("{pix}_{}", args.join("_").replace(|c: char| !c.is_ascii_alphanumeric(), "_")));
    let out = d.join("out.raw");
    let mut c = Command::new(BIN)
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", pix, "-s", "6x5", "-i", "-"])
        .args(args)
        .args(["-f", "rawvideo"])
        .arg(&out)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // A refused command may close its input first.
    let _ = c.stdin.take().unwrap().write_all(input);
    let o = c.wait_with_output().unwrap();
    let bytes = std::fs::read(&out).unwrap_or_default();
    (o, bytes)
}

fn ok(pix: &str, input: &[u8], args: &[&str]) -> Vec<u8> {
    let (o, b) = run(pix, input, args);
    assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    b
}

/// The picture rebuilt pixel by pixel: `f(x, y)` is the source pixel or a colour.
fn expect(w: usize, h: usize, f: impl Fn(usize, usize) -> Vec<u8>) -> Vec<u8> {
    (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| f(x, y)).collect()
}

#[test]
fn geometry_keeps_every_sample_and_the_alpha() {
    for (pix, n) in [("rgb24", 3), ("rgba", 4), ("gray", 1)] {
        let p = picture(n);
        let at = |x: usize, y: usize| p[(y * W + x) * n..(y * W + x) * n + n].to_vec();
        assert_eq!(ok(pix, &p, &[]), p, "{pix} copied");
        assert_eq!(ok(pix, &p, &["-vf", "hflip"]), expect(W, H, |x, y| at(W - 1 - x, y)), "{pix} hflip");
        assert_eq!(ok(pix, &p, &["-vf", "vflip"]), expect(W, H, |x, y| at(x, H - 1 - y)), "{pix} vflip");
        assert_eq!(ok(pix, &p, &["-vf", "transpose=clock"]), expect(H, W, |x, y| at(y, H - 1 - x)), "{pix} transpose");
        // Odd offsets and sizes: nothing is rounded for subsampled chroma.
        assert_eq!(ok(pix, &p, &["-vf", "crop=3:3:1:1"]), expect(3, 3, |x, y| at(x + 1, y + 1)), "{pix} crop");
        let black = if n == 4 { vec![0, 0, 0, 255] } else { vec![0; n] };
        let inside = |x: usize, y: usize| if (1..1 + W).contains(&x) && (3..3 + H).contains(&y) { at(x - 1, y - 3) } else { black.clone() };
        assert_eq!(ok(pix, &p, &["-vf", "pad=9:9:1:3"]), expect(9, 9, inside), "{pix} pad");
        assert_eq!(ok(pix, &p, &["-vf", "tile=1x1"]), p, "{pix} tile");
    }
    // Half a turn, and the fill colour where the turned picture does not reach.
    let p = picture(4);
    let at = |x: usize, y: usize| p[(y * W + x) * 4..(y * W + x) * 4 + 4].to_vec();
    assert_eq!(ok("rgba", &p, &["-vf", "rotate=PI"]), expect(W, H, |x, y| at(W - 1 - x, H - 1 - y)));
    let b = ok("rgba", &p, &["-vf", "rotate=PI/4:ow=20:oh=20:c=green@0.5"]);
    assert_eq!(&b[..4], &[0, 128, 0, 127]);
}

#[test]
fn drawbox_blends_rgb_and_leaves_the_alpha() {
    let p = picture(4);
    let b = ok("rgba", &p, &["-vf", "drawbox=x=1:y=1:w=2:h=2:c=red@0.5:t=fill"]);
    for y in 0..H {
        for x in 0..W {
            let i = (y * W + x) * 4;
            let want: Vec<u8> = if (1..3).contains(&x) && (1..3).contains(&y) {
                let mix = |d: u8, c: u32| ((d as u32 * 128 + c * 127) / 255) as u8;
                vec![mix(p[i], 255), mix(p[i + 1], 0), mix(p[i + 2], 0), p[i + 3]]
            } else {
                p[i..i + 4].to_vec()
            };
            assert_eq!(&b[i..i + 4], &want[..], "at {x},{y}");
        }
    }
}

#[test]
fn raw_output_writes_the_format_of_the_filtergraph() {
    // 6x5 in 4:2:0: 30 luma and 2 x 9 chroma samples.
    let yuv = vec![100u8; 48];
    for (format, size) in [("rgb24", 90), ("rgba", 120), ("gray", 30), ("yuv420p", 48), ("nv12", 48), ("yuva420p", 78)] {
        let b = ok("yuv420p", &yuv, &["-vf", &format!("format={format}")]);
        assert_eq!(b.len(), size, "format={format}");
        let (o, _) = run("yuv420p", &yuv, &["-vf", &format!("format={format}"), "-f", "framemd5", "-"]);
        let line = String::from_utf8_lossy(&o.stdout).lines().last().unwrap().to_string();
        assert_eq!(line.split(',').nth(4).unwrap().trim(), size.to_string(), "framemd5 of format={format}: {line}");
    }
    // -pix_fmt still decides when it is given.
    assert_eq!(ok("yuv420p", &yuv, &["-vf", "format=rgb24", "-pix_fmt", "gray"]).len(), 30);
    // A layout Retina cannot write stops with 69: it wrote yuv420p under another name before.
    for format in ["bgr24", "p010le"] {
        let (o, _) = run("yuv420p", &yuv, &["-vf", &format!("format={format}")]);
        assert_eq!(o.status.code(), Some(69), "format={format}");
        assert!(String::from_utf8_lossy(&o.stderr).contains(format), "{}", String::from_utf8_lossy(&o.stderr));
    }
}
