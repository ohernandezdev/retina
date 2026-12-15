//! FFmpeg command lines: `[global] {[input options] -i in} {[output options] out}`.
//!
//! Options before an `-i` belong to that input, options before an output name to that output,
//! global ones anywhere. Stream specifiers follow a colon (`-c:v`, `-frames:v`, `-b:a`,
//! `-metadata:s:v:0`). Options this build knows but cannot honour are refused with
//! [`Unsupported`] (exit 69), so an agent learns at once instead of getting a different file.

use super::filter::Q;
use super::options;
use anyhow::{anyhow, bail, Result};

/// An option or shape Retina recognises but does not implement. Exit code 69.
#[derive(Debug)]
pub struct Unsupported(pub String);

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for Unsupported {}

pub fn unsupported(msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Unsupported(msg.into()))
}

#[derive(Clone, Debug, Default)]
pub struct Global {
    /// -y (Some(true)) / -n (Some(false)).
    pub overwrite: Option<bool>,
    pub hide_banner: bool,
    pub level: i32,
    pub stats: bool,
    pub progress: Option<String>,
    pub json: Option<String>,
    /// Filter scripts are read at parse time, before the media inputs are opened.
    pub scripts: Vec<String>,
    pub benchmark: bool,
    pub filter_complex: Vec<String>,
    pub threads: Option<usize>,
    /// Flags that were accepted and do nothing here, for the warning.
    pub without_effect: Vec<String>,
    /// Options after the last output file: FFmpeg warns and goes on.
    pub trailing: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Input {
    pub path: String,
    pub format: Option<String>,
    /// The video decoder forced with -c:v before -i.
    pub vdecoder: Option<String>,
    /// -protocol_whitelist / -format_whitelist (checked when the input opens).
    pub protocol_whitelist: Option<String>,
    pub format_whitelist: Option<String>,
    pub ss: Option<f64>,
    pub sseof: Option<f64>,
    pub t: Option<f64>,
    pub to: Option<f64>,
    pub framerate: Option<Q>,
    pub r: Option<Q>,
    pub loop_image: bool,
    pub stream_loop: i64,
    pub skip_nokey: bool,
    pub safe: Option<bool>,
    /// `-start_at_zero`: with `-copyts`, the timestamps count from the start of the file.
    pub start_at_zero: bool,
    pub start_number: Option<i64>,
    /// -an/-vn given before -i: streams of that kind are not read.
    pub an: bool,
    pub vn: bool,
    pub sn: bool,
    pub dn: bool,
    /// -s / -video_size and -pix_fmt for rawvideo input.
    pub size: Option<(usize, usize)>,
    pub pix_fmt: Option<String>,
    /// -pattern_type glob.
    pub glob: bool,
    /// `-hwaccel`, `-hwaccel_device`, `-hwaccel_output_format` (see [`crate::media::hwdec`]).
    pub hwaccel: Option<String>,
    pub hwaccel_device: Option<String>,
    pub hwaccel_output_format: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Output {
    pub path: String,
    pub format: Option<String>,
    pub maps: Vec<String>,
    /// (stream specifier, codec name): "" for -c, "v", "a", "s", "v:0", ...
    pub codecs: Vec<(String, String)>,
    pub an: bool,
    pub vn: bool,
    pub sn: bool,
    pub dn: bool,
    pub frames_v: Option<u64>,
    pub frames_a: Option<u64>,
    pub ss: Option<f64>,
    pub t: Option<f64>,
    pub to: Option<f64>,
    pub r: Option<Q>,
    pub ac: Option<usize>,
    pub ar: Option<u32>,
    /// -sample_fmt (audio).
    pub sample_fmt: Option<String>,
    pub bv: Option<u64>,
    pub ba: Option<u64>,
    pub crf: Option<f64>,
    pub qp: Option<u32>,
    pub preset: Option<String>,
    pub pix_fmt: Option<String>,
    /// -s: the picture's size after the filters.
    pub size: Option<(usize, usize)>,
    pub movflags: Option<String>,
    pub shortest: bool,
    pub fs: Option<u64>,
    pub metadata: Vec<(String, String)>,
    /// `-metadata:s[:spec] key=value`: (stream specifier, key, value).
    pub stream_metadata: Vec<(String, String, String)>,
    pub vf: Option<String>,
    pub af: Option<String>,
    pub update: bool,
    pub fps_mode: Option<String>,
    pub qv: Option<f64>,
    /// `-q:a`: no encoder here reads it.
    pub qa: Option<String>,
    pub gop: Option<u32>,
    pub aspect: Option<String>,
    pub loop_out: Option<i64>,
    pub start_number: Option<i64>,
    pub sws_flags: Option<String>,
    /// The options of [`super::options::TABLE`] given for this output: (name, stream specifier,
    /// value). The encoders and muxers read theirs; the others are checked by
    /// [`super::options::check`].
    pub enc: Vec<(String, String, String)>,
    /// Every option as it was given: (name, stream specifier, value). The fields above read the
    /// specifiers by their first letter until [`Output::for_streams`] resolves them.
    given: Vec<(String, String, String)>,
}

/// The kinds of streams an option is about, for its specifier; none: it is the file's.
fn reach(name: &str) -> &'static str {
    match name {
        "c" | "codec" | "b" | "q" | "qscale" | "global_quality" | "frames" | "filter" | "tag" | "profile" | "compression_level" | "disposition" => "va",
        "crf" | "qp" | "preset" | "pix_fmt" | "g" | "aspect" | "r" | "s" | "fps_mode" | "vsync" | "vf" | "sws_flags" => "v",
        "ac" | "ar" | "sample_fmt" | "af" => "a",
        n => match options::find(n).map(|r| r.kind) {
            Some('v') => "v",
            Some('a') => "a",
            _ => "",
        },
    }
}

impl Output {
    /// The codec of the output's stream of a kind, from -c.
    pub fn codec(&self, m: super::filter::Media) -> Option<&str> {
        let k = if m == super::filter::Media::Video { 'v' } else { 'a' };
        self.codecs.iter().rev().find(|(s, _)| s.is_empty() || s.starts_with(k)).map(|(_, c)| c.as_str())
    }

