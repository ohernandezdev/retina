//! `fade`: fade a video in from a colour, or out to it.
//!
//! Levels measured with `ffmpeg` range from 0 (all colour) to 65535 (unchanged),
//! by frame count or time. Mixing uses 16.16 fixed point. A colour other
//! than black on a YUV picture is mixed plane by plane towards the colour's YUV (see
//! `configure` for why this departs from FFmpeg's conversion to RGB).

use super::super::args::{parse_time, unsupported};
use super::super::filter::*;
use super::super::graph::Opts;
use super::{bool_opt, color, convert_img, int_opt, Cs};
use anyhow::{bail, Result};

/// Option names that positional values fill, in order (`fade=in:5:20`).
pub const SHORTHAND: &[&str] = &["type", "start_frame", "nb_frames"];

/// Every option name `fade` accepts, aliases included.
pub const OPTIONS: &[&str] = &["type", "t", "start_frame", "s", "nb_frames", "n", "alpha", "start_time", "st", "duration", "d", "color", "c"];

/// The registry entry, for the integrator to list.
pub static FILTERS: &[FilterDef] =
    &[FilterDef { name: "fade", help: "fade the video in from a colour or out to it", shorthand: SHORTHAND, options: OPTIONS, pads: "V->V", make: make_fade }];

/// The highest level: the picture unchanged.
const FULL: i64 = 65535;
/// The chroma offset of the black fade on YUV pictures, as measured (not 128.5 · 65536).
const CHROMA_BIAS: i32 = 8_421_367;

/// How the colour is mixed in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mix {
    /// Black on YUV: luma towards `base` (16 limited, 0 full), chroma towards 128.
    BlackYuv { base: i32 },
    /// Black on packed pictures: every byte towards 0 (alpha included on RGBA).
    BlackPacked,
    /// Any other colour, on RGB: each colour channel towards it; alpha unchanged.
    Colour([u8; 3]),
    /// Any other colour, on YUV: each plane towards the colour's YUV, with the RGB rule.
    ColourYuv([u8; 3]),
    /// `alpha=1`: only the alpha channel, towards 0.
    Alpha,
}

/// Where the fade stands.
#[derive(Clone, Copy, Debug)]
enum Phase {
    /// No frame has met the start conditions yet.
    Before,
    /// Started: the reference time T and reference frame R.
    Running { t: i64, r: i64 },
    /// Time mode, after the first frame past T + duration.
    Done,
}

struct Fade {
    out: bool,
    start_frame: i64,
    nb_frames: i64,
    alpha: bool,
    start_us: i64,
    duration_us: i64,
    rgba: [u8; 4],
    // After configure.
    p0: i64,
    dt: i64,
    mix: Mix,
    /// Convert the pictures to RGB24 first (a colour other than black on gray).
    to_rgb: Option<(bool, u32)>,
    // Per frame.
    k: i64,
    phase: Phase,
}

/// Seconds as FFmpeg's duration options hold them: whole microseconds.
fn duration_us(o: &Opts, keys: &[&str]) -> Result<i64> {
    match o.any(keys) {
        None => Ok(0),
        Some(v) => {
            let s = parse_time(v).map_err(|_| anyhow::anyhow!("fade: invalid duration '{v}' for {}", keys[0]))?;
            Ok((s * 1e6).round() as i64)
        }
    }
}

pub fn make_fade(o: &Opts, _env: &Env) -> Result<Box<dyn Filter>> {
    let out = match o.any(&["type", "t"]).unwrap_or("in") {
        "in" | "0" => false,
        "out" | "1" => true,
        v => bail!("fade: unknown type '{v}' (in or out)"),
    };
    let start_frame = int_opt(o, &["start_frame", "s"], 0)?;
    if !(0..=i64::from(i32::MAX)).contains(&start_frame) {
        bail!("fade: start_frame {start_frame} out of range (0 to {})", i32::MAX);
    }
    let nb_frames = int_opt(o, &["nb_frames", "n"], 25)?;
    if !(1..=i64::from(i32::MAX)).contains(&nb_frames) {
        bail!("fade: nb_frames {nb_frames} out of range (1 to {})", i32::MAX);
    }
    let alpha = bool_opt(o, &["alpha"], false)?;
    let start_us = duration_us(o, &["start_time", "st"])?;
    let duration_us = duration_us(o, &["duration", "d"])?;
    let rgba = color(o.any(&["color", "c"]).unwrap_or("black"))?;
    Ok(Box::new(Fade {
        out,
        start_frame,
        nb_frames,
        alpha,
        start_us,
        duration_us,
        rgba,
        p0: 0,
        dt: 0,
        mix: Mix::BlackPacked,
        to_rgb: None,
        k: 0,
        phase: Phase::Before,
    }))
}

