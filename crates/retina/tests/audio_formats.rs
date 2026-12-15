//! MOV PCM keeps its byte order and sample format, standalone MP3 loses its encoder
//! delay and padding once at decode, a whole file that fits keeps its last sample, FLAC states
//! its MD5, and the decoded-audio memory is checked before it is allocated.
mod common;
use common::*;
use retina::media::{
    audio,
    encode::{EncodeOpts, H264Writer},
    mp4::{Kind, Mp4},
    mux::{self, OutSample, OutTrack, Src},
};
use retina::util::Rgb;
use std::path::Path;

/// A 64×48 H.264 video of `frames` pictures at 25 fps.
fn picture_track(frames: u32) -> OutTrack {
    let mut enc = H264Writer::new(64, 48, 25., &EncodeOpts { qp: 30, keyint: 5, screen: false, bt709: false }).unwrap();
    let mut img = Rgb::new(64, 48);
    for f in 0..frames {
        bar(f, &mut img);
        enc.push_rgb(&img).unwrap();
    }
    enc.into_track().unwrap()
}

fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(typ);
    v.extend_from_slice(body);
    v
}

/// How a test MOV describes its PCM samples.
#[derive(Clone, Copy, Debug)]
enum Desc {
    /// Version 0 sound description with this code and sample size.
    V0(&'static [u8; 4], u16),
    /// Version 1 (as FFmpeg writes `in24`, `in32`, `fl32`), with `enda` nested in `wave`.
    Wave(&'static [u8; 4], u16),
    /// Version 1 with `enda` directly in the entry.
    Direct(&'static [u8; 4], u16),
    /// Version 2 `lpcm` with these format flags and bits.
    Lpcm(u32, u16),
    /// ISO `ipcm`/`fpcm` with `pcmC` (little endian, bits).
    Iso(&'static [u8; 4], bool, u16),
}

/// The bytes of one sample entry for a stereo track at `rate` Hz; `enda`: the endianness box
/// value (1 = little endian) where the description has one.
fn entry(d: Desc, rate: u32, enda: u16) -> Vec<u8> {
    let enda_box = bx(b"enda", &enda.to_be_bytes());
    let head = |fourcc: &[u8; 4], version: u16, size: u16, ext: &[u8]| {
        let mut b = vec![0u8; 6];
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&version.to_be_bytes());
        b.extend_from_slice(&[0; 6]);
        b.extend_from_slice(&2u16.to_be_bytes());
        b.extend_from_slice(&size.to_be_bytes());
        b.extend_from_slice(&(if version == 0 { 0i16 } else { -2i16 }).to_be_bytes());
        b.extend_from_slice(&0u16.to_be_bytes());
        b.extend_from_slice(&((rate.min(65535)) << 16).to_be_bytes());
        if version == 1 {
            let bytes = (size / 8) as u32;
            for v in [1u32, bytes, bytes * 2, bytes] {
                b.extend_from_slice(&v.to_be_bytes());
            }
        }
        b.extend_from_slice(ext);
        bx(fourcc, &b)
    };
    match d {
        Desc::V0(fourcc, size) => head(fourcc, 0, size, &[]),
        Desc::Wave(fourcc, size) => {
            let wave = bx(b"wave", &[bx(b"frma", fourcc), enda_box, vec![0; 8]].concat());
            head(fourcc, 1, size, &wave)
        }
        Desc::Direct(fourcc, size) => head(fourcc, 1, size, &enda_box),
        Desc::Iso(fourcc, le, bits) => head(fourcc, 0, bits, &bx(b"pcmC", &[0, 0, 0, 0, le as u8, bits as u8])),
        Desc::Lpcm(flags, bits) => {
            let mut b = vec![0u8; 6];
            b.extend_from_slice(&1u16.to_be_bytes());
            b.extend_from_slice(&2u16.to_be_bytes());
            b.extend_from_slice(&[0; 6]);
            b.extend_from_slice(&3u16.to_be_bytes());
            b.extend_from_slice(&16u16.to_be_bytes());
            b.extend_from_slice(&(-2i16).to_be_bytes());
            b.extend_from_slice(&0u16.to_be_bytes());
            b.extend_from_slice(&0x0001_0000u32.to_be_bytes());
            b.extend_from_slice(&72u32.to_be_bytes());
            b.extend_from_slice(&(rate as f64).to_bits().to_be_bytes());
            for v in [2u32, 0x7F00_0000, bits as u32, flags, bits as u32 / 8 * 2, 1] {
                b.extend_from_slice(&v.to_be_bytes());
            }
            bx(b"lpcm", &b)
        }
    }
}

/// A sample format: integer bits (8 to 32) or float (32 or 64), and byte order.
#[derive(Clone, Copy, Debug)]
struct Fmt {
    float: bool,
    bits: u32,
    le: bool,
}

/// Deterministic stereo test signal of `n` frames for `f`: a tone, noise and pulses, with every
/// value an exact integer of the format (or a float with digits beyond 24 bits).
fn signal(n: usize, f: Fmt) -> Vec<f64> {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut noise = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64 * 2. - 1.
    };
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        let t = i as f64 / 48_000.;
        let l = 0.3 * (2. * std::f64::consts::PI * 997. * t).sin() + 0.05 * noise();
        let r = if i % 4800 < 48 { 0.4 } else { -0.2 * (2. * std::f64::consts::PI * 313. * t).sin() };
        for x in [l, r] {
            out.push(if f.float {
                x
            } else {
                let full = (1i64 << (f.bits - 1)) as f64;
                let low = if f.bits == 32 { (noise() * 128.).round() } else { 0. };
                ((x * full).round() + low).clamp(-full, full - 1.) / full
            });
        }
    }
    out
}

fn bytes_of(x: &[f64], f: Fmt) -> Vec<u8> {
    let mut out = vec![];
    for &v in x {
        let mut b: Vec<u8> = match (f.float, f.bits) {
            (true, 32) => (v as f32).to_be_bytes().to_vec(),
            (true, _) => v.to_be_bytes().to_vec(),
            (false, bits) => {
                let i = (v * (1i64 << (bits - 1)) as f64).round() as i64;
                i.to_be_bytes()[8 - bits as usize / 8..].to_vec()
            }
        };
        if f.le {
            b.reverse();
        }
        out.extend_from_slice(&b);
    }
    out
}

/// A MOV-style file: `frames` video pictures and `x` as PCM described by `d`.
fn pcm_movie(path: &Path, d: Desc, enda: u16, f: Fmt, x: &[f64], frames: u32) {
    let data = bytes_of(x, f);
    let frame_bytes = f.bits as usize / 8 * 2;
    let samples = data
        .chunks(4800 * frame_bytes)
        .map(|c| OutSample { size: c.len() as u32, duration: (c.len() / frame_bytes) as u32, src: Src::Mem(c.to_vec()), cto: 0, sync: true })
        .collect();
    let audio = OutTrack {
        kind: Kind::Audio,
        timescale: 48_000,
        entry: entry(d, 48_000, enda),
        samples,
        edits: vec![],
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    };
    mux::write(path, &[picture_track(frames), audio], &[]).unwrap();
}

/// What the output must hold for each sample: 32-bit integers and 64-bit floats rounded once to
/// the 24-bit grid (half away from zero), every narrower format exactly.
fn as_read(x: &[f64], f: Fmt) -> Vec<f32> {
    x.iter()
        .map(|&v| match (f.float, f.bits) {
            (false, 32) | (true, 64) => ((v * 8_388_608.).round() / 8_388_608.) as f32,
            _ => v as f32,
        })
        .collect()
}

/// `bits`-bit integers as FLAC stores them.
fn ints(x: &[f32], bits: u32) -> Vec<i64> {
    let s = (1i64 << (bits - 1)) as f64;
    x.iter().map(|&v| (v as f64 * s).round().clamp(-s, s - 1.) as i64).collect()
}

/// The FLAC track of an edit output as integers, with its bit depth.
fn flac_ints(path: &Path) -> (Vec<i64>, u32) {
    let m = Mp4::open(path).unwrap();
    let t = m.audio().unwrap();
    assert_eq!(t.codec(), "flac", "{}", path.display());
    let bits = t.entry().sample_size as u32;
    let p = audio::decode_file(path).unwrap().unwrap();
    (ints(&p.samples, bits), bits)
}

const LE16: Fmt = Fmt { float: false, bits: 16, le: true };
const BE16: Fmt = Fmt { float: false, bits: 16, le: false };
const LE24: Fmt = Fmt { float: false, bits: 24, le: true };
const BE24: Fmt = Fmt { float: false, bits: 24, le: false };
const LE32: Fmt = Fmt { float: false, bits: 32, le: true };
const BE32: Fmt = Fmt { float: false, bits: 32, le: false };
const LEF: Fmt = Fmt { float: true, bits: 32, le: true };
const BEF: Fmt = Fmt { float: true, bits: 32, le: false };
const LEF64: Fmt = Fmt { float: true, bits: 64, le: true };
const BEF64: Fmt = Fmt { float: true, bits: 64, le: false };

/// Every way the descriptions in the wild state byte order and format.
fn layouts() -> Vec<(&'static str, Desc, u16, Fmt)> {
    vec![
        ("sowt", Desc::V0(b"sowt", 16), 0, LE16),
        ("twos", Desc::V0(b"twos", 16), 0, BE16),
        ("twos+enda", Desc::Wave(b"twos", 16), 1, LE16),
        ("in24 wave/enda 1", Desc::Wave(b"in24", 24), 1, LE24),
        ("in24 wave/enda 0", Desc::Wave(b"in24", 24), 0, BE24),
        ("in24 enda 1", Desc::Direct(b"in24", 24), 1, LE24),
        ("in24 bare", Desc::V0(b"in24", 24), 0, BE24),
        ("in32 wave/enda 1", Desc::Wave(b"in32", 32), 1, LE32),
        ("in32 wave/enda 0", Desc::Wave(b"in32", 32), 0, BE32),
        ("fl32 wave/enda 1", Desc::Wave(b"fl32", 32), 1, LEF),
        ("fl32 wave/enda 0", Desc::Wave(b"fl32", 32), 0, BEF),
        ("fl64 enda 1", Desc::Direct(b"fl64", 64), 1, LEF64),
        ("fl64 wave/enda 0", Desc::Wave(b"fl64", 64), 0, BEF64),
        ("in32 enda 1", Desc::Direct(b"in32", 32), 1, LE32),
        ("lpcm s16le", Desc::Lpcm(12, 16), 0, LE16),
        ("lpcm s16be", Desc::Lpcm(14, 16), 0, BE16),
        ("lpcm s24le", Desc::Lpcm(12, 24), 0, LE24),
        ("lpcm s24be", Desc::Lpcm(14, 24), 0, BE24),
        ("lpcm s32be", Desc::Lpcm(14, 32), 0, BE32),
        ("lpcm s32le", Desc::Lpcm(12, 32), 0, LE32),
        ("lpcm f64be", Desc::Lpcm(11, 64), 0, BEF64),
        ("lpcm f32le", Desc::Lpcm(9, 32), 0, LEF),
        ("lpcm f32be", Desc::Lpcm(11, 32), 0, BEF),
        ("ipcm le 24", Desc::Iso(b"ipcm", true, 24), 0, LE24),
        ("ipcm be 16", Desc::Iso(b"ipcm", false, 16), 0, BE16),
        ("fpcm le 32", Desc::Iso(b"fpcm", true, 32), 0, LEF),
    ]
}

/// QuickTime `in24`/`in32`/`fl32` with `enda` 1 were read big endian (near-full-scale
/// noise, made permanent in FLAC), `lpcm` ignored its format flags. Every description reads
/// back exactly, and trim, concat, mux and `audio` keep its samples.
#[test]
fn mov_pcm_keeps_its_byte_order_and_format_through_every_edit() {
    let dir = tmp("audio_formats", "pcm");
    let n = 19_200; // 0.4 s at 48 kHz
    let video_only = dir.join("video.mp4");
    mux::write(&video_only, &[picture_track(10)], &[]).unwrap();
    for (i, (name, d, enda, f)) in layouts().into_iter().enumerate() {
        let src = dir.join(format!("{i}.mov"));
        let x = signal(n, f);
        pcm_movie(&src, d, enda, f, &x, 10);
        let want = as_read(&x, f);
        // The reader: every sample as the source states it.
        let p = audio::decode_file(&src).unwrap().unwrap();
        assert_eq!((p.rate, p.channels, p.frames()), (48_000, 2, n), "{name}");
        let worst = p.samples.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(worst == 0., "{name}: read differs from the source by {worst} (codec {})", Mp4::open(&src).unwrap().audio().unwrap().codec());
        // `audio`: the measured level is the source's, and the WAV is the 16-bit source.
        let wav = dir.join(format!("{i}.wav"));
        let j = json(&["audio", s(&src), "--wav", s(&wav), "--json"]);
        let rms = (want.iter().map(|&v| v as f64 * v as f64).sum::<f64>() / want.len() as f64).sqrt();
        let got_rms = j["audio"]["rms_db"].as_f64().unwrap();
        assert!((got_rms - 20. * rms.log10()).abs() < 0.06, "{name}: audio rms {got_rms} dB, source {} dB", 20. * rms.log10());
        let w = audio::decode_file(&wav).unwrap().unwrap();
        assert!(ints(&w.samples, 16) == ints(&want, 16), "{name}: WAV is not the source at 16 bits");
        let bits = if f.bits == 16 && !f.float { 16 } else { 24 };
        // trim: frames [2, 8) at 25 fps = samples [3840, 15360).
        let cut = dir.join(format!("{i}-trim.mp4"));
        let j = json(&["trim", s(&src), "--start-frame", "2", "--end-frame", "8", "-o", s(&cut), "--json"]);
        assert_eq!(j["audio_mode"], "flac", "{name}: {j}");
        let (got, b) = flac_ints(&cut);
        assert_eq!(b, bits, "{name}: trim depth");
        assert!(got == ints(&want[3840 * 2..15360 * 2], bits), "{name}: trim is not the source window");
        // concat: the source twice.
        let joined = dir.join(format!("{i}-concat.mp4"));
        json(&["concat", s(&src), s(&src), "-o", s(&joined), "--json"]);
        let (got, _) = flac_ints(&joined);
        assert!(got == ints(&[&want[..], &want[..]].concat(), bits), "{name}: concat is not the source twice");
        // mux: the whole source under another video.
        let muxed = dir.join(format!("{i}-mux.mp4"));
        let j = json(&["mux", s(&video_only), "--audio", s(&src), "-o", s(&muxed), "--json"]);
        assert_eq!(j["audio_mode"], "flac", "{name}: {j}");
        let (got, _) = flac_ints(&muxed);
        assert!(got == ints(&want, bits), "{name}: mux is not the source");
    }
}

/// descriptions Retina cannot read exactly are refused with a structured "unsupported"
/// error instead of being guessed, and a float sample that is not a number is damage.
#[test]
fn unreadable_pcm_descriptions_and_non_finite_floats_are_refused() {
    let dir = tmp("audio_formats", "pcm-refused");
    let n = 4800;
    for (name, d, f) in [
        ("non-interleaved lpcm", Desc::Lpcm(12 | 0x20, 16), LE16),
        ("unsigned 16-bit lpcm", Desc::Lpcm(8, 16), LE16),
        ("20-bit lpcm", Desc::Lpcm(12, 20), LE24),
    ] {
        let src = dir.join(format!("{}.mov", name.replace(' ', "-")));
        pcm_movie(&src, d, 0, f, &signal(n, f), 3);
        for args in [vec!["audio", s(&src), "--json"], vec!["trim", s(&src), "--end-frame", "2", "-o", s(&dir.join("x.mp4")), "--json"]] {
            let (code, j) = json_any(&args);
            assert_eq!(code, Some(1), "{name}: {j}");
            assert_eq!(j["unsupported"]["kind"], "audio", "{name}: {j}");
            assert!(j["unsupported"]["detected"].as_str().unwrap().starts_with("pcm("), "{name}: {j}");
        }
    }
    let src = dir.join("nan.mov");
    let mut x = signal(n, BEF);
    x[2001] = f64::NAN;
    pcm_movie(&src, Desc::Wave(b"fl32", 32), 0, BEF, &x, 3);
    let (code, j) = json_any(&["audio", s(&src), "--json"]);
    assert_eq!(code, Some(1), "{j}");
    assert!(j["error"].as_str().unwrap().contains("not a number") && j["error"].as_str().unwrap().contains("frame 1000"), "{j}");
}

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// First and last sample above `thr` (any channel), and the frame count.
fn marks(p: &audio::Pcm, thr: f32) -> (usize, usize, usize) {
    let c = p.channels.max(1);
    let loud: Vec<usize> = p.samples.chunks_exact(c).enumerate().filter(|(_, f)| f.iter().any(|x| x.abs() > thr)).map(|(i, _)| i).collect();
    (loud.first().copied().unwrap_or(usize::MAX), loud.last().copied().unwrap_or(usize::MAX), p.frames())
}

/// a standalone MP3 was decoded from its first decoded sample with its end padding:
/// LAME's 1,105-sample delay shifted every marker later and the final one fell past the cut.
/// The Xing/Info tag's delay and padding are removed once, at decode; an untagged file keeps
/// every decoded sample. Positions are FFmpeg's decode of the same files (fixtures README).
#[test]
fn standalone_mp3_loses_its_encoder_delay_and_padding_once() {
    let dir = tmp("audio_formats", "mp3");
    let video = dir.join("video.mp4");
    mux::write(&video, &[picture_track(25)], &[]).unwrap();
    for (name, want) in [("mp3_lame_tag.mp3", (99, 23_661, 24_000)), ("mp3_no_tag.mp3", (1_204, 24_766, 25_344))] {
        let p = audio::decode_file(&fixture(name)).unwrap().unwrap();
        assert_eq!(marks(&p, 0.1), want, "{name}: decode");
        let j = json(&["audio", s(&fixture(name)), "--json"]);
        assert!((j["audio"]["duration_s"].as_f64().unwrap() - want.2 as f64 / 48_000.).abs() < 0.0006, "{name}: {j}");
        let out = dir.join(format!("{name}.mp4"));
        let j = json(&["mux", s(&video), "--audio", s(&fixture(name)), "-o", s(&out), "--json"]);
        assert!((j["audio_source_s"].as_f64().unwrap() - want.2 as f64 / 48_000.).abs() < 0.0006, "{name}: {j}");
        let o = audio::decode_file(&out).unwrap().unwrap();
        assert_eq!(marks(&o, 0.1), want, "{name}: mux");
        let q = |x: &[f32]| x.iter().map(|&v| (v as f64 * 32768.).round() as i32).collect::<Vec<_>>();
        assert!(q(&o.samples) == q(&p.samples), "{name}: the muxed sound is not the decode at 16 bits");
    }
}

/// a whole WAV that fits the video was floored onto the movie clock and floored again
/// to samples: 1,001 samples at 44.1 kHz became 1,000, one sample at 44.1/96/192 kHz no track.
/// Every sample survives, and a one-sample track is one FFmpeg decodes (not one tick long).
#[test]
fn a_whole_file_that_fits_keeps_its_last_sample() {
    let dir = tmp("audio_formats", "last");
    let video = dir.join("video.mp4");
    mux::write(&video, &[picture_track(5)], &[]).unwrap();
    for rate in [44_100, 48_000, 96_000, 192_000] {
        for n in [1usize, 2, 3, 1_001, 4_097] {
            let samples: Vec<f32> = (0..n).map(|i| if i + 1 == n { 0.5 } else { ((i * 7919 % 2000) as f32 - 1000.) / 4096. }).collect();
            let wav = dir.join(format!("{rate}-{n}.wav"));
            audio::write_wav(&audio::Pcm { channel_mask: 0, rate, channels: 1, samples: samples.clone(), codec: String::new() }, &wav).unwrap();
            let out = dir.join(format!("{rate}-{n}.mp4"));
            let j = json(&["mux", s(&video), "--audio", s(&wav), "-o", s(&out), "--json"]);
            assert_eq!(j["audio_mode"], "flac", "{rate} {n}: {j}");
            let p = audio::decode_file(&out).unwrap().unwrap();
            assert_eq!((p.rate, p.frames()), (rate, n), "{rate} Hz, {n} samples");
            assert!(p.samples == samples, "{rate} Hz, {n} samples: not the WAV");
            let m = Mp4::open(&out).unwrap();
            let t = m.audio().unwrap();
            assert!(
                t.samples.iter().any(|s| s.duration > 1) || t.samples.len() > 1,
                "{rate} Hz, {n}: a single one-tick sample (libavformat reads no bytes of it)"
            );
        }
    }
}

/// RFC 1321, written out here so the check does not use the encoder's own MD5.
fn md5(data: &[u8]) -> [u8; 16] {
    let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.).sin().abs() * 4_294_967_296.) as u32).collect();
    let r = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&(data.len() as u64 * 8).to_le_bytes());
    let mut h = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for chunk in msg.chunks(64) {
        let w: Vec<u32> = chunk.chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
        let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let t = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(k[i]).wrapping_add(w[g]).rotate_left(r[i / 16 * 4 + i % 4]));
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 16];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_le_bytes());
    }
    out
}