    pub fn copied(&self, m: super::filter::Media) -> bool {
        self.codec(m) == Some("copy")
    }

    /// This output with its per-stream options resolved against the streams it holds, in their
    /// order: an option whose specifier names none of them is not applied. Returns those too.
    pub fn for_streams(&self, streams: &[crate::media::streams::Stream]) -> Result<(Output, Vec<String>)> {
        let mut o = Output { path: self.path.clone(), given: self.given.clone(), ..Default::default() };
        let mut unused = vec![];
        for (name, spec, v) in &self.given {
            // -metadata:s:a:0: the specifier comes after the `s`.
            let (head, which, kinds) = match (name.as_str(), spec.strip_prefix("s:")) {
                ("metadata", Some(w)) => ("s:", w, "va"),
                _ => ("", spec.as_str(), reach(name)),
            };
            if which.is_empty() || kinds.is_empty() {
                output_opt(&mut o, name, spec, v)?;
                continue;
            }
            let mut hit = vec![];
            for (i, s) in streams.iter().enumerate() {
                if super::select::names(which, streams, i, false)? && !hit.contains(&s.kind) {
                    hit.push(s.kind);
                }
            }
            if hit.is_empty() {
                // No -c:s or -metadata:s:s without subtitles is worth a word.
                if !which.starts_with(['s', 'd', 't']) {
                    unused.push(format!("-{name}:{spec} {v}"));
                }
                continue;
            }
            for k in hit.into_iter().filter(|k| kinds.contains(*k)) {
                output_opt(&mut o, name, &format!("{head}{k}"), v)?;
            }
        }
        Ok((o, unused))
    }