impl Fade {
    /// The level λ of the frame with index `self.k` and timestamp `p` (0..=65535), and the
    /// update of the phase.
    fn level(&mut self, p: i64) -> i64 {
        let k = self.k;
        if let Phase::Before = self.phase {
            if p < self.p0 || k < self.start_frame {
                return 0;
            }
            let t = if self.p0 == 0 && self.start_frame != 0 { p } else { self.p0 };
            let r = if self.p0 != 0 && self.start_frame == 0 { k } else { self.start_frame };
            self.phase = Phase::Running { t, r };
        }
        match self.phase {
            Phase::Before => unreachable!("set above"),
            Phase::Done => FULL,
            Phase::Running { t, r } => {
                if self.dt == 0 {
                    let step = 65536 / self.nb_frames;
                    if k <= r + self.nb_frames {
                        (i128::from(k - r) * i128::from(step)).clamp(0, i128::from(FULL)) as i64
                    } else {
                        FULL
                    }
                } else if i128::from(p) > i128::from(t) + i128::from(self.dt) {
                    self.phase = Phase::Done;
                    FULL
                } else {
                    // Rust's integer division truncates toward zero.
                    let q = (i128::from(p) - i128::from(t)) * i128::from(FULL) / i128::from(self.dt);
                    q.clamp(0, i128::from(FULL)) as i64
                }
            }
        }
    }
}

/// X · L in 16.16 with rounding, for the black and alpha rules.
#[inline]
fn scale_byte(x: u8, l: i32) -> u8 {
    ((i32::from(x) * l + 32768) >> 16) as u8
}

fn apply(img: &mut Img, mix: Mix, l: i32) {
    match (mix, img) {
        (Mix::BlackYuv { base }, Img::Yuv(y)) => {
            let add = base * 65536 + 32768;
            for v in y.y.iter_mut() {
                *v = (((i32::from(*v) - base) * l + add) >> 16) as u8;
            }
            for v in y.u.iter_mut().chain(y.v.iter_mut()) {
                *v = (((i32::from(*v) - 128) * l + CHROMA_BIAS) >> 16) as u8;
            }
        }
        (Mix::BlackYuv { .. } | Mix::BlackPacked, Img::Packed { data, .. }) => {
            for v in data.iter_mut() {
                *v = scale_byte(*v, l);
            }
        }
        (Mix::Colour(c), Img::Packed { pix, data, .. }) => {
            let n = if *pix == Pix::Rgba { 4 } else { 3 };
            for px in data.chunks_exact_mut(n) {
                for (v, &c) in px.iter_mut().zip(c.iter()) {
                    let c = i32::from(c);
                    *v = (((c << 16) + (i32::from(*v) - c) * l + 32768) >> 16).clamp(0, 255) as u8;
                }
            }
        }
        (Mix::ColourYuv(c), Img::Yuv(y)) => {
            for (plane, c) in [(&mut y.y, c[0]), (&mut y.u, c[1]), (&mut y.v, c[2])] {
                let c = i32::from(c);
                for v in plane.iter_mut() {
                    *v = (((c << 16) + (i32::from(*v) - c) * l + 32768) >> 16).clamp(0, 255) as u8;
                }
            }
        }
        (Mix::Alpha, Img::Packed { pix: Pix::Rgba, data, .. }) => {
            for px in data.chunks_exact_mut(4) {
                px[3] = scale_byte(px[3], l);
            }
        }
        // Configure converts the pictures so that these cannot happen.
        _ => {}
    }
}