/// The STREAMINFO MD5 was 16 zero bytes ("not computed"): it is the MD5 of the decoded
/// samples, interleaved signed little endian at the stream's byte width, as `flac -t` checks.
#[test]
fn flac_states_the_md5_of_its_samples() {
    let dir = tmp("audio_formats", "md5");
    let video = dir.join("video.mp4");
    mux::write(&video, &[picture_track(10)], &[]).unwrap();
    for (f, d) in [(LE16, Desc::V0(b"sowt", 16)), (LE24, Desc::Wave(b"in24", 24))] {
        let src = dir.join(format!("{}.mov", f.bits));
        pcm_movie(&src, d, 1, f, &signal(19_200, f), 10);
        let out = dir.join(format!("{}.mp4", f.bits));
        json(&["trim", s(&src), "--start-frame", "1", "--end-frame", "9", "-o", s(&out), "--json"]);
        let m = Mp4::open(&out).unwrap();
        let e = m.audio().unwrap().entry();
        let stated: [u8; 16] = e.config[e.config.len() - 16..].try_into().unwrap();
        let (ints, bits) = flac_ints(&out);
        let bytes: Vec<u8> = ints.iter().flat_map(|v| v.to_le_bytes()[..bits as usize / 8].to_vec()).collect();
        assert_eq!(stated, md5(&bytes), "{bits}-bit MD5");
        assert_ne!(stated, [0; 16]);
        assert_eq!(md5(b"abc"), [0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1, 0x7f, 0x72]);
    }
}