    /// The last value of an encoder option for a stream kind ("v" or "a"), FFmpeg's precedence.
    pub fn enc_opt(&self, name: &str, kind: &str) -> Option<&str> {
        self.enc.iter().rev().find(|(n, sp, _)| n == name && (sp.is_empty() || sp.starts_with(kind))).map(|(_, _, v)| v.as_str())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Job {
    pub global: Global,
    pub inputs: Vec<Input>,
    pub outputs: Vec<Output>,
    /// -copyts anywhere (FFmpeg treats it as global).
    pub copyts: bool,
}

/// `-ss` / `-t` / `-to` values: seconds, `[-][HH:]MM:SS[.m...]` or with an `s`/`ms`/`us` suffix.
pub fn parse_time(s: &str) -> Result<f64> {
    let t = s.trim();
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t),
    };
    let v = if t.contains(':') {
        let parts: Vec<&str> = t.split(':').collect();
        if parts.len() > 3 {
            bail!("invalid duration '{s}'");
        }
        let mut v = 0.0;
        for p in &parts {
            v = v * 60.0 + p.parse::<f64>().map_err(|_| anyhow!("invalid duration '{s}'"))?;
        }
        v
    } else if let Some(x) = t.strip_suffix("ms") {
        x.parse::<f64>()? / 1e3
    } else if let Some(x) = t.strip_suffix("us") {
        x.parse::<f64>()? / 1e6
    } else if let Some(x) = t.strip_suffix('s') {
        x.parse::<f64>()?
    } else {
        t.parse::<f64>().map_err(|_| anyhow!("invalid duration '{s}'"))?
    };
    if !v.is_finite() {
        bail!("invalid duration '{s}'");
    }
    Ok(if neg { -v } else { v })
}

/// A frame rate: `30`, `29.97`, `30000/1001`, `ntsc`, `pal`, `film`.
/// `-threads`: a count (0 = automatic) or `auto`; FFmpeg rejects anything else ("two",
/// "4x": Invalid argument; "-1": out of range) instead of silently going automatic.
pub fn parse_threads(v: &str) -> Result<Option<usize>> {
    if v.trim() == "auto" {
        return Ok(None);
    }
    let x = super::expr::Expr::constant(v.trim()).map_err(|_| anyhow!("Invalid value '{v}' for option 'threads': a number of threads or auto"))?;
    if !(0.0..=i32::MAX as f64).contains(&x) {
        bail!("Invalid value '{v}' for option 'threads': Numerical result out of range");
    }
    Ok(Some(x as usize))
}

pub fn parse_rate(s: &str) -> Result<Q> {
    let q = match s {
        "ntsc" => Q::new(30000, 1001),
        "pal" => Q::new(25, 1),
        "film" => Q::new(24, 1),
        "ntsc-film" => Q::new(24000, 1001),
        _ => {
            if let Some((a, b)) = s.split_once(['/', ':']) {
                let (a, b): (f64, f64) = (a.trim().parse()?, b.trim().parse()?);
                if a.fract() == 0.0 && b.fract() == 0.0 {
                    Q::new(a as i64, b as i64).reduce()
                } else {
                    Q::from_f64(a / b, 1_000_000)
                }
            } else {
                let v = super::expr::Expr::constant(s).map_err(|_| anyhow!("invalid frame rate '{s}'"))?;
                Q::from_f64(v, 1_000_000)
            }
        }
    };
    if q.num <= 0 || q.den <= 0 {
        bail!("invalid frame rate '{s}'");
    }
    // FFmpeg's rates hold numerator and denominator up to 1001000: a larger rate saturates
    // there (measured: -r 1e9 writes 1001000 fps). Unbounded, fps=1e308 asked for
    // 9.2e18 frames per second and exhausted memory.
    if q.f() > MAX_RATE as f64 {
        return Ok(Q::new(MAX_RATE, 1));
    }
    Ok(q)
}

/// The largest frame rate (see [`parse_rate`]).
pub const MAX_RATE: i64 = 1_001_000;

/// Bit rates: `192k`, `2M`, `128000`.
pub fn parse_bitrate(s: &str) -> Result<u64> {
    let v = super::expr::Expr::constant(s).map_err(|_| anyhow!("invalid bit rate '{s}'"))?;
    if !(v >= 0.0) {
        bail!("invalid bit rate '{s}'");
    }
    Ok(v as u64)
}

/// A sample rate (`-ar 44100`, `44.1k`): a whole number that FFmpeg's signed 32-bit option
/// holds. 0 is "not set" (the source's rate), as in FFmpeg. Never narrowed silently:
/// 4295015296 became 48000 before.
pub fn parse_sample_rate(s: &str) -> Result<Option<u32>> {
    let v = super::expr::Expr::constant(s).map_err(|_| anyhow!("Expected number for ar but found: {s}"))?;
    if !(0.0..=i32::MAX as f64).contains(&v) {
        bail!("The value for ar was {s} which is not a sample rate (0 - {})", i32::MAX);
    }
    if v.fract() != 0.0 {
        bail!("Expected a whole number for ar but found {s}");
    }
    Ok(Some(v as u32).filter(|&r| r > 0))
}

/// `-v`: a name or a number, after FFmpeg's flags (`repeat+error`, `level+warning`).
pub fn level_of(s: &str) -> Result<i32> {
    // Only flags: the level stays the default.
    let base = s.split('+').rfind(|p| !p.is_empty() && !matches!(*p, "repeat" | "level" | "time" | "datetime")).unwrap_or("info");
    Ok(match base {
        "quiet" => -8,
        "panic" => 0,
        "fatal" => 8,
        "error" => 16,
        "warning" => 24,
        "info" => 32,
        "verbose" => 40,
        "debug" => 48,
        "trace" => 56,
        n => n.parse().map_err(|_| anyhow!("invalid log level '{s}'"))?,
    })
}

/// Options that take no value.
const FLAGS: &[&str] = &[
    "y",
    "n",
    "hide_banner",
    "nostats",
    "stats",
    "an",
    "vn",
    "sn",
    "dn",
    "shortest",
    "copyts",
    "start_at_zero",
    "nostdin",
    "stdin",
    "accurate_seek",
    "noaccurate_seek",
    "re",
    "benchmark",
    "benchmark_all",
    "ignore_unknown",
    "copy_unknown",
    "dump",
    "hex",
    "xerror",
    "autorotate",
    "noautorotate",
    "autoscale",
    "noautoscale",
    "debug_ts",
    "report",
];

/// File options taking a value, besides the encoder and muxer option table.
/// Their input/output scope is known only at the next -i or output name.
#[rustfmt::skip]
const FILE_VALUES: &[&str] = &[
    "f", "ss", "sseof", "t", "to", "framerate", "r", "loop", "stream_loop", "skip_frame", "safe",
    "display_rotation", "start_number", "c", "codec", "vcodec", "acodec", "pattern_type", "s", "video_size",
    "pix_fmt", "pixel_format", "hwaccel", "hwaccel_device", "hwaccel_output_format", "reinit_filter",
    "protocol_whitelist", "format_whitelist", "map", "scodec", "frames", "vframes", "aframes", "ac",
    "sample_fmt", "ar", "b", "ab", "crf", "qp", "preset", "movflags", "fs", "metadata", "vf", "af",
    "filter", "update", "fps_mode", "vsync", "q", "qscale", "global_quality", "g", "aspect", "sws_flags",
];

fn spec_of(name: &str) -> (&str, &str) {
    match name.split_once(':') {
        Some((a, b)) => (a, b),
        None => (name, ""),
    }
}

/// `file:NAME` is FFmpeg's other spelling of NAME.
pub fn file_name(s: &str) -> String {
    s.strip_prefix("file:").unwrap_or(s).to_string()
}

/// Parse an ffmpeg argv (without the program name). As in FFmpeg, file options apply to the
/// next file: the next `-i` (an input) or the next bare name (an output).
pub fn parse(argv: &[String]) -> Result<Job> {
    let mut start_at_zero = false;
    let mut job = Job { global: Global { level: 32, stats: true, ..Default::default() }, ..Default::default() };
    // (name, stream specifier, value) waiting for their file.
    let mut pending: Vec<(String, String, String)> = vec![];
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        i += 1;
        if !a.starts_with('-') || a == "-" {
            let mut o = Output { path: file_name(a), ..Default::default() };
            for (n, sp, v) in pending.drain(..) {
                output_opt(&mut o, &n, &sp, &v)?;
                o.given.push((n, sp, v));
            }
            job.outputs.push(o);
            continue;
        }
        let full = &a[1..];
        let (name, spec) = spec_of(full);
        if FLAGS.contains(&name) {
            match name {
                "y" | "n" => {
                    let overwrite = name == "y";
                    if job.global.overwrite.is_some_and(|prev| prev != overwrite) {
                        bail!("both -y and -n supplied: choose one overwrite policy");
                    }
                    job.global.overwrite = Some(overwrite);
                }
                "hide_banner" => job.global.hide_banner = true,
                "nostats" => job.global.stats = false,
                "stats" => job.global.stats = true,
                "benchmark" | "benchmark_all" => job.global.benchmark = true,
                "copyts" => job.copyts = true,
                "start_at_zero" => start_at_zero = true,
                "an" | "vn" | "sn" | "dn" | "shortest" => pending.push((name.to_string(), String::new(), String::new())),
                "report" | "debug_ts" | "dump" | "hex" => return Err(unsupported(format!("-{name} is not supported"))),
                n => match options::FLAG_NOTES.iter().find(|f| f.0 == n).map(|f| &f.1) {
                    Some(options::Verdict::Refuse(why)) => return Err(unsupported(format!("-{n}: {why}"))),
                    Some(options::Verdict::Warn) => job.global.without_effect.push(format!("-{n}")),
                    Some(_) => {}
                    None => bail!("internal: the flag -{n} has no entry in options::FLAG_NOTES"),
                },
            }
            continue;
        }
        // A switch of unknown arity must never consume the next filename.
        let mut value = || -> Result<String> {
            let val = argv.get(i).ok_or_else(|| anyhow!("Option {name} needs a value"))?;
            i += 1;
            Ok(val.clone())
        };
        match name {
            "i" => {
                let mut inp = Input { path: file_name(&value()?), ..Default::default() };
                for (n, sp, v) in pending.drain(..) {
                    input_opt(&mut inp, &n, &sp, &v)?;
                }
                job.inputs.push(inp);
            }
            "v" | "loglevel" => job.global.level = level_of(&value()?)?,
            "progress" => job.global.progress = Some(file_name(&value()?)),
            "retina_json" => job.global.json = Some(file_name(&value()?)),
            "filter_complex" | "lavfi" => job.global.filter_complex.push(value()?),
            "filter_complex_script" | "filter_script" => {
                let val = value()?;
                let text = crate::media::read_text(std::path::Path::new(&val), 16 << 20).map_err(|e| anyhow!("cannot read {val}: {e}"))?;
                job.global.scripts.push(val);
                if name == "filter_complex_script" {
                    job.global.filter_complex.push(text);
                } else {
                    pending.push(("filter".into(), spec.into(), text));
                }
            }
            "filter_threads" | "filter_complex_threads" => {
                value()?;
            }
            "threads" => {
                job.global.threads = parse_threads(&value()?)?;
                crate::media::decode::set_threads(job.global.threads.unwrap_or(0));
            }
            n if FILE_VALUES.contains(&n) || options::find(n).is_some() => pending.push((name.to_string(), spec.to_string(), value()?)),
            _ => return Err(unsupported(format!("unsupported option -{full} (not implemented by retina)"))),
        }
    }
    job.global.trailing = pending.iter().map(|(n, sp, v)| format!("-{n}{}{sp} {v}", if sp.is_empty() { "" } else { ":" }).trim_end().to_string()).collect();
    // A -filter_complex made only of sources (color=..., anullsrc) needs no input file.
    if job.inputs.is_empty() && job.global.filter_complex.is_empty() {
        bail!("no input: give one with -i (as in ffmpeg)");
    }
    // No output: `run` prints what the inputs are and then says so, as FFmpeg does.
    job.inputs.iter_mut().for_each(|i| i.start_at_zero = start_at_zero);
    Ok(job)
}