impl Filter for Fade {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn one_to_one(&self) -> bool {
        true
    }
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>> {
        let mut v = match inputs.first() {
            Some(PadInfo::V(v)) => v.clone(),
            _ => bail!("fade needs a video input"),
        };
        let us = Q::new(1, 1_000_000);
        self.p0 = rescale(self.start_us, us, v.tb);
        self.dt = rescale(self.duration_us, us, v.tb);
        self.to_rgb = None;
        self.mix = if self.alpha {
            if v.pix != Pix::Rgba {
                return Err(unsupported(format!("fade: alpha=1 needs an input with an alpha channel ({} has none)", v.pix.name())));
            }
            Mix::Alpha
        } else if self.rgba == [0, 0, 0, 255] {
            match v.pix {
                // 16 whatever the stream's range tag says (measured: yuv420p tagged pc still
                // fades to 16; only FFmpeg's separate JPEG formats, not modelled here, use 0).
                Pix::Yuv420p => Mix::BlackYuv { base: 16 },
                // Gray is full range: its rule is the packed one.
                Pix::Gray | Pix::Rgb24 | Pix::Rgba => Mix::BlackPacked,
            }
        } else if v.pix == Pix::Yuv420p {
            // FFmpeg converts the picture to RGB24 and mixes there. RGB to YUV is affine and
            // the mix is linear, so mixing each plane towards the colour's YUV is the same
            // operation without the round trip. Retina's YUV/RGB helpers are not FFmpeg's
            // swscale, and the round trip through them costs more than it gains: on
            // `fade-out-white` 38.74 dB / max|d| 62 against 48.01 dB / 23
            // here, with a tolerance of 44.69 dB / 57.
            let (y, u, w) = Cs::of(&v).yuv(self.rgba);
            v.named = Some(("rgb24", Pix::Yuv420p)); // what a raw output after it writes
            Mix::ColourYuv([y, u, w])
        } else {
            if v.pix == Pix::Gray {
                // The colour is mixed in RGB, as FFmpeg's format negotiation does.
                self.to_rgb = Some((v.full_range, v.matrix));
                v.pix = Pix::Rgb24;
            }
            Mix::Colour([self.rgba[0], self.rgba[1], self.rgba[2]])
        };
        Ok(vec![PadInfo::V(v)])
    }
    fn push(&mut self, _pad: usize, frame: Frame, ctx: &mut Ctx) -> Result<()> {
        let mut f = match frame {
            Frame::V(f) => f,
            Frame::A(_) => bail!("fade: audio frame on a video pad"),
        };
        let lambda = self.level(f.pts);
        self.k += 1;
        if let Some((full, matrix)) = self.to_rgb {
            convert_img(&mut f.img, Pix::Rgb24, full, matrix);
        }
        let applied = if self.out { FULL - lambda } else { lambda };
        if applied != FULL {
            apply(&mut f.img, self.mix, applied as i32);
        }
        ctx.emit(0, Frame::V(f));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::frame::Yuv;
    use sha2::{Digest, Sha256};

    const W: usize = 256;
    const H: usize = 8;
    const N: usize = 60;

    /// The cases of `tests/fixtures/filters/fade-facts.json`: id, pixel format, filter arguments
    /// and the sha256 of the binary's 60 output frames.
    const CASES: [(&str, Pix, &str, &str); 15] = [
        ("in-frames-0-25", Pix::Yuv420p, "in:0:25", "3369fbe5d5ebf265eb7cbdbfd97793e3fb239548b964ba9c4de51e73bb7bf860"),
        ("out-frames-30-20", Pix::Yuv420p, "out:30:20", "a7b7cdea26f6155e450be91c7caefbbd72590df5c038f31928804b12b685dd42"),
        ("in-frames-5-7", Pix::Yuv420p, "in:5:7", "771f94d6b48cc799071cfc60434944ac1ab7d17d779edbcd78dc1558172893ba"),
        ("in-frames-3-1", Pix::Yuv420p, "in:3:1", "d46862a60121d6f5fe0d0d445ce70364a04eced98984c57b11ca7905ee950217"),
        ("in-time-0.5-1", Pix::Yuv420p, "t=in:st=0.5:d=1", "33a2229047c3ac782c5327d0f534016fe3ceef33fae2f969c1105eb30d277134"),
        ("out-time-1.2-0.6", Pix::Yuv420p, "t=out:st=1.2:d=0.6", "b888ab90329d3964d7079d0e0affa7f58ab6d3829d6a81197dc8ee5d6e74606b"),
        ("in-time-0-0.33", Pix::Yuv420p, "t=in:st=0:d=0.33", "1c44ff8261a6297cdf6b643697099dcbdc534c7a8647723c444c16f4fcb8eb0a"),
        ("in-startframe-10-dur-1", Pix::Yuv420p, "t=in:s=10:d=1", "24ec1865049494e5c33b24d2d088ded99a6c29f3444f2226befb18d9bee568f7"),
        ("out-starttime-1.2-n-10", Pix::Yuv420p, "t=out:st=1.2:n=10", "45fd9d21047d3986f5b06380beaf176bbda026d5d789775fb8c11d7b95a716cf"),
        ("in-both-s20-st0.4-n5", Pix::Yuv420p, "t=in:s=20:st=0.4:n=5", "4eb4fb49570e37291c3331d77da9eefea56eedb8c479b81e1bae57a348567b62"),
        ("in-both-s5-st1-n5", Pix::Yuv420p, "t=in:s=5:st=1:n=5", "57be99ef00e34a1081f84857b96faedc79a63142ea83fcd9ca885f676cded76e"),
        ("in-both-s5-st1-d0.5", Pix::Yuv420p, "t=in:s=5:st=1:d=0.5", "08b92842bb17770077211051134ea01950800cb93c9ccc1f07569277c9f91e73"),
        ("rgb-out-white", Pix::Rgb24, "t=out:st=1:d=0.6:color=white", "ccdd2e8f23b1ede10f607607ecbd7421be82e78eb908549da987eb511bede5ea"),
        ("rgb-in-red-frames", Pix::Rgb24, "t=in:s=4:n=30:color=0xff2010", "8e4f19696c91c61d8455c98e4c31a2dc86b2d4d4d2ad98af08e82ee3ca62a8a6"),
        ("rgb-in-black", Pix::Rgb24, "in:0:20", "e96214cb135f0287c28d63f29be5bf33c971d56d62091bfd73b9b666b07049c4"),
    ];

    fn info(w: usize, h: usize, pix: Pix) -> VInfo {
        VInfo {
            w,
            h,
            pix,
            tb: Q::new(1, 25),
            fps: Q::new(25, 1),
            sar: Q::new(1, 1),
            full_range: false,
            matrix: 2,
            chroma_left: false,
            depth: 8,
            chroma: 1,
            yuva: false,
            named: None,
            negotiable: false,
            prim_trc: (None, None),
        }
    }

    /// Frame k of `tests/fixtures/filters/gen_fade_src.py`.
    fn source(pix: Pix, k: usize) -> Img {
        match pix {
            Pix::Yuv420p => {
                let row = |f: &dyn Fn(usize) -> usize, w: usize| -> Vec<u8> { (0..w).map(|x| (f(x) % 256) as u8).collect::<Vec<u8>>() };
                let y = row(&|x| x + 7 * k, W).repeat(H);
                let u = row(&|x| 2 * x + 3 * k, W / 2).repeat(H / 2);
                let v = row(&|x| 255 + 5 * k + 512 - 2 * x, W / 2).repeat(H / 2);
                Img::Yuv(Yuv { w: W, h: H, y, u, v })
            }
            _ => {
                let mut data = Vec::with_capacity(W * H * 3);
                for y in 0..H {
                    for x in 0..W {
                        data.push(((x + 7 * k) % 256) as u8);
                        data.push(((3 * x + y) % 256) as u8);
                        data.push(((255 + 256 - x + 5 * k) % 256) as u8);
                    }
                }
                Img::Packed { pix: Pix::Rgb24, w: W, h: H, data }
            }
        }
    }

    fn bytes(img: &Img, out: &mut Vec<u8>) {
        match img {
            Img::Yuv(y) => {
                out.extend_from_slice(&y.y);
                out.extend_from_slice(&y.u);
                out.extend_from_slice(&y.v);
            }
            Img::Packed { data, .. } => out.extend_from_slice(data),
        }
    }

    fn run(args: &str, vinfo: VInfo, frames: Vec<Img>) -> Result<Vec<Img>> {
        let o = Opts::parse(Some(args), SHORTHAND)?;
        let env = Env { index: 0, linked_inputs: 1, _p: std::marker::PhantomData };
        let mut f = make_fade(&o, &env)?;
        f.configure(&[PadInfo::V(vinfo)])?;
        let mut out = Vec::new();
        let mut ctx = Ctx { out: &mut out, label: "Parsed_fade_0", addr: 0, class: "fade", level: QUIET, json: None };
        for (k, img) in frames.into_iter().enumerate() {
            let frame = VFrame { pts: k as i64, dur: 1, img, key: true, meta: vec![], sei: vec![], mafd: None };
            f.push(0, Frame::V(frame), &mut ctx)?;
        }
        Ok(out
            .into_iter()
            .map(|(_, f)| match f {
                Frame::V(v) => v.img,
                Frame::A(_) => unreachable!(),
            })
            .collect())
    }

    #[test]
    fn fifteen_cases_are_byte_identical() {
        for (id, pix, args, sha) in CASES {
            let frames = (0..N).map(|k| source(pix, k)).collect();
            let out = run(args, info(W, H, pix), frames).unwrap();
            assert_eq!(out.len(), N);
            let mut raw = Vec::new();
            for img in &out {
                assert_eq!(img.pix(), pix, "{id}");
                bytes(img, &mut raw);
            }
            assert_eq!(format!("{:x}", Sha256::digest(&raw)), sha, "{id}");
        }
    }

    #[test]
    fn chroma_constant() {
        let frames = (0..3).map(|_| Img::Yuv(Yuv { w: 64, h: 2, y: vec![16; 128], u: vec![119; 32], v: vec![119; 32] })).collect();
        let out = run("in:0:18", info(64, 2, Pix::Yuv420p), frames).unwrap();
        let Img::Yuv(y) = &out[1] else { panic!("yuv") };
        assert!(y.u.iter().chain(y.v.iter()).all(|&c| c == 127));
        assert!(y.y.iter().all(|&c| c == 16));
    }

    /// The levels of `fade-facts.json` (tests/fixtures/filters), measured from the ffmpeg binary.
    #[test]
    fn levels_of_data_file() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/filters");
        let text = std::fs::read_to_string(dir.join("fade-facts.json")).expect("fade-facts.json");
        let cases: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mut checked = 0;
        for c in cases.as_array().unwrap() {
            let Some(levels) = c["levels"].as_array() else {
                continue;
            };
            let id = c["id"].as_str().unwrap();
            let case = CASES.iter().find(|x| x.0 == id).expect("case listed");
            assert_eq!(c["sha256"].as_str().unwrap(), case.3, "{id}");
            let cmd = c["cmd"].as_str().unwrap();
            assert!(cmd.contains(&format!("fade={}", case.2)), "{id}: {cmd}");
            let o = Opts::parse(Some(case.2), SHORTHAND).unwrap();
            let env = Env { index: 0, linked_inputs: 1, _p: std::marker::PhantomData };
            let _ = make_fade(&o, &env).unwrap();
            let mut f = level_probe(case.2);
            for (k, want) in levels.iter().enumerate() {
                let l = f.level(k as i64);
                f.k += 1;
                let applied = if f.out { FULL - l } else { l };
                assert_eq!(applied, want.as_i64().unwrap(), "{id} frame {k}");
            }
            checked += 1;
        }
        assert_eq!(checked, 15);
    }