/// Memory: a 250-clip join under a 512 MiB address-space limit aborted the process (a failed
/// small allocation after the decoded clips, the whole timeline and its integer copy were all
/// held). The aggregate is checked before decoding, FLAC is encoded block by block from the
/// clips, and every run either succeeds or reports a JSON error: never a signal.
#[cfg(target_os = "linux")]
#[test]
fn a_long_join_under_a_memory_limit_fails_cleanly_or_succeeds() {
    use std::os::unix::process::CommandExt;
    let dir = tmp("audio_formats", "memory");
    let clip = dir.join("clip.mp4");
    let tone = sound(2., |t| sine(t, 440., 0.3));
    let stereo = audio::Pcm { channels: 2, samples: tone.samples.iter().flat_map(|&x| [x, -x]).collect(), ..tone };
    encode_av(&clip, 64, 48, 25, 50, bar, Some(&stereo));
    for n in [250usize, 300, 600] {
        let out = dir.join(format!("{n}.mp4"));
        let mut args: Vec<&str> = vec!["concat"];
        args.extend(std::iter::repeat_n(s(&clip), n));
        args.extend(["-o", s(&out), "--json"]);
        let mut cmd = std::process::Command::new(BIN);
        cmd.args(&args);
        // SAFETY: setrlimit is async-signal-safe; the closure touches nothing else.
        unsafe {
            cmd.pre_exec(|| {
                let lim = libc::rlimit { rlim_cur: 512 << 20, rlim_max: 512 << 20 };
                libc::setrlimit(libc::RLIMIT_AS, &lim);
                Ok(())
            });
        }
        let o = cmd.output().unwrap();
        let code = o.status.code();
        assert!(code == Some(0) || code == Some(1), "{n} clips: killed by a signal ({:?}): {}", o.status, String::from_utf8_lossy(&o.stderr));
        let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        if code == Some(1) {
            assert!(j["error"].as_str().unwrap().contains("not enough memory"), "{n}: {j}");
        } else {
            assert_eq!(j["audio_mode"], "flac", "{n}: {j}");
        }
        // 250 clips (500 s of stereo) fit in 512 MiB once the timeline is not held twice
        // (about 340 MB resident); 600 do not.
        match n {
            250 => assert_eq!(code, Some(0), "250 clips: {j}"),
            600 => assert_eq!(code, Some(1), "600 clips: {j}"),
            _ => {}
        }
    }
}