fn input_opt(inp: &mut Input, name: &str, spec: &str, v: &str) -> Result<()> {
    match name {
        "f" => inp.format = Some(v.to_string()),
        "ss" => inp.ss = Some(parse_time(v)?),
        "sseof" => inp.sseof = Some(parse_time(v)?),
        "t" => inp.t = Some(parse_time(v)?),
        "to" => inp.to = Some(parse_time(v)?),
        "framerate" => inp.framerate = Some(parse_rate(v)?),
        "r" => inp.r = Some(parse_rate(v)?),
        "loop" => inp.loop_image = v != "0",
        "stream_loop" => inp.stream_loop = v.parse().map_err(|_| anyhow!("invalid -stream_loop {v}"))?,
        "skip_frame" => match v {
            "nokey" => inp.skip_nokey = true,
            "default" | "none" => {}
            _ => return Err(unsupported(format!("-skip_frame {v} is not supported (nokey is)"))),
        },
        "safe" => inp.safe = Some(v != "0"),
        "display_rotation" => {
            return Err(unsupported("-display_rotation is not supported: the file's own rotation is applied; turn the picture with -vf transpose or rotate"))
        }
        "start_number" => inp.start_number = Some(v.parse()?),
        "an" => inp.an = true,
        "vn" => inp.vn = true,
        "sn" => inp.sn = true,
        "dn" => inp.dn = true,
        // Decoder choice: Retina has one per codec; a forced one is kept to answer what it
        // implies (libvpx: the VP8/VP9 alpha plane).
        "c" | "codec" | "vcodec" if spec.is_empty() || spec.starts_with('v') || name == "vcodec" => inp.vdecoder = Some(v.to_string()),
        "c" | "codec" | "vcodec" | "acodec" => {}
        "pattern_type" => match v {
            "glob" | "glob_sequence" => inp.glob = true,
            "sequence" | "none" => {}
            _ => return Err(unsupported(format!("-pattern_type {v} is not supported (sequence, glob are)"))),
        },
        "s" | "video_size" => inp.size = Some(super::filters::video::size(v)?),
        "pix_fmt" | "pixel_format" => inp.pix_fmt = Some(v.to_string()),
        "hwaccel" => {
            // Checked here, as FFmpeg does: an unknown method is an error.
            crate::media::hwdec::Request::parse(Some(v), None)?;
            inp.hwaccel = Some(v.to_string());
        }
        "hwaccel_device" => inp.hwaccel_device = Some(v.to_string()),
        // Re-creating the filters when the input's size changes mid-stream: Retina's inputs
        // keep one size, so both values read the same.
        "reinit_filter" => {}
        "protocol_whitelist" => inp.protocol_whitelist = Some(v.to_string()),
        "format_whitelist" => inp.format_whitelist = Some(v.to_string()),
        // Frames always come back to system memory as planar YUV; the GPU filters of FFmpeg's
        // hardware pipelines (scale_cuda, scale_vaapi, hwdownload, hwupload) are accepted.
        "hwaccel_output_format" => inp.hwaccel_output_format = Some(v.to_string()),
        n if options::find(n).is_some() => options::check_input(n, v)?,
        _ => return Err(unsupported(format!("unsupported input option -{name}{}{spec} {v}", if spec.is_empty() { "" } else { ":" }))),
    }
    Ok(())
}

