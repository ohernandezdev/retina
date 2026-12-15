//! Every FFmpeg option that Retina accepts without doing all of what FFmpeg does with it, and
//! what happens to each: it changes nothing in the file here ([`Verdict::Same`]), it steers an
//! encoder that Retina does not have ([`Verdict::Warn`]: the command runs and one line says
//! what was not applied), or it would change the file in a way Retina cannot do
//! ([`Verdict::Refuse`]: exit status 69). Nothing is dropped in silence: `args::parse` accepts an
//! option only when it implements it or when it has a row in [`TABLE`].

use super::args::unsupported;
use super::expr::{Expr, Regs};
use super::filter::Q;
use anyhow::{anyhow, bail, Result};

/// What the output is written with, for the options only some encoders read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enc {
    H264,
    Vp8,
    Vp9,
    Png,
    Jpeg,
    Webp,
    Gif,
    Raw,
    Aac,
    Opus,
    Flac,
    Pcm,
    Copy,
}

/// What becomes of one option.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// The file is the same with it and without it.
    Same,
    /// Implemented (here or by the encoder that reads it).
    Applied,
    /// Not applied: the command runs and says so.
    Warn,
    /// Would change the file: the command stops with 69.
    Refuse(&'static str),
}
use Verdict::*;

/// The class of an option, for the reference; `check` decides each value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// (a) The file is the same with it and without it: accepted in silence.
    Nothing,
    /// (b) Implemented.
    Applied,
    /// (w) Accepted with one warning line that says it was not applied.
    Warned,
    /// (c) Changes the file and is not implemented: exit status 69.
    Refused,
    /// Applied by some encoders, warned or of no effect with the others.
    ByEncoder,
    /// Depends on the value; `why` says which values do what.
    ByValue,
}

pub struct Row {
    pub name: &'static str,
    pub class: Class,
    /// Which stream kinds it is about: 'v', 'a', or 'f' for the whole file.
    pub kind: char,
    /// What it does in FFmpeg and what Retina does with it, for docs/REFERENCE.md.
    pub why: &'static str,
    pub check: fn(&str, Option<Enc>) -> Verdict,
}

const fn row(name: &'static str, class: Class, kind: char, why: &'static str, check: fn(&str, Option<Enc>) -> Verdict) -> Row {
    Row { name, class, kind, why, check }
}

fn same(_: &str, _: Option<Enc>) -> Verdict {
    Same
}

/// Encoder tuning: x264's (and x265's) knobs steer decisions OpenH264 makes its own way.
fn h264_tuning(_: &str, e: Option<Enc>) -> Verdict {
    if e == Some(Enc::H264) {
        Warn
    } else {
        Same
    }
}

/// Flag lists (`+a-b`, `a+b`): Same when every flag turned on is in `ok`.
fn flags(v: &str, ok: &[&str], why: &'static str) -> Verdict {
    let mut on = true;
    let mut name = String::new();
    let mut bad = false;
    for c in v.chars().chain("+".chars()) {
        if c == '+' || c == '-' {
            bad |= on && !name.is_empty() && !ok.contains(&name.as_str());
            name.clear();
            on = c == '+';
        } else {
            name.push(c);
        }
    }
    if bad {
        Refuse(why)
    } else {
        Same
    }
}

fn zero(v: &str, why: &'static str) -> Verdict {
    if matches!(v, "0" | "false") {
        Same
    } else {
        Refuse(why)
    }
}