/// A large `pasp` (80000:40001, nominally 2:1) was kept in the container while the H.264 VUI
/// clamped only its numerator to 65535 (65535:40001): Firefox showed 1179×576 instead of
/// 1440×576. Both terms are brought into 16 bits together, and a mixed-SAR join names both
/// ratios and one explicit square-pixel size.
#[test]
fn large_pixel_aspect_ratios_keep_their_shape() {
    use retina::media::h264;
    // The rewritten SPS states one fraction of 16-bit terms with the same shape.
    let mut enc = H264Writer::new(720, 576, 25., &EncodeOpts::default()).unwrap();
    enc.push_rgb(&Rgb::new(720, 576)).unwrap();
    let t = enc.into_track().unwrap();
    let e = &t.entry;
    let at = e.windows(4).position(|w| w == b"avcC").unwrap();
    let cfg = h264::parse_avcc(&e[at + 4..]).unwrap();
    for (n, d) in [(80_000u32, 40_001u32), (40_001, 80_000), (65_536, 65_535), (64, 45)] {
        let sps = h264::sps_with_sar(&cfg.sps[0], (n, d)).unwrap();
        let (a, b) = h264::parse_sps(&sps).unwrap().sar;
        let err = (a as f64 / b as f64) / (n as f64 / d as f64) - 1.;
        assert!(err.abs() <= 1. / 32_768., "{n}:{d} -> {a}:{b} ({err})");
    }
    let sps = h264::sps_with_sar(&cfg.sps[0], (80_000, 40_001)).unwrap();
    let (a, b) = h264::parse_sps(&sps).unwrap().sar;
    assert_eq!((720u64 * a as u64 + b as u64 / 2) / b as u64, 1440, "displayed width");
}