    fn level_probe(args: &str) -> Fade {
        let o = Opts::parse(Some(args), SHORTHAND).unwrap();
        let start_us = duration_us(&o, &["start_time", "st"]).unwrap();
        let duration_us = duration_us(&o, &["duration", "d"]).unwrap();
        let tb = Q::new(1, 25);
        let us = Q::new(1, 1_000_000);
        Fade {
            out: matches!(o.any(&["type", "t"]), Some("out" | "1")),
            start_frame: int_opt(&o, &["start_frame", "s"], 0).unwrap(),
            nb_frames: int_opt(&o, &["nb_frames", "n"], 25).unwrap(),
            alpha: false,
            start_us,
            duration_us,
            rgba: [0, 0, 0, 255],
            p0: rescale(start_us, us, tb),
            dt: rescale(duration_us, us, tb),
            mix: Mix::BlackPacked,
            to_rgb: None,
            k: 0,
            phase: Phase::Before,
        }
    }

    /// Boundary cases measured with the ffmpeg 8.0.1 binary.
    #[test]
    fn black_box_extras() {
        // start_time that rounds to 0 in the time base counts as 0 for T.
        let mut f = level_probe("t=in:s=10:st=0.01:d=1");
        let got: Vec<i64> = (0..12)
            .map(|k| {
                let l = f.level(k);
                f.k += 1;
                l
            })
            .collect();
        assert_eq!(got[10], 0);
        assert_eq!(got[11], 65535 / 25);
        // Black on RGBA fades alpha too; another colour leaves alpha alone.
        let px = Img::Packed { pix: Pix::Rgba, w: 1, h: 1, data: vec![200, 100, 50, 80] };
        let out = run("in:0:2", info(1, 1, Pix::Rgba), vec![px.clone(), px.clone()]).unwrap();
        let Img::Packed { data, .. } = &out[1] else { panic!() };
        assert_eq!(data, &vec![100, 50, 25, 40]);
        let out = run("in:0:2:color=white", info(1, 1, Pix::Rgba), vec![px.clone(), px.clone()]).unwrap();
        let Img::Packed { data, .. } = &out[1] else { panic!() };
        assert_eq!(data, &vec![228, 178, 153, 80]);
        // black@0.5 is not the black rule: alpha stays.
        let out = run("in:0:2:color=black@0.5", info(1, 1, Pix::Rgba), vec![px.clone(), px]).unwrap();
        let Img::Packed { data, .. } = &out[1] else { panic!() };
        assert_eq!(data, &vec![100, 50, 25, 80]);
        // yuv420p tagged full range still fades luma towards 16 (measured black-box); gray
        // fades towards 0.
        let mut vi = info(2, 2, Pix::Yuv420p);
        vi.full_range = true;
        let y = Img::Yuv(Yuv { w: 2, h: 2, y: vec![100; 4], u: vec![128], v: vec![128] });
        let out = run("in:0:2", vi, vec![y.clone(), y]).unwrap();
        let Img::Yuv(y) = &out[1] else { panic!() };
        assert_eq!(y.y, vec![58; 4]);
        let g = Img::Packed { pix: Pix::Gray, w: 2, h: 1, data: vec![100, 7] };
        let out = run("in:0:2", info(2, 1, Pix::Gray), vec![g.clone(), g]).unwrap();
        let Img::Packed { data, .. } = &out[1] else { panic!() };
        assert_eq!(data, &vec![50, 4]);
    }