/// The options with a row. `args::parse` implements the others it accepts, or refuses them.
pub const TABLE: &[Row] = &[
    // Reading, buffering and threads: the same file.
    row("threads", Class::Nothing, 'f', "threads to use (RETINA_THREADS too); the file does not depend on it", same),
    row("filter_threads", Class::Nothing, 'f', "threads; the file does not depend on it", same),
    row("filter_complex_threads", Class::Nothing, 'f', "threads; the file does not depend on it", same),
    row("max_muxing_queue_size", Class::Nothing, 'f', "a buffer Retina does not have", same),
    row("thread_queue_size", Class::Nothing, 'f', "a buffer Retina does not have", same),
    row("probesize", Class::Nothing, 'f', "how much FFmpeg reads to guess the streams; Retina reads the index", same),
    row("analyzeduration", Class::Nothing, 'f', "as probesize", same),
    row("stats_period", Class::Nothing, 'f', "how often progress is printed", same),
    row("max_interleave_delta", Class::Nothing, 'f', "interleaving of packets, not their contents", same),
    row("max_delay", Class::Nothing, 'f', "MPEG-TS and RTP muxing, which Retina does not write", same),
    row("muxdelay", Class::Nothing, 'f', "MPEG-PS/TS muxing, which Retina does not write", same),
    row("muxpreload", Class::Nothing, 'f', "MPEG-PS/TS muxing, which Retina does not write", same),
    row("dts_delta_threshold", Class::Nothing, 'f', "only for streams whose timestamps jump", same),
    row("metadata_header_padding", Class::Nothing, 'f', "padding after the tags, for later edits", same),
    row("strict", Class::ByValue, 'f', "permission for experimental encoders: very, strict, normal, unofficial and experimental change nothing here", |v, _| {
        if matches!(v, "very" | "strict" | "normal" | "unofficial" | "experimental") || v.parse::<i32>().is_ok_and(|n| (-2..=2).contains(&n)) {
            Same
        } else {
            Refuse("not a value FFmpeg knows (very, strict, normal, unofficial, experimental)")
        }
    }),
    row("write_tmcd", Class::Nothing, 'f', "Retina never writes a timecode track", same),
    row("pred", Class::Nothing, 'v', "PNG row prediction: the same pixels in fewer or more bytes", same),
    row("chroma_sample_location", Class::Nothing, 'v', "FFmpeg 8 writes the same file with H.264, VP8 and VP9 (measured)", same),
    row("sc_threshold", Class::Nothing, 'v', "scene-cut key frames, which Retina does not insert: key frames come every -g frames", same),
    row("keyint_min", Class::Nothing, 'v', "the least distance between scene-cut key frames, which Retina does not insert", same),
    row("err_detect", Class::ByValue, 'f', "how strict decoders are; `explode` is refused", |v, _| {
        if v.contains("explode") {
            Refuse("stopping at the first decoding error is not implemented")
        } else {
            Same
        }
    }),
    row("fflags", Class::ByValue, 'f', "genpts, discardcorrupt, nobuffer, fastseek, autobsf, flush_packets and bitexact change nothing here; the others are refused", |v, _| {
        flags(v, &["genpts", "discardcorrupt", "nobuffer", "fastseek", "autobsf", "flush_packets", "bitexact", "shortest"], "this demuxer or muxer flag is not implemented")
    }),
    row("flags", Class::ByValue, 'v', "global_header, bitexact, cgop (key frames start closed groups here), low_delay and output_corrupt change nothing here; the others (interlaced coding, gray, qpel...) are refused", |v, _| {
        flags(v, &["global_header", "bitexact", "cgop", "low_delay", "output_corrupt", "unaligned", "loop"], "this codec flag is not implemented")
    }),
    row("flags2", Class::ByValue, 'v', "fast and local_header change nothing here; the others are refused", |v, _| flags(v, &["fast", "local_header"], "this codec flag is not implemented")),
    row("seek_timestamp", Class::ByValue, 'f', "-ss as an absolute timestamp is refused (0, the default, is accepted)", |v, _| zero(v, "-ss is relative to the start of the file in Retina")),
    row("use_editlist", Class::ByValue, 'f', "1, the default, is what Retina writes; 0 is refused", |v, _| {
        if v == "0" {
            Refuse("Retina states delays and encoder priming in edit lists")
        } else {
            Same
        }
    }),
    row("frag_duration", Class::Refused, 'f', "fragmented MP4 is refused", |_, _| Refuse("Retina writes plain MP4 files with the index first (+faststart), not fragmented ones")),
    row("dither_method", Class::ByValue, 'a', "dither of the resampler is refused", |v, _| {
        if matches!(v, "0" | "none") {
            Same
        } else {
            Refuse("resampling with dither is not implemented")
        }
    }),
    row("disposition", Class::ByValue, 'f', "Retina marks the streams it writes as default, like FFmpeg with one stream of each kind; other dispositions are refused", |v, _| {
        if matches!(v, "default" | "+default") {
            Same
        } else {
            Refuse("only the default disposition is written")
        }
    }),
    // Timestamps that Retina keeps its own way.
    row("avoid_negative_ts", Class::Warned, 'f', "shifts the timestamps of the whole file so that none is negative; Retina keeps them and hides what comes before 0 with an edit list, so the file starts at 0 in players (make_zero starts FFmpeg's video one audio frame late)", |v, _| {
        if matches!(v, "auto" | "-1" | "disabled" | "0") {
            Same
        } else {
            Warn
        }
    }),
    row("enc_time_base", Class::Warned, 'f', "the encoder's clock; Retina keeps each frame's time to 1/90000 s or better", |v, _| if v == "0" { Same } else { Warn }),
    row("async", Class::Warned, 'a', "stretches audio to its timestamps; Retina writes gaps as silence or an edit list and does not stretch", |v, _| if v == "0" { Same } else { Warn }),
    // Rows of `args::parse` that are implemented with limits.
    row("map_metadata", Class::ByValue, 'f', "tags are copied from the first input (title, artist, comment, language...); -1 drops them; another input or a single stream is refused", |v, _| {
        if matches!(v, "-1" | "0" | "0:g" | "g:0:g") {
            Applied
        } else {
            Refuse("tags are copied from the first input or not at all (-1)")
        }
    }),
    row("map_chapters", Class::ByValue, 'f', "Retina does not write chapters: -1 is what it does; copying them is refused", |v, _| {
        if v == "-1" {
            Same
        } else {
            Refuse("chapters are not written")
        }
    }),
    row("tag", Class::Applied, 'v', "the codec's name in the MP4 (hvc1, hev1, avc1, avc3)", |_, _| Applied),
    row("brand", Class::Applied, 'f', "the MP4's major brand", |_, _| Applied),
    row("video_track_timescale", Class::Applied, 'f', "the MP4 video track's clock", |_, _| Applied),
    row("colorspace", Class::Applied, 'v', "converts the picture to this matrix and tags it", |_, _| Applied),
    row("color_range", Class::Applied, 'v', "converts the picture to this range and tags it", |_, _| Applied),
    row("color_primaries", Class::Applied, 'v', "tags the stream (the picture is not converted)", |_, _| Applied),
    row("color_trc", Class::Applied, 'v', "tags the stream (the picture is not converted)", |_, _| Applied),
    row("force_key_frames", Class::Applied, 'v', "key frames at times, by expression or where the source has them", |_, e| match e {
        Some(Enc::H264 | Enc::Vp8 | Enc::Vp9) => Applied,
        _ => Same,
    }),
    row("level", Class::ByEncoder, 'v', "written in the H.264 stream; libvpx chooses its own", |_, e| match e {
        Some(Enc::H264) => Applied,
        Some(Enc::Vp9) => Warn,
        _ => Same,
    }),
    row("profile", Class::ByValue, 'v', "H.264 baseline is written without CABAC, main and high as Main; VP9 profile 0 and AAC-LC only", |v, e| match e {
        Some(Enc::H264) => match v {
            "baseline" | "constrained_baseline" | "main" | "66" | "77" => Applied,
            "high" | "100" => Warn,
            _ => Refuse("Retina encodes 8-bit 4:2:0 H.264, Main profile at most"),
        },
        Some(Enc::Vp8 | Enc::Vp9) if v != "0" => Refuse("Retina encodes 8-bit 4:2:0 VP9 (profile 0)"),
        Some(Enc::Aac) if !matches!(v, "aac_low" | "1" | "LC") => Refuse("Retina encodes AAC-LC"),
        _ => Same,
    }),
    row("x264-params", Class::ByValue, 'v', "keyint and the colour tags are applied, scenecut and min-keyint change nothing here; the rest is x264's own", x264_params),
    row("x264opts", Class::ByValue, 'v', "as x264-params", x264_params),
    // x264's knobs, and the same names in other encoders.
    row("tune", Class::ByValue, 'v', "x264's and libvpx's tunings: not applied, with a warning; a name they do not have is refused", |v, e| {
        let known = |n: &str| {
            matches!(n, "film" | "animation" | "grain" | "stillimage" | "psnr" | "ssim" | "fastdecode" | "zerolatency" | "default" | "screen")
        };
        match e {
            Some(Enc::H264 | Enc::Vp8 | Enc::Vp9) if v.split([',', '+']).all(known) => Warn,
            Some(Enc::H264 | Enc::Vp8 | Enc::Vp9) => Refuse("there is no such tuning"),
            _ => Same,
        }
    }),
    row("bf", Class::Warned, 'v', "B-frames; OpenH264 writes none", |v, e| if v == "0" { Same } else { h264_tuning(v, e) }),
    row("refs", Class::Warned, 'v', "reference frames; OpenH264 uses one", h264_tuning),
    row("trellis", Class::Warned, 'v', "x264's quantiser search", h264_tuning),
    row("subq", Class::Warned, 'v', "x264's motion search", h264_tuning),
    row("me_method", Class::Warned, 'v', "x264's motion search", h264_tuning),
    row("partitions", Class::Warned, 'v', "x264's macroblock partitions", h264_tuning),
    row("rc_lookahead", Class::Warned, 'v', "x264's and libvpx's look-ahead under this name", h264_tuning),
    row("aq-mode", Class::ByEncoder, 'v', "adaptive quantisation: applied with VP9", |_, e| match e {
        Some(Enc::Vp9) => Applied,
        Some(Enc::H264) => Warn,
        _ => Same,
    }),
    row("bufsize", Class::ByEncoder, 'v', "the rate control's buffer: applied with VP8 and VP9", |_, e| match e {
        Some(Enc::Vp8 | Enc::Vp9) => Applied,
        Some(Enc::H264) => Warn,
        _ => Same,
    }),
    row("maxrate", Class::Applied, 'v', "the highest rate: applied with -b:v; with -crf OpenH264 has no cap, and the command warns", |_, e| match e {
        Some(Enc::H264 | Enc::Vp8 | Enc::Vp9) => Applied,
        _ => Same,
    }),
    row("minrate", Class::ByEncoder, 'v', "the lowest rate: applied with VP8 and VP9", |_, e| match e {
        Some(Enc::Vp8 | Enc::Vp9) => Applied,
        Some(Enc::H264) => Warn,
        _ => Same,
    }),
    row("qmin", Class::ByEncoder, 'v', "the lowest quantiser", quantizer),
    row("qmax", Class::ByEncoder, 'v', "the highest quantiser", quantizer),
    // libvpx.
    row("deadline", Class::Applied, 'v', "libvpx: applied", vpx),
    row("quality", Class::Applied, 'v', "libvpx's deadline; for WebP the quality: applied", |_, e| match e {
        Some(Enc::Vp8 | Enc::Vp9 | Enc::Webp) => Applied,
        _ => Same,
    }),
    row("cpu-used", Class::Applied, 'v', "libvpx: applied", vpx),
    row("speed", Class::Applied, 'v', "libvpx: applied", vpx),
    row("row-mt", Class::Applied, 'v', "libvpx: applied", vpx),
    row("tile-columns", Class::Applied, 'v', "libvpx: applied", vpx),
    row("lag-in-frames", Class::Applied, 'v', "libvpx: applied", vpx),
    row("auto-alt-ref", Class::Applied, 'v', "libvpx: applied", vpx),
    row("frame-parallel", Class::Applied, 'v', "VP9: applied", vpx),
    row("lossless", Class::Applied, 'v', "VP9 and WebP: applied", |v, e| match e {
        Some(Enc::Vp9 | Enc::Webp) => Applied,
        _ => {
            let _ = v;
            Same
        }
    }),
    row("compression_level", Class::Applied, 'v', "PNG, WebP and Opus: applied; FLAC: the same sound in fewer or more bytes", |_, e| match e {
        Some(Enc::Png | Enc::Webp | Enc::Opus) => Applied,
        _ => Same,
    }),
    // Audio encoders.
    row("cutoff", Class::Warned, 'a', "the encoder's low-pass; the encoders here choose their own", |_, e| match e {
        Some(Enc::Aac | Enc::Opus) => Warn,
        _ => Same,
    }),
    row("application", Class::Applied, 'a', "Opus: applied", |_, e| if e == Some(Enc::Opus) { Applied } else { Same }),
    row("vbr", Class::Applied, 'a', "Opus: applied", |_, e| if e == Some(Enc::Opus) { Applied } else { Same }),
    row("frame_duration", Class::ByValue, 'a', "Opus packets are 20 ms, the default; other lengths are refused", |v, e| {
        if e == Some(Enc::Opus) && v.parse::<f64>() != Ok(20.0) {
            Refuse("Retina writes Opus packets of 20 ms")
        } else {
            Same
        }
    }),
];