#[test]
fn a_mixed_pixel_aspect_join_names_both_ratios_and_a_size() {
    let dir = tmp("audio_formats", "sar");
    let [wide, square, out] = ["wide", "square", "out"].map(|p| dir.join(format!("{p}.mp4")));
    let mut enc = H264Writer::new(64, 48, 25., &EncodeOpts::default()).unwrap();
    enc.set_sar((64, 45));
    for _ in 0..3 {
        enc.push_rgb(&Rgb::new(64, 48)).unwrap();
    }
    mux::write(&wide, &[enc.into_track().unwrap()], &[]).unwrap();
    mux::write(&square, &[picture_track(3)], &[]).unwrap();
    let (code, j) = json_any(&["concat", s(&wide), s(&square), "-o", s(&out), "--json"]);
    assert_eq!(code, Some(1), "{j}");
    let e = j["error"].as_str().unwrap();
    assert!(e.contains("1:1") && e.contains("64:45") && e.contains("--width 90 --height 48"), "{e}");
}

/// Found by the tightened harness (seed 160317): a join floors its seams cumulatively, so a
/// clip's slot can hold one sample more than its length rounds to (24,028 for a 0.5005697 s
/// clip at 48 kHz); that sample was the previous one repeated instead of the source's own.
/// Every sample of every clip is the source's.
#[test]
fn a_join_fills_every_seam_sample_from_the_source() {
    let dir = tmp("audio_formats", "seams");
    // 12 pictures at 24000/1001 fps on a 12,288 Hz clock (512/513 ticks): 0.50056966 s, not a
    // whole number of 1/720000 s ticks.
    let mut v = picture_track(12);
    v.timescale = 12_288;
    for (i, s) in v.samples.iter_mut().enumerate() {
        s.duration = if [0, 3, 5, 7, 9, 11].contains(&i) { 512 } else { 513 };
    }
    v.edits.clear();
    let media: u32 = v.samples.iter().map(|s| s.duration).sum();
    let x = signal(48_000, LE16);
    let data = bytes_of(&x, LE16);
    let audio = OutTrack {
        kind: Kind::Audio,
        timescale: 48_000,
        entry: entry(Desc::V0(b"sowt", 16), 48_000, 0),
        samples: data
            .chunks(4800 * 4)
            .map(|c| OutSample { size: c.len() as u32, duration: (c.len() / 4) as u32, src: Src::Mem(c.to_vec()), cto: 0, sync: true })
            .collect(),
        edits: vec![],
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    };
    let clip = dir.join("clip.mov");
    mux::write(&clip, &[v, audio], &[]).unwrap();
    let out = dir.join("joined.mp4");
    let j = json(&["concat", s(&clip), s(&clip), s(&clip), s(&clip), "-o", s(&out), "--json"]);
    assert_eq!(j["audio_mode"], "flac", "{j}");
    let (got, bits) = flac_ints(&out);
    assert_eq!(bits, 16);
    let src = ints(&as_read(&x, LE16), 16);
    // The clip lasts its media, floored to the movie clock; seams at the floor of each tick.
    let len = (media as u64 * 720_000) / 12_288;
    let at = |t: u64| (t * 48_000 / 720_000) as usize;
    assert_eq!(got.len(), at(4 * len) * 2);
    for k in 0..4u64 {
        let (lo, hi) = (at(k * len), at((k + 1) * len));
        assert!(got[lo * 2..hi * 2] == src[..(hi - lo) * 2], "clip {k}: samples [{lo}, {hi}) are not the source's first {}", hi - lo);
    }
}