fn output_opt(o: &mut Output, name: &str, spec: &str, v: &str) -> Result<()> {
    match name {
        "f" => o.format = Some(v.to_string()),
        "an" => o.an = true,
        "vn" => o.vn = true,
        "sn" => o.sn = true,
        "dn" => o.dn = true,
        "shortest" => o.shortest = true,
        "ss" => o.ss = Some(parse_time(v)?),
        "t" => o.t = Some(parse_time(v)?),
        "to" => o.to = Some(parse_time(v)?),
        "r" => o.r = Some(parse_rate(v)?),
        "map" => o.maps.push(v.to_string()),
        "c" | "codec" | "acodec" | "vcodec" | "scodec" => {
            let s = match name {
                "acodec" => "a",
                "vcodec" => "v",
                "scodec" => "s",
                _ => spec,
            };
            o.codecs.push((s.to_string(), v.to_string()));
        }
        "frames" | "vframes" | "aframes" => {
            let n: u64 = v.parse().map_err(|_| anyhow!("invalid frame count {v}"))?;
            if name == "aframes" || spec.starts_with('a') {
                o.frames_a = Some(n);
            } else if name == "frames" && spec.is_empty() {
                // `-frames N` limits every stream.
                o.frames_v = Some(n);
                o.frames_a = Some(n);
            } else {
                o.frames_v = Some(n);
            }
        }
        "ac" => {
            // 0: not set, the source's channels (as FFmpeg).
            let n: usize = v.parse().map_err(|_| anyhow!("Expected a whole number for ac but found: {v}"))?;
            o.ac = Some(n).filter(|&n| n > 0);
        }
        "sample_fmt" => {
            if super::filter::SampleFmt::parse(v).is_none() {
                bail!("Invalid sample format '{v}'");
            }
            o.sample_fmt = Some(v.to_string())
        }
        // -s: scaled after the filters.
        "s" => {
            let (w, h) = super::filters::video::size(v)?;
            if w == 0 || h == 0 {
                bail!("Invalid frame size: {v}.");
            }
            o.size = Some((w, h))
        }
        "ar" => o.ar = parse_sample_rate(v)?,
        "b" | "ab" => {
            let b = parse_bitrate(v)?;
            if name == "ab" || spec.starts_with('a') {
                o.ba = Some(b);
            } else {
                o.bv = Some(b);
            }
        }
        "crf" => {
            // The encoders' option range starts at -1 (libx264, libvpx; FFmpeg: "Error setting
            // option crf to value -1000.").
            let c: f64 = v.parse().map_err(|_| anyhow!("invalid -crf {v}"))?;
            // The option is a float, before conversion to the encoder's QP.
            if !(-1.0..=f32::MAX as f64).contains(&c) {
                bail!("Error setting option crf to value {v}.");
            }
            o.crf = Some(c)
        }
        "qp" => o.qp = Some(v.parse().map_err(|_| anyhow!("invalid -qp {v}"))?),
        "preset" => o.preset = Some(v.to_string()),
        "pix_fmt" => o.pix_fmt = Some(v.to_string()),
        "movflags" => {
            // Every MP4 here has its index first (+faststart) and no fragments.
            for f in v.split(['+', '-']).filter(|f| !f.is_empty()) {
                if !matches!(
                    f,
                    "faststart"
                        | "use_metadata_tags"
                        | "disable_chpl"
                        | "default_base_moof"
                        | "negative_cts_offsets"
                        | "write_colr"
                        | "prefer_icc"
                        | "skip_trailer"
                ) {
                    return Err(unsupported(format!(
                        "-movflags {v}: {f} is not supported (Retina writes plain MP4 files with the index first, as with +faststart; not fragmented ones)"
                    )));
                }
            }
            o.movflags = Some(v.to_string())
        }
        "fs" => o.fs = Some(parse_bitrate(v)?),
        "metadata" => {
            let Some((k, x)) = v.split_once('=') else { bail!("No '=' character in metadata string {v}") };
            match spec.strip_prefix('s').filter(|r| r.is_empty() || r.starts_with(':')) {
                // -metadata:s:a:0 language=spa: one stream's tags.
                Some(which) => o.stream_metadata.push((which.trim_start_matches(':').to_string(), k.to_string(), x.to_string())),
                None if matches!(spec, "" | "g") => o.metadata.push((k.to_string(), x.to_string())),
                None => {
                    return Err(unsupported(format!("-metadata:{spec} is not supported (the file's and the streams' tags are: -metadata, -metadata:s:a:0)")))
                }
            }
        }
        "vf" => o.vf = Some(v.to_string()),
        "af" => o.af = Some(v.to_string()),
        "filter" if spec.starts_with('a') => o.af = Some(v.to_string()),
        "filter" => o.vf = Some(v.to_string()),
        "update" => {
            o.update = match v.to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => true,
                "0" | "false" | "no" | "off" => false,
                _ => bail!("invalid boolean for -update: {v}"),
            };
        }
        "fps_mode" | "vsync" => {
            if !matches!(v, "auto" | "-1" | "passthrough" | "0" | "cfr" | "1" | "vfr" | "2" | "drop") {
                bail!("Invalid value '{v}' for -{name} (auto, passthrough, cfr, vfr)");
            }
            o.fps_mode = Some(v.to_string())
        }
        "q" | "qscale" if spec.starts_with('a') => o.qa = Some(v.to_string()),
        "q" | "qscale" | "global_quality" => o.qv = Some(v.parse().map_err(|_| anyhow!("invalid -q {v}"))?),
        "g" => o.gop = Some(v.parse().map_err(|_| anyhow!("invalid -g {v}"))?),
        "aspect" => o.aspect = Some(v.to_string()),
        "loop" => o.loop_out = Some(v.parse().map_err(|_| anyhow!("invalid -loop {v}"))?),
        "start_number" => o.start_number = Some(v.parse()?),
        "sws_flags" => o.sws_flags = Some(v.to_string()),
        n if options::find(n).is_some() => o.enc.push((n.to_string(), spec.to_string(), v.to_string())),
        "skip_frame" | "framerate" | "stream_loop" | "sseof" | "safe" | "display_rotation" | "hwaccel" | "hwaccel_device" | "hwaccel_output_format" => {
            return Err(unsupported(format!("-{name} is an input option: put it before -i")))
        }
        _ => return Err(unsupported(format!("unsupported option -{name}{}{spec} (not implemented by retina)", if spec.is_empty() { "" } else { ":" }))),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(s: &str) -> Job {
        parse(&shlex(s)).unwrap()
    }
    fn shlex(s: &str) -> Vec<String> {
        // Enough for the tests: split on spaces, keep "..." groups.
        let mut out = vec![];
        let mut cur = String::new();
        let mut q = false;
        for c in s.chars() {
            match c {
                '"' => q = !q,
                ' ' if !q => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out
    }
    /// An option that is parsed and never read is dropped in silence (-display_rotation and
    /// -start_at_zero were): every field is read by the code that runs the job, or says why not.
    #[test]
    fn every_parsed_option_is_read() {
        const NOT_READ: [(&str, &str); 3] = [
            ("benchmark", "FFmpeg prints its times; the files are the same"),
            ("hwaccel_output_format", "where the pictures are kept while they are decoded"),
            ("threads", "read through Output::given, and set for the process"),
        ];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ff");
        let mut code = String::new();
        let mut dirs = vec![src.clone()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let path = e.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path != src.join("args.rs") {
                    code += &std::fs::read_to_string(path).unwrap();
                }
            }
        }
        let own = std::fs::read_to_string(src.join("args.rs")).unwrap();
        let fields: Vec<&str> =
            own.lines().filter_map(|l| l.strip_prefix("    pub ")).filter(|l| !l.starts_with("fn ")).filter_map(|l| l.split_once(':')).map(|x| x.0).collect();
        assert!(fields.len() > 60, "{fields:?}");
        let word = |f: &str| code.match_indices(&format!(".{f}")).any(|(i, m)| !code[i + m.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_'));
        let unread: Vec<_> = fields.iter().filter(|f| !word(f) && !NOT_READ.iter().any(|n| n.0 == **f)).collect();
        assert!(unread.is_empty(), "parsed and never read: {unread:?}");
        assert!(NOT_READ.iter().all(|n| !word(n.0)), "a field in NOT_READ is read now");
    }
    #[test]
    fn input_and_output_seek() {
        let j = p("-hide_banner -v error -ss 4 -i video.webm -t 1 -c:v libx264 -crf 16 -y answer.mp4");
        assert_eq!(j.inputs[0].ss, Some(4.0));
        assert_eq!(j.inputs[0].t, None);
        assert_eq!(j.outputs[0].t, Some(1.0));
        assert_eq!(j.outputs[0].ss, None);
        assert_eq!(j.outputs[0].codecs, vec![("v".to_string(), "libx264".to_string())]);
        assert_eq!(j.global.level, 16);
        let j = p("-an -ss 12 -t 8 -i video.webm -vf fps=2 -frames:v 1 -update 1 w.png");
        assert_eq!((j.inputs[0].ss, j.inputs[0].t), (Some(12.0), Some(8.0)));
        assert_eq!(j.outputs[0].frames_v, Some(1));
        assert!(j.outputs[0].update);
        assert!(j.inputs[0].an);
    }
    #[test]
    fn null_output_and_times() {
        let j = p("-hide_banner -an -i video.webm -vf scale=480:-2,scdet=threshold=10 -f null -");
        assert_eq!(j.outputs[0].format.as_deref(), Some("null"));
        assert_eq!(j.outputs[0].path, "-");
        assert_eq!(parse_time("01:02:03.5").unwrap(), 3723.5);
        assert_eq!(parse_rate("30000/1001").unwrap(), Q::new(30000, 1001));
        assert_eq!(parse_rate("0.25").unwrap(), Q::new(1, 4));
        for big in ["1e9", "1e308", "2000000/1", "9223372036854775807"] {
            assert_eq!(parse_rate(big).unwrap(), Q::new(MAX_RATE, 1), "{big}");
        }
        assert_eq!(parse_rate("1001000").unwrap(), Q::new(1_001_000, 1));
        for (v, t) in [("0", Some(0)), ("auto", None), ("4", Some(4)), (" 4", Some(4)), ("1.5", Some(1)), ("99999", Some(99999))] {
            assert_eq!(parse_threads(v).unwrap(), t, "{v}");
        }
        for bad in ["two", "4x", "-1", "", "nan"] {
            assert!(parse_threads(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_bitrate("192k").unwrap(), 192000);
    }
    #[test]
    fn unknown_option_is_unsupported() {
        let e = parse(&shlex("-i a.mp4 -frobnicate 3 out.mp4")).unwrap_err();
        assert!(e.downcast_ref::<Unsupported>().is_some());
    }
}