fn vpx(_: &str, e: Option<Enc>) -> Verdict {
    match e {
        Some(Enc::Vp8 | Enc::Vp9) => Applied,
        _ => Same,
    }
}

fn quantizer(_: &str, e: Option<Enc>) -> Verdict {
    match e {
        Some(Enc::H264 | Enc::Vp8 | Enc::Vp9) => Applied,
        Some(Enc::Jpeg) => Warn,
        _ => Same,
    }
}

/// Options without a value that are accepted and need a word: name, what happens.
pub const FLAG_NOTES: &[(&str, Verdict, &str)] = &[
    ("nostdin", Same, "Retina never reads the keyboard"),
    ("stdin", Same, "Retina never reads the keyboard"),
    ("accurate_seek", Same, "the default"),
    ("noaccurate_seek", Warn, "Retina always seeks to the exact frame"),
    ("re", Same, "reads at the speed of the source; the file is the same"),
    ("ignore_unknown", Same, "Retina maps audio and video streams only"),
    ("copy_unknown", Same, "Retina maps audio and video streams only"),
    ("xerror", Same, "a file that cannot be decoded fails anyway; a damaged stretch does not stop the command (docs/REFERENCE.md)"),
    ("autorotate", Same, "the default"),
    ("noautorotate", Refuse("pictures are always turned upright"), "pictures are always turned upright"),
    ("autoscale", Same, "the default"),
    ("noautoscale", Same, "an input keeps one size in Retina"),
];