    #[test]
    fn errors() {
        let env = Env { index: 0, linked_inputs: 1, _p: std::marker::PhantomData };
        let mk = |a: &str| make_fade(&Opts::parse(Some(a), SHORTHAND).unwrap(), &env);
        assert!(mk("sideways").is_err());
        assert!(mk("in:0:0").is_err());
        assert!(mk("n=-3").is_err());
        let mut f = mk("in:0:5:alpha=1").unwrap();
        let e = f.configure(&[PadInfo::V(info(4, 4, Pix::Yuv420p))]).unwrap_err();
        assert!(e.downcast_ref::<super::super::super::args::Unsupported>().is_some());
        let mut f = mk("in:0:5:alpha=1").unwrap();
        assert!(f.configure(&[PadInfo::V(info(4, 4, Pix::Rgba))]).is_ok());
        // A colour other than black turns gray into RGB; YUV stays YUV.
        let mut f = mk("in:0:5:color=white").unwrap();
        let o = f.configure(&[PadInfo::V(info(4, 4, Pix::Gray))]).unwrap();
        let PadInfo::V(v) = &o[0] else { panic!() };
        assert_eq!(v.pix, Pix::Rgb24);
        let mut f = mk("in:0:5:color=white").unwrap();
        let o = f.configure(&[PadInfo::V(info(4, 4, Pix::Yuv420p))]).unwrap();
        let PadInfo::V(v) = &o[0] else { panic!() };
        assert_eq!(v.pix, Pix::Yuv420p);
    }
}