/// 32-bit integer and 64-bit float PCM went through `f32` before the 24-bit
/// rounding, so about one sample in eight came out one step off. FFmpeg-made MOV files (see
/// the fixtures README) against FFmpeg's own decode rounded once: SHA-256 of the integers.
#[test]
fn ffmpeg_made_mov_pcm_reads_as_ffmpeg_decodes_it() {
    use sha2::{Digest, Sha256};
    let dir = tmp("audio_formats", "ffmpeg-pcm");
    let video = dir.join("video.mp4");
    mux::write(&video, &[picture_track(1)], &[]).unwrap();
    for (name, bits, frames, want) in [
        ("in24le_wave.mov", 24, 960, "8e8178a8cda9bf5b9c02925ac1212b219ff3495db257346f286db9aac40e8205"),
        ("in32le_wave.mov", 24, 960, "553477cf1cd713f4564f03c61289ac55e9d16194575e36ab06352f3b0c6a4fef"),
        ("fl32le_wave.mov", 24, 960, "6ac23c1bbdc18c41127f8535822b90ade5b1ab1b2227db1287eec4f4e47635d9"),
        ("fl64be.mov", 24, 960, "8e8178a8cda9bf5b9c02925ac1212b219ff3495db257346f286db9aac40e8205"),
        ("sowt.mov", 16, 960, "d65662c20418e57f3ed5e8710e9ee15899cc58b573c8c73224ee3c2836ef73c0"),
        ("lpcm_s24be_96k.mov", 24, 960, "8e8178a8cda9bf5b9c02925ac1212b219ff3495db257346f286db9aac40e8205"),
        ("lpcm_f32le_96k.mov", 24, 960, "6ac23c1bbdc18c41127f8535822b90ade5b1ab1b2227db1287eec4f4e47635d9"),
        ("lpcm_s32be_96k.mov", 24, 960, "517da612560bacfab4f77fa8b06e2a437355b263286ae8351acde5567704f948"),
    ] {
        let src = fixture(&format!("pcm/{name}"));
        let hash = |v: &[i64]| {
            Sha256::digest(v.iter().flat_map(|&x| (x as i32).to_le_bytes()).collect::<Vec<u8>>()).iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        let p = audio::decode_file(&src).unwrap().unwrap();
        assert_eq!(p.frames(), frames, "{name}");
        assert_eq!(hash(&ints(&p.samples, bits)), want, "{name}: reading");
        let out = dir.join(format!("{name}.mp4"));
        json(&["mux", s(&video), "--audio", s(&src), "-o", s(&out), "--json"]);
        let (got, b) = flac_ints(&out);
        assert_eq!((b, hash(&got).as_str()), (bits, want), "{name}: mux");
    }
}

/// Symphonia's gapless mode dropped everything past the frame count the
/// Xing/Info tag states (an MP3 appended to another lost the second one) and ignored a LAME
/// extension whose checksum failed. libavformat removes the delay, then only the padding
/// window before that count, keeps what follows, ignores the count when the file is much
/// larger than the tag says, and applies the delays whatever the checksum. FFmpeg's decode of
/// each variant (frames, first and last sample above 0.1) is the expectation.
#[test]
fn mp3_gapless_follows_libavformat_on_joined_and_edited_files() {
    let dir = tmp("audio_formats", "mp3-edge");
    let base = std::fs::read(fixture("mp3_lame_tag.mp3")).unwrap();
    let info = base.windows(4).position(|w| w == b"Info").unwrap();
    let enc = base.windows(4).position(|w| w == b"Lavc").unwrap();
    let joined = [base.clone(), base.clone()].concat();
    let mut half = base.clone();
    let frames = u32::from_be_bytes(base[info + 8..info + 12].try_into().unwrap());
    half[info + 8..info + 12].copy_from_slice(&(frames / 2).to_be_bytes());
    let mut bad_crc = base.clone();
    bad_crc[enc..enc + 4].copy_from_slice(b"LAME");
    // ID3v2 tags before the first frame (all of them are skipped; the size check counts only
    // the bytes after the frame header), and junk after them (no gapless information then).
    let id3 =
        |n: usize| [b"ID3\x03\x00\x00".to_vec(), vec![(n >> 21) as u8 & 127, (n >> 14) as u8 & 127, (n >> 7) as u8 & 127, n as u8 & 127], vec![0; n]].concat();
    let big_tag = [id3(4096), base.clone()].concat();
    let two_tags = [id3(64), id3(4096), base.clone()].concat();
    let junk = [id3(64), vec![0; 100], base.clone()].concat();
    for (name, bytes, want) in [
        ("joined", joined, (99, 49_005, 49_583)),
        ("half", half, (99, 23_422, 24_000)),
        ("bad-crc", bad_crc, (99, 23_661, 24_000)),
        ("big-tag", big_tag, (99, 23_661, 24_000)),
        ("two-tags", two_tags, (99, 23_661, 24_000)),
        ("junk", junk, (1_204, 24_766, 25_344)),
    ] {
        let path = dir.join(format!("{name}.mp3"));
        std::fs::write(&path, bytes).unwrap();
        let p = audio::decode_file(&path).unwrap().unwrap();
        assert_eq!(marks(&p, 0.1), want, "{name}");
    }
}

/// A float WAV with NaN and infinity was analysed as null levels and written
/// to FLAC as silence and full scale. Every decoder's output is checked.
#[test]
fn a_float_wav_that_is_not_a_number_is_refused() {
    let dir = tmp("audio_formats", "nan-wav");
    let mut data = vec![0f32; 4800 * 2];
    data[2001] = f32::NAN;
    data[4000] = f32::INFINITY;
    let bytes: Vec<u8> = data.iter().flat_map(|x| x.to_le_bytes()).collect();
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(4 + 24 + 8 + bytes.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    for v in [
        16u32.to_le_bytes().to_vec(),
        3u16.to_le_bytes().to_vec(),
        2u16.to_le_bytes().to_vec(),
        48_000u32.to_le_bytes().to_vec(),
        (48_000u32 * 8).to_le_bytes().to_vec(),
        8u16.to_le_bytes().to_vec(),
        32u16.to_le_bytes().to_vec(),
    ] {
        wav.extend_from_slice(&v);
    }
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    wav.extend_from_slice(&bytes);
    let path = dir.join("nan.wav");
    std::fs::write(&path, wav).unwrap();
    let video = dir.join("video.mp4");
    mux::write(&video, &[picture_track(5)], &[]).unwrap();
    for args in [vec!["audio", s(&path), "--json"], vec!["mux", s(&video), "--audio", s(&path), "-o", s(&dir.join("out.mp4")), "--json"]] {
        let (code, j) = json_any(&args);
        assert_eq!(code, Some(1), "{j}");
        let e = j["error"].as_str().unwrap();
        assert!(e.contains("not a number") && e.contains("frame 1000") && e.contains("nan.wav"), "{j}");
    }
}

/// A whole MOV/MP4 track that fits the video was measured in seconds and its
/// end tick rounded down by an epsilon: 1 sample at 47,999 Hz (15.0003 ticks) became no
/// track, 604 at 44,101 Hz and 817 at 22,254 Hz lost their last sample.
#[test]
fn a_whole_track_at_an_odd_rate_keeps_its_last_sample() {
    let dir = tmp("audio_formats", "odd-rate");
    let video = dir.join("video.mp4");
    mux::write(&video, &[picture_track(5)], &[]).unwrap();
    for (rate, n) in [(47_999u32, 1usize), (44_101, 604), (22_254, 817), (47_999, 1_001)] {
        let x: Vec<f64> = (0..n).map(|i| if i + 1 == n { 0.5 } else { ((i * 7919 % 2000) as f64 - 1000.) / 4096. }).collect();
        let data: Vec<u8> = x.iter().flat_map(|&v| ((v * 32768.).round() as i16).to_le_bytes()).collect();
        let audio = OutTrack {
            kind: Kind::Audio,
            timescale: rate,
            entry: {
                let mut e = entry(Desc::V0(b"sowt", 16), rate, 0);
                e[24..26].copy_from_slice(&1u16.to_be_bytes()); // mono
                e
            },
            samples: vec![OutSample { size: data.len() as u32, duration: n as u32, src: Src::Mem(data), cto: 0, sync: true }],
            edits: vec![],
            width: 0,
            height: 0,
            rotation: 0,
            mirror: false,
            language: *b"und",
        };
        let src = dir.join(format!("{rate}-{n}.mov"));
        mux::write(&src, &[audio], &[]).unwrap();
        let out = dir.join(format!("{rate}-{n}.mp4"));
        let j = json(&["mux", s(&video), "--audio", s(&src), "-o", s(&out), "--json"]);
        assert_eq!(j["audio_mode"], "flac", "{rate} {n}: {j}");
        let p = audio::decode_file(&out).unwrap().unwrap();
        assert_eq!((p.rate, p.frames()), (rate, n), "{rate} Hz, {n} samples");
        assert!(ints(&p.samples, 16) == x.iter().map(|&v| (v * 32768.).round() as i64).collect::<Vec<_>>(), "{rate} Hz, {n}: not the track");
    }
}

/// A stretch resampled to the join's rate could end
/// one or two samples short of its slot, and the gap was the last sample repeated. A 1 kHz tone
/// at 44.1 kHz joined with a 48 kHz clip never repeats a sample at the end of its slot.
#[test]
fn a_resampled_join_fills_its_seams_from_real_samples() {
    let dir = tmp("audio_formats", "resampled-seams");
    let clip = |name: &str, rate: u32, frames: usize| {
        let mut v = picture_track(frames as u32);
        v.timescale = 12_288;
        for (i, s) in v.samples.iter_mut().enumerate() {
            s.duration = if i % 2 == 0 { 512 } else { 513 };
        }
        v.edits.clear();
        let n = rate as usize; // one second of tone, longer than any clip
        let data: Vec<u8> =
            (0..n).flat_map(|i| ((0.4 * (2. * std::f64::consts::PI * 1000. * i as f64 / rate as f64).sin() * 32768.).round() as i16).to_le_bytes()).collect();
        let mut e = entry(Desc::V0(b"sowt", 16), rate, 0);
        e[24..26].copy_from_slice(&1u16.to_be_bytes());
        let audio = OutTrack {
            kind: Kind::Audio,
            timescale: rate,
            entry: e,
            samples: data
                .chunks(2 * 4096)
                .map(|c| OutSample { size: c.len() as u32, duration: (c.len() / 2) as u32, src: Src::Mem(c.to_vec()), cto: 0, sync: true })
                .collect(),
            edits: vec![],
            width: 0,
            height: 0,
            rotation: 0,
            mirror: false,
            language: *b"und",
        };
        let path = dir.join(name);
        mux::write(&path, &[v, audio], &[]).unwrap();
        path
    };
    for frames in [7usize, 9, 11, 12, 13] {
        let (a, b) = (clip(&format!("a{frames}.mov"), 44_100, frames), clip(&format!("b{frames}.mov"), 48_000, frames));
        let out = dir.join(format!("{frames}.mp4"));
        let j = json(&["concat", s(&a), s(&b), s(&a), "-o", s(&out), "--json"]);
        assert_eq!(j["audio_mode"], "flac", "{j}");
        let p = audio::decode_file(&out).unwrap().unwrap();
        assert_eq!(p.rate, 48_000);
        let m = Mp4::open(&a).unwrap();
        let ticks: u64 = m.video().unwrap().samples.iter().map(|s| s.duration as u64).sum::<u64>() * 720_000 / 12_288;
        let at = |t: u64| (t * 48_000 / 720_000) as usize;
        for k in [1u64, 3] {
            let end = at(k * ticks);
            let x = &p.samples;
            assert!(
                x[end - 1] != x[end - 2] && x[end - 2] != x[end - 3],
                "{frames} frames, clip {k}: the slot ends on a repeated sample: {:?}",
                &x[end - 4..end]
            );
        }
    }
}

/// A track whose entry states no rate (FFmpeg writes 0 above 65535 Hz) was
/// decoded two seconds, not two samples, past each stretch: 100 short clips of a long 96 kHz
/// track then needed gigabytes. Each stretch decodes about its own length.
#[cfg(target_os = "linux")]
#[test]
fn a_join_of_high_rate_clips_decodes_only_their_stretches() {
    use std::os::unix::process::CommandExt;
    let dir = tmp("audio_formats", "rate0");
    let mut e = entry(Desc::V0(b"sowt", 16), 48_000, 0);
    e[32..36].copy_from_slice(&0u32.to_be_bytes()); // no rate in the entry
    let n = 6 * 96_000;
    let data: Vec<u8> = (0..n * 2).flat_map(|i| (((i * 7) % 2000) as i16 - 1000).to_le_bytes()).collect();
    let audio = OutTrack {
        kind: Kind::Audio,
        timescale: 96_000,
        entry: e,
        samples: data
            .chunks(4 * 9600)
            .map(|c| OutSample { size: c.len() as u32, duration: (c.len() / 4) as u32, src: Src::Mem(c.to_vec()), cto: 0, sync: true })
            .collect(),
        edits: vec![],
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    };
    let clip = dir.join("clip.mov");
    mux::write(&clip, &[picture_track(5), audio], &[]).unwrap();
    assert_eq!(audio::decode_file(&clip).unwrap().unwrap().rate, 96_000);
    let out = dir.join("joined.mp4");
    let mut args: Vec<&str> = vec!["concat"];
    args.extend(std::iter::repeat_n(s(&clip), 100));
    args.extend(["-o", s(&out), "--json"]);
    let mut cmd = std::process::Command::new(BIN);
    cmd.args(&args);
    // 100 stretches of 0.2 s at 96 kHz stereo are 15 MB of samples; 2.2 s each would be 169.
    // SAFETY: setrlimit is async-signal-safe; the closure touches nothing else.
    unsafe {
        cmd.pre_exec(|| {
            let lim = libc::rlimit { rlim_cur: 200 << 20, rlim_max: 200 << 20 };
            libc::setrlimit(libc::RLIMIT_AS, &lim);
            Ok(())
        });
    }
    let o = cmd.output().unwrap();
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(o.status.code(), Some(0), "{j}");
    let p = audio::decode_file(&out).unwrap().unwrap();
    assert_eq!((p.rate, p.frames()), (96_000, 100 * 19_200));
}

/// The default FLAC note called a lossy source's rounded decode lossless
/// without saying so. It names the rounding when samples were rounded, and nothing when not.
#[test]
fn the_flac_note_says_what_was_rounded() {
    let dir = tmp("audio_formats", "note");
    let video = dir.join("video.mp4");
    mux::write(&video, &[picture_track(25)], &[]).unwrap();
    let note = |src: &std::path::Path, out: &str| {
        let j = json(&["mux", s(&video), "--audio", s(src), "-o", s(&dir.join(out)), "--json"]);
        j["notes"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_string()).find(|n| n.starts_with("audio written as FLAC")).unwrap()
    };
    let mp3 = note(&fixture("mp3_lame_tag.mp3"), "mp3.mp4");
    assert!(mp3.contains("after rounding to 16 bits") && mp3.contains("--audio-mode opus"), "{mp3}");
    let wav = dir.join("tone.wav");
    audio::write_wav(&sound(0.5, |t| sine(t, 440., 0.3)), &wav).unwrap();
    let pcm = note(&wav, "wav.mp4");
    assert!(pcm.contains("lossless for the decoded samples:") && !pcm.contains("after"), "{pcm}");
}