pub fn find(name: &str) -> Option<&'static Row> {
    TABLE.iter().find(|r| r.name == name)
}

/// The encoders of one output.
#[derive(Clone, Copy, Debug, Default)]
pub struct Encoders {
    pub video: Option<Enc>,
    pub audio: Option<Enc>,
}

/// Check the options of one output: an error names the first that cannot be honoured; the text
/// lists those that have no effect, for one warning line.
pub fn check(opts: &[(String, String, String)], enc: Encoders) -> Result<Option<String>> {
    let mut without: Vec<String> = vec![];
    for (name, spec, value) in opts {
        let Some(r) = find(name) else { bail!("internal: -{name} has no row in options::TABLE") };
        let colon = if spec.is_empty() { "" } else { ":" };
        let spell = format!("-{name}{colon}{spec} {value}");
        // The encoder the option reaches: by its specifier, else by what it is about.
        let audio = spec.starts_with('a') || (spec.is_empty() && r.kind == 'a');
        // An option both kinds of encoder read (-profile, -compression_level) without specifier.
        let encs = match (spec.is_empty(), r.name) {
            (true, "compression_level") => vec![enc.video, enc.audio],
            _ => vec![if audio { enc.audio } else { enc.video }],
        };
        for e in encs {
            if e == Some(Enc::Copy) && r.kind != 'f' && !matches!(r.name, "tag") {
                continue; // a copied stream has no encoder (FFmpeg leaves it alone too)
            }
            match (r.check)(value, e) {
                Same | Applied => {}
                Warn => without.push(spell.clone()),
                Refuse(why) => return Err(unsupported(format!("{spell}: {why}"))),
            }
        }
    }
    without.dedup();
    Ok((!without.is_empty()).then(|| without.join(", ")))
}

/// The options before `-i`: those that change how the file is read must be refused or applied.
pub fn check_input(name: &str, value: &str) -> Result<()> {
    let r = find(name).ok_or_else(|| anyhow!("internal: -{name} has no row in options::TABLE"))?;
    let refuse = |why: &str| Err(unsupported(format!("-{name} {value} before -i: {why}")));
    match name {
        "colorspace" | "color_range" | "color_primaries" | "color_trc" => {
            refuse("the colour tags of an input are read from the file (use -vf scale=in_color_matrix=...:in_range=...)")
        }
        "fflags" | "flags" | "flags2" | "err_detect" | "seek_timestamp" => match (r.check)(value, None) {
            Refuse(why) => refuse(why),
            _ => Ok(()),
        },
        // Encoder and muxer settings before -i reach nothing (FFmpeg says so and goes on).
        _ => Ok(()),
    }
}

/// `key=value:key=value` of x264.
pub fn x264_pairs(v: &str) -> Vec<(&str, &str)> {
    v.split(':').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, "1"))).collect()
}

/// The keys of `-x264-params` that Retina applies or that change nothing here.
fn x264_params(v: &str, e: Option<Enc>) -> Verdict {
    if e != Some(Enc::H264) {
        return Same;
    }
    let known = |k: &str, v: &str| match k {
        "keyint" | "colorprim" | "transfer" | "colormatrix" | "fullrange" | "range" => true,
        "min-keyint" | "keyint-min" | "scenecut" | "threads" | "log-level" | "log" | "open-gop" | "sliced-threads" | "annexb" | "repeat-headers" => true,
        "bframes" | "b-pyramid" | "weightb" => matches!(v, "0" | "none"),
        _ => false,
    };
    if x264_pairs(v).into_iter().all(|(k, v)| known(k, v)) {
        Applied
    } else {
        Warn
    }
}

// ------------------------------------------------------------------ values

fn code(v: &str, what: &str, names: &[(&str, u8)]) -> Result<u8> {
    names
        .iter()
        .find(|(n, c)| *n == v || v.parse::<u8>() == Ok(*c))
        .map(|(_, c)| *c)
        .ok_or_else(|| unsupported(format!("-{what} {v} is not supported ({} are)", names.iter().map(|n| n.0).collect::<Vec<_>>().join(", "))))
}

/// The colour a stream is tagged with: ISO/IEC 23091-2 code points and the range. `None`: as the
/// pictures are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorTags {
    pub primaries: Option<u8>,
    pub transfer: Option<u8>,
    pub matrix: Option<u8>,
    pub full: Option<bool>,
}

pub fn primaries(v: &str) -> Result<u8> {
    let names = [
        ("bt709", 1),
        ("bt470m", 4),
        ("bt470bg", 5),
        ("smpte170m", 6),
        ("smpte240m", 7),
        ("film", 8),
        ("bt2020", 9),
        ("smpte428", 10),
        ("smpte431", 11),
        ("smpte432", 12),
    ];
    code(v, "color_primaries", &names)
}

pub fn transfer(v: &str) -> Result<u8> {
    let names = [
        ("bt709", 1),
        ("gamma22", 4),
        ("gamma28", 5),
        ("smpte170m", 6),
        ("smpte240m", 7),
        ("linear", 8),
        ("iec61966-2-1", 13),
        ("bt2020-10", 14),
        ("bt2020-12", 15),
        ("smpte2084", 16),
        ("arib-std-b67", 18),
    ];
    code(v, "color_trc", &names)
}

/// A matrix Retina converts pictures to.
pub fn matrix(v: &str) -> Result<u8> {
    code(if v == "bt2020_ncl" { "bt2020nc" } else { v }, "colorspace", &[("bt709", 1), ("bt470bg", 5), ("smpte170m", 6), ("bt2020nc", 9)])
}

pub fn range(v: &str) -> Result<bool> {
    match v {
        "tv" | "mpeg" | "limited" | "1" => Ok(false),
        "pc" | "jpeg" | "full" | "2" => Ok(true),
        _ => Err(unsupported(format!("-color_range {v} is not supported (tv, pc are)"))),
    }
}

/// `-aspect 16:9`, `1.7777`: the display aspect ratio.
pub fn aspect(v: &str) -> Result<Q> {
    let bad = || anyhow!("Invalid aspect ratio: {v}");
    let q = match v.split_once([':', '/']) {
        Some((a, b)) => {
            let (a, b): (f64, f64) = (a.trim().parse().map_err(|_| bad())?, b.trim().parse().map_err(|_| bad())?);
            if !(a > 0.0 && b > 0.0 && a.is_finite() && b.is_finite()) {
                return Err(bad());
            }
            if a.fract() == 0.0 && b.fract() == 0.0 && a < 1e6 && b < 1e6 {
                Q::new(a as i64, b as i64).reduce()
            } else {
                Q::from_f64(a / b, 255)
            }
        }
        None => {
            let x = Expr::constant(v).map_err(|_| bad())?;
            if !(x > 0.0 && x.is_finite()) {
                return Err(bad());
            }
            Q::from_f64(x, 255)
        }
    };
    if q.num <= 0 || q.den <= 0 {
        return Err(bad());
    }
    Ok(q)
}

/// The sample aspect ratio that gives a `w` x `h` picture the display aspect `dar`.
pub fn sar_for(dar: Q, w: usize, h: usize) -> Q {
    Q::new(dar.num * h as i64, dar.den * w as i64).reduce()
}

/// The level byte of `-level 4.1`, `41`, `4`, `1b`.
pub fn level(v: &str) -> Result<u8> {
    let x = match v {
        "1b" => return Ok(9),
        _ => v.parse::<f64>().map_err(|_| anyhow!("invalid -level {v}"))?,
    };
    let idc = if x < 7.0 { (x * 10.0).round() } else { x };
    if [10., 11., 12., 13., 20., 21., 22., 30., 31., 32., 40., 41., 42., 50., 51., 52., 60., 61., 62.].contains(&idc) {
        Ok(idc as u8)
    } else {
        bail!("invalid -level {v}: H.264 levels are 1 to 6.2")
    }
}

/// `-force_key_frames`: which frames must be key frames.
pub enum KeyForcer {
    /// At the first frame at or after each time (seconds), in order.
    Times(Vec<f64>, usize),
    Expr {
        e: Expr,
        regs: Regs,
        n: u64,
        forced: u64,
        prev: Option<(u64, f64)>,
    },
    /// Where the source's frame is a key frame.
    Source,
}

impl KeyForcer {
    pub fn parse(v: &str) -> Result<KeyForcer> {
        if let Some(e) = v.strip_prefix("expr:") {
            let e = Expr::parse(e).map_err(|e| anyhow!("Invalid force_key_frames expression '{v}': {e}"))?;
            return Ok(KeyForcer::Expr { e, regs: Regs::default(), n: 0, forced: 0, prev: None });
        }
        if matches!(v, "source" | "source_no_drop") {
            return Ok(KeyForcer::Source);
        }
        if v.contains("chapters") {
            return Err(unsupported(format!("-force_key_frames {v}: chapters are not read")));
        }
        let mut t = v.split(',').map(super::args::parse_time).collect::<Result<Vec<f64>>>()?;
        t.sort_by(f64::total_cmp);
        Ok(KeyForcer::Times(t, 0))
    }

    /// Whether the next frame, shown at `t` seconds, is forced; `key`: it is one in the source.
    pub fn next(&mut self, t: f64, key: bool) -> Result<bool> {
        match self {
            KeyForcer::Source => Ok(key),
            KeyForcer::Times(v, i) => {
                let mut hit = false;
                // Frame times are multiples of a clock tick: a hair is allowed for the division.
                while *i < v.len() && t + 1e-6 >= v[*i] {
                    *i += 1;
                    hit = true;
                }
                Ok(hit)
            }
            KeyForcer::Expr { e, regs, n, forced, prev } => {
                let vars = [
                    ("n", *n as f64),
                    ("n_forced", *forced as f64),
                    ("prev_forced_n", prev.map_or(f64::NAN, |p| p.0 as f64)),
                    ("prev_forced_t", prev.map_or(f64::NAN, |p| p.1)),
                    ("t", t),
                ];
                let v = super::filters::eval_with(e, &vars, regs)?;
                let hit = v != 0.0 && !v.is_nan();
                if hit {
                    *forced += 1;
                    *prev = Some((*n, t));
                }
                *n += 1;
                Ok(hit)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(name: &str, spec: &str, v: &str) -> (String, String, String) {
        (name.into(), spec.into(), v.into())
    }
    const MP4: Encoders = Encoders { video: Some(Enc::H264), audio: Some(Enc::Aac) };

    #[test]
    fn every_option_has_one_class_and_a_reason() {
        let mut seen = std::collections::HashSet::new();
        for r in TABLE {
            assert!(seen.insert(r.name), "-{} has two rows", r.name);
            assert!(r.why.len() > 5 && matches!(r.kind, 'v' | 'a' | 'f'), "-{}", r.name);
        }
    }

    /// The class in the table is what `check` does, over a few values of every option.
    #[test]
    fn classes_are_what_check_does() {
        let encoders = [
            None,
            Some(Enc::H264),
            Some(Enc::Vp8),
            Some(Enc::Vp9),
            Some(Enc::Png),
            Some(Enc::Jpeg),
            Some(Enc::Webp),
            Some(Enc::Aac),
            Some(Enc::Opus),
            Some(Enc::Flac),
        ];
        for r in TABLE {
            let seen: Vec<Verdict> = ["0", "1", "5", "film", "+x", "baseline", "high10", "explode", "keyint=10"]
                .iter()
                .flat_map(|v| encoders.iter().map(|e| (r.check)(v, *e)))
                .collect();
            let has = |f: fn(&Verdict) -> bool| seen.iter().any(f);
            let (applied, warned, refused) = (has(|v| *v == Applied), has(|v| *v == Warn), has(|v| matches!(v, Refuse(_))));
            let ok = match r.class {
                Class::Nothing => !applied && !warned && !refused,
                Class::Applied => applied && !warned && !refused,
                Class::Warned => warned && !applied && !refused,
                Class::Refused => seen.iter().all(|v| matches!(v, Refuse(_))),
                Class::ByEncoder => applied && warned && !refused,
                Class::ByValue => refused || (applied && warned),
            };
            assert!(ok, "-{} is {:?} in the table but applied {applied}, warned {warned}, refused {refused}", r.name, r.class);
        }
    }

    /// docs/REFERENCE.md has this table, word for word: `RETINA_REGEN_DOCS=1 cargo test --lib
    /// options` rewrites it.
    #[test]
    fn the_reference_lists_every_option_with_its_class() {
        let cell = |c: Class| match c {
            Class::Nothing => "no effect on the file",
            Class::Applied => "applied",
            Class::Warned => "not applied, with a warning",
            Class::Refused => "exit 69",
            Class::ByEncoder => "applied or warned, by encoder",
            Class::ByValue => "by value",
        };
        let mut t = String::from("| Option | What Retina does | Why |\n|---|---|---|\n");
        for r in TABLE {
            t += &format!("| `-{}` | {} | {} |\n", r.name, cell(r.class), r.why);
        }
        for (n, v, why) in FLAG_NOTES {
            let c = match v {
                Same => Class::Nothing,
                Applied => Class::Applied,
                Warn => Class::Warned,
                Refuse(_) => Class::Refused,
            };
            t += &format!("| `-{n}` | {} | {why} |\n", cell(c));
        }
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/REFERENCE.md");
        let doc = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        let (open, close) = ("<!-- options table: generated by ff/options.rs -->\n", "<!-- end of the options table -->");
        let a = doc.find(open).expect("the table's first mark") + open.len();
        let b = a + doc[a..].find(close).expect("the table's last mark");
        if doc[a..b] != t {
            if std::env::var_os("RETINA_REGEN_DOCS").is_some() {
                std::fs::write(&path, format!("{}{t}{}", &doc[..a], &doc[b..])).unwrap();
            } else {
                panic!("the options table of docs/REFERENCE.md is out of date: RETINA_REGEN_DOCS=1 cargo test --lib options");
            }
        }
    }

    #[test]
    fn args_rs_drops_no_option_without_a_row() {
        // The arms of args.rs that take an option and do nothing with it: `"x" | "y" => {}`.
        let src = include_str!("args.rs").split("#[cfg(test)]").next().unwrap();
        let allowed: &[&str] = &["default", "none", "sequence", "sn", "dn", "c", "codec", "vcodec", "acodec", "reinit_filter", "Some(_)"];
        let mut arms = 0;
        for l in src.lines().map(str::trim) {
            let Some((pat, body)) = l.split_once("=>") else { continue };
            if !body.trim_start().starts_with("{}") {
                continue;
            }
            for name in pat.split('|').map(|p| p.trim().trim_matches('"')) {
                arms += 1;
                let row = find(name).is_some() || FLAG_NOTES.iter().any(|f| f.0 == name) || allowed.contains(&name) || name == "_";
                assert!(row, "args.rs ignores {name:?} and options.rs does not say why: {l}");
            }
        }
        assert!(arms > 0);
    }

    #[test]
    fn verdicts() {
        assert_eq!(check(&[o("probesize", "", "5M"), o("g", "", "1")][..1], MP4).unwrap(), None);
        // Tuning of x264: one line that lists them all.
        let w = check(&[o("tune", "", "film"), o("refs", "v", "3"), o("bf", "", "0")], MP4).unwrap();
        assert_eq!(w.as_deref(), Some("-tune film, -refs:v 3"));
        // The same options reach no encoder in a VP9 or a copied file.
        let vp9 = Encoders { video: Some(Enc::Vp9), audio: None };
        assert_eq!(check(&[o("refs", "", "3")], vp9).unwrap(), None);
        assert_eq!(check(&[o("tune", "", "film")], Encoders { video: Some(Enc::Copy), audio: None }).unwrap(), None);
        for bad in [
            o("flags", "", "+ildct"),
            o("frag_duration", "", "1000"),
            o("disposition", "v:0", "attached_pic"),
            o("profile", "v", "high10"),
            o("map_chapters", "", "0"),
        ] {
            let e = check(std::slice::from_ref(&bad), MP4).unwrap_err();
            assert!(e.downcast_ref::<crate::ff::args::Unsupported>().is_some() && e.to_string().contains(&bad.0), "{e}");
        }
        assert_eq!(check(&[o("flags", "", "+global_header-cgop")], MP4).unwrap(), None);
        assert_eq!(check(&[o("x264-params", "", "keyint=48:min-keyint=48:scenecut=0")], MP4).unwrap(), None);
        assert!(check(&[o("x264-params", "", "keyint=48:aq-strength=0.8")], MP4).unwrap().is_some());
    }

    #[test]
    fn values() {
        assert_eq!(aspect("16:9").unwrap(), Q::new(16, 9));
        assert_eq!(aspect("1.5").unwrap(), Q::new(3, 2));
        assert_eq!(sar_for(Q::new(4, 3), 320, 180), Q::new(3, 4));
        for bad in ["0", "16:0", "x", "-1", "inf"] {
            assert!(aspect(bad).is_err(), "{bad}");
        }
        assert_eq!((level("4.0").unwrap(), level("41").unwrap(), level("4").unwrap()), (40, 41, 40));
        assert!(level("9").is_err() && level("4.7").is_err());
        assert_eq!((matrix("bt709").unwrap(), matrix("6").unwrap()), (1, 6));
        assert!(matrix("ycgco").is_err());
    }

    #[test]
    fn forced_key_frames() {
        let run = |v: &str| -> Vec<usize> {
            let mut k = KeyForcer::parse(v).unwrap();
            (0..50).filter(|&i| k.next(i as f64 / 25.0, i % 20 == 0).unwrap()).collect()
        };
        assert_eq!(run("expr:gte(t,n_forced*0.5)"), [0, 13, 25, 38]);
        assert_eq!(run("0.5,1.2"), [13, 30]);
        assert_eq!(run("00:00:00.7"), [18]);
        assert_eq!(run("source"), [0, 20, 40]);
        assert_eq!(run("expr:not(mod(n,10))"), [0, 10, 20, 30, 40]);
        assert!(KeyForcer::parse("chapters-0.1").is_err() && KeyForcer::parse("expr:gte(").is_err());
    }
}
