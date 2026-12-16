//! `retina probe`: the ffprobe subset agents use. Sections `format`, `streams`, `packets` and
//! `frames`; `-show_entries`, `-select_streams`, `-count_frames`/`-count_packets`,
//! `-read_intervals`; writers `default`, `json`, `csv`, `compact`, `flat`, with FFmpeg's field
//! names, order and number formats.
//!
//! Everything comes from the container index: `-count_frames` counts the pictures the decoder
//! would show without decoding them, and `-show_frames` describes them from their packets
//! (key frame, times, size).

// Sections are built field by field, in ffprobe's order.
#![allow(clippy::vec_init_then_push)]

use super::args::unsupported;
use super::filter::Q;
use crate::media::mp4::{Kind, Mp4, Track};
use crate::media::streams::Stream;
use anyhow::{anyhow, bail, Result};

#[derive(Clone, Debug)]
enum V {
    I(i64),
    S(String),
    /// A number ffprobe prints as a string in JSON ("duration": "8.424000").
    N(String),
    /// Asked for but unknown: "N/A" in text writers, left out of JSON.
    Na,
    /// An optional field ffprobe has no value for (a channel layout of unspecified order):
    /// "unknown" in text writers, left out of JSON.
    Unknown,
}

/// ffprobe's field order per section (fields are printed in this order whatever the order of
/// -show_entries).
const STREAM_ORDER: &[&str] = &[
    "index",
    "codec_name",
    "codec_long_name",
    "profile",
    "codec_type",
    "codec_tag_string",
    "codec_tag",
    "sample_fmt",
    "sample_rate",
    "channels",
    "channel_layout",
    "bits_per_sample",
    "initial_padding",
    "width",
    "height",
    "coded_width",
    "coded_height",
    "closed_captions",
    "film_grain",
    "has_b_frames",
    "sample_aspect_ratio",
    "display_aspect_ratio",
    "pix_fmt",
    "level",
    "color_range",
    "color_space",
    "color_transfer",
    "color_primaries",
    "chroma_location",
    "field_order",
    "refs",
    "id",
    "r_frame_rate",
    "avg_frame_rate",
    "time_base",
    "start_pts",
    "start_time",
    "duration_ts",
    "duration",
    "bit_rate",
    "max_bit_rate",
    "bits_per_raw_sample",
    "nb_frames",
    "nb_read_frames",
    "nb_read_packets",
    "extradata_size",
];
const FORMAT_ORDER: &[&str] = &[
    "filename",
    "nb_streams",
    "nb_programs",
    "nb_stream_groups",
    "format_name",
    "format_long_name",
    "start_time",
    "duration",
    "size",
    "bit_rate",
    "probe_score",
];
const PACKET_ORDER: &[&str] = &["codec_type", "stream_index", "pts", "pts_time", "dts", "dts_time", "duration", "duration_time", "size", "pos", "flags"];
const FRAME_ORDER: &[&str] = &[
    "media_type",
    "stream_index",
    "key_frame",
    "pts",
    "pts_time",
    "pkt_dts",
    "pkt_dts_time",
    "best_effort_timestamp",
    "best_effort_timestamp_time",
    "duration",
    "duration_time",
    "pkt_pos",
    "pkt_size",
    "width",
    "height",
    "pix_fmt",
    "sample_aspect_ratio",
    "pict_type",
    "sample_fmt",
    "nb_samples",
    "channels",
    "channel_layout",
];

const VIDEO_ONLY: &[&str] = &[
    "width",
    "height",
    "coded_width",
    "coded_height",
    "closed_captions",
    "film_grain",
    "has_b_frames",
    "sample_aspect_ratio",
    "display_aspect_ratio",
    "pix_fmt",
    "level",
    "color_range",
    "color_space",
    "color_transfer",
    "color_primaries",
    "chroma_location",
    "field_order",
    "refs",
];
const AUDIO_ONLY: &[&str] = &["sample_fmt", "sample_rate", "channels", "channel_layout", "bits_per_sample", "initial_padding"];

fn order_of(name: &str) -> &'static [&'static str] {
    match name {
        "stream" => STREAM_ORDER,
        "format" => FORMAT_ORDER,
        "packet" => PACKET_ORDER,
        _ => FRAME_ORDER,
    }
}

type Fields = Vec<(String, V)>;

struct Section {
    /// "stream", "format", "packet", "frame".
    name: &'static str,
    /// The stream's kind (streams only).
    kind: Option<Kind>,
    /// A rotated stream: ffprobe's text writers end its line with an empty side-data item.
    side_data: bool,
    fields: Fields,
    tags: Vec<(String, String)>,
    disposition: Vec<(String, i64)>,
}

impl Section {
    /// What a stream specifier looks at.
    fn as_stream(&self) -> Stream {
        let field = |n: &str| self.fields.iter().find(|f| f.0 == n).map(|f| plain(&f.1)).unwrap_or_default();
        let tag = |n: &str| self.tags.iter().find(|t| t.0 == n).map(|t| t.1.clone());
        let kind = match field("codec_type").as_str() {
            "video" => 'v',
            "audio" => 'a',
            "subtitle" => 's',
            "attachment" => 't',
            _ => 'd',
        };
        let cover = self.disposition.iter().any(|d| d.0 == "attached_pic" && d.1 == 1);
        Stream { kind, cover, language: tag("language"), title: tag("title"), ..Default::default() }
    }
}

#[derive(Default)]
struct Opts {
    show_format: bool,
    show_streams: bool,
    show_packets: bool,
    show_frames: bool,
    entries: Vec<(String, Option<Vec<String>>)>,
    select: Option<String>,
    count_frames: bool,
    count_packets: bool,
    intervals: Option<String>,
    writer: String,
    wopts: Vec<(String, String)>,
    input: Option<String>,
    level: i32,
    protocol_whitelist: Option<String>,
    format_whitelist: Option<String>,
    skip_nokey: bool,
    /// Sections asked for that Retina does not read.
    not_read: Vec<String>,
}

fn parse_args(argv: &[String]) -> Result<Opts> {
    let mut o = Opts { writer: "default".into(), level: 32, ..Default::default() };
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        i += 1;
        let mut val = || -> Result<String> {
            let v = argv.get(i).cloned().ok_or_else(|| anyhow!("Missing argument for option '{a}'"))?;
            i += 1;
            Ok(v)
        };
        match a {
            "-v" | "-loglevel" => {
                o.level = super::args::level_of(&val()?)?;
            }
            // What they show is shown anyway or is not about the file.
            "-hide_banner" | "-show_error" | "-show_private_data" | "-private" | "-bitexact" => {}
            "-show_programs" | "-show_chapters" | "-show_stream_groups" => o.not_read.push(a.to_string()),
            "-pretty" | "-unit" | "-prefix" | "-byte_binary_prefix" => {
                return Err(unsupported(format!("ffprobe option {a} is not supported (values are printed as plain numbers)")))
            }
            "-sexagesimal" => return Err(unsupported("ffprobe option -sexagesimal is not supported (times are printed in seconds)")),
            "-show_format" => o.show_format = true,
            "-show_streams" => o.show_streams = true,
            "-show_packets" => o.show_packets = true,
            "-show_frames" => o.show_frames = true,
            "-count_frames" => o.count_frames = true,
            "-count_packets" => o.count_packets = true,
            "-show_entries" => {
                for part in val()?.split(':') {
                    let (sec, ents) = match part.split_once('=') {
                        Some((s, e)) => (s.to_string(), Some(e.split(',').map(String::from).collect())),
                        None => (part.to_string(), None),
                    };
                    o.entries.push((sec, ents));
                }
            }
            "-select_streams" => o.select = Some(val()?),
            "-read_intervals" => o.intervals = Some(val()?),
            "-of" | "-print_format" | "-output_format" => {
                let v = val()?;
                let (w, rest) = v.split_once('=').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or((v.clone(), String::new()));
                o.writer = w;
                for kv in rest.split(':').filter(|s| !s.is_empty()) {
                    let (k, x) = kv.split_once('=').unwrap_or((kv, "1"));
                    o.wopts.push((k.to_string(), x.to_string()));
                }
            }
            "-i" => o.input = Some(val()?),
            "-protocol_whitelist" => o.protocol_whitelist = Some(val()?),
            "-format_whitelist" => o.format_whitelist = Some(val()?),
            // The decoder skips frames: `nokey` leaves only key frames (what tools use to list
            // a video's key frame times); `default`/`none` change nothing.
            "-skip_frame" => match val()?.as_str() {
                "nokey" => o.skip_nokey = true,
                "default" | "none" => {}
                v => return Err(unsupported(format!("ffprobe -skip_frame {v} is not supported (nokey is)"))),
            },
            // End of options: the next argument is the input, even one starting with '-'.
            "--" => {
                o.input = Some(val()?);
            }
            "-threads" | "-probesize" | "-analyzeduration" | "-f" => {
                let _ = val()?;
            }
            "-show_data" | "-show_data_hash" | "-show_log" | "-show_pixel_formats" | "-find_stream_info" => {
                return Err(unsupported(format!("ffprobe option {a} is not supported")))
            }
            _ if a.starts_with('-') && a != "-" => return Err(unsupported(format!("ffprobe option {a} is not supported"))),
            _ => o.input = Some(a.to_string()),
        }
    }
    if o.input.is_none() {
        bail!("You have to specify one input file.");
    }
    if !matches!(o.writer.as_str(), "default" | "json" | "csv" | "compact" | "flat") {
        return Err(unsupported(format!("ffprobe writer '{}' is not supported (default, json, csv, compact, flat are)", o.writer)));
    }
    Ok(o)
}

fn t6(x: f64) -> V {
    V::N(format!("{x:.6}"))
}

fn rate_str(q: Q) -> String {
    format!("{}/{}", q.num, q.den)
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 {
        a.abs()
    } else {
        gcd(b, a % b)
    }
}

/// ffprobe's r_frame_rate: the most common frame duration, as a rate snapped to the usual ones.
fn frame_rate_of(t: &Track, mkv: bool, pts_s: &[f64]) -> Q {
    let fps = if mkv {
        let n = pts_s.len();
        if n > 1 {
            (n - 1) as f64 / (pts_s[n - 1] - pts_s[0]).max(1e-9)
        } else {
            25.0
        }
    } else {
        let mut counts: std::collections::HashMap<u32, usize> = Default::default();
        for s in &t.samples {
            *counts.entry(s.duration).or_default() += 1;
        }
        let d = counts.iter().max_by_key(|(d, c)| (**c, **d)).map(|(d, _)| *d).unwrap_or(1).max(1);
        return Q::new(t.timescale as i64, d as i64).reduce();
    };
    let cands = [(24000, 1001), (30000, 1001), (60000, 1001), (24, 1), (25, 1), (30, 1), (50, 1), (60, 1), (48, 1), (120, 1), (15, 1), (12, 1)];
    if let Some((n, d)) = cands.iter().copied().min_by(|a, b| {
        let e = |c: &(i64, i64)| (fps / (c.0 as f64 / c.1 as f64) - 1.0).abs();
        e(a).total_cmp(&e(b))
    }) {
        if (fps / (n as f64 / d as f64) - 1.0).abs() < 2e-4 {
            return Q::new(n, d);
        }
    }
    Q::from_f64(fps, 1001)
}

struct StreamFacts {
    /// The track's own number in the file.
    id: u64,
    section: Section,
    media: Kind,
    tb: Q,
    /// (pts, dts, duration, size, pos, key) in `tb`, decode order.
    packets: Vec<(i64, i64, i64, u32, u64, bool)>,
    frames: usize,
}

/// Where a video or audio track starts on FFmpeg's timeline (ffprobe's stream start_time), in
/// seconds: the edit list's delay (MP4), else the first packet's time; a Matroska Opus track
/// starts its pre-skip before its first block (FFmpeg subtracts CodecDelay), to the millisecond.
pub(crate) fn track_start_s(m: &Mp4, t: &Track) -> f64 {
    let mkv = m.container != "mp4";
    let e = t.entry();
    let ts = t.timescale.max(1) as f64;
    let tb = if mkv { Q::new(1, 1000) } else { Q::new(1, t.timescale.max(1) as i64) };
    let shift_media: i64 = if mkv { 0 } else { t.edits.iter().find(|x| x.media_time >= 0).map(|x| x.media_time).unwrap_or(0) };
    let delay_s: f64 =
        if mkv { 0.0 } else { t.edits.iter().take_while(|x| x.media_time < 0).map(|x| x.duration as f64 / m.movie_timescale.max(1) as f64).sum() };
    let preskip_s = if mkv && e.codec == "opus" { e.config.get(2..4).map(|b| u16::from_be_bytes([b[0], b[1]]) as f64 / 48000.0).unwrap_or(0.0) } else { 0.0 };
    let edited = !mkv && t.edits.iter().any(|x| x.media_time >= 0);
    let start_pts = if edited {
        (delay_s / tb.f()).round() as i64
    } else {
        t.samples.iter().map(|s| (((s.cts - shift_media) as f64 / ts + delay_s - preskip_s) / tb.f() - 1e-6).round() as i64).min().unwrap_or(0)
    };
    start_pts as f64 * tb.f()
}

/// The file's start_time as FFmpeg has it (AVFormatContext.start_time): the earliest start of
/// its video and audio tracks. `-ss`, `-to` and the timestamps FFmpeg hands the filters are
/// relative to it (unless -copyts).
pub(crate) fn file_start_s(m: &Mp4) -> Option<f64> {
    let s = m
        .tracks
        .iter()
        .filter(|t| !t.samples.is_empty() && matches!(t.kind, Kind::Video | Kind::Audio))
        .map(|t| track_start_s(m, t))
        .fold(f64::INFINITY, f64::min);
    s.is_finite().then_some(s)
}

fn facts(m: &Mp4, path: &str) -> Result<(Vec<StreamFacts>, Section)> {
    let mkv = m.container != "mp4";
    let mut out = vec![];
    let mut starts = vec![];
    let mut ends: Vec<f64> = vec![];
    let mut idx = 0i64;
    let video = crate::media::decode::Video::open(std::path::Path::new(path)).ok();
    for t in m.tracks.iter() {
        if t.samples.is_empty() || !matches!(t.kind, Kind::Video | Kind::Audio) {
            continue;
        }
        let e = t.entry();
        let ts = t.timescale.max(1) as f64;
        let tb = if mkv { Q::new(1, 1000) } else { Q::new(1, t.timescale.max(1) as i64) };
        // Edit list shift (MP4): presentation starts at the first edit's media time.
        let shift_media: i64 = if mkv { 0 } else { t.edits.iter().find(|x| x.media_time >= 0).map(|x| x.media_time).unwrap_or(0) };
        let delay_s: f64 =
            if mkv { 0.0 } else { t.edits.iter().take_while(|x| x.media_time < 0).map(|x| x.duration as f64 / m.movie_timescale.max(1) as f64).sum() };
        // Retina's Matroska reader moves Opus by its pre-skip; ffprobe shows the block times
        // (to the millisecond Retina keeps).
        let preskip_s =
            if mkv && e.codec == "opus" { e.config.get(2..4).map(|b| u16::from_be_bytes([b[0], b[1]]) as f64 / 48000.0).unwrap_or(0.0) } else { 0.0 };
        let conv = |v: i64| -> i64 { (((v - shift_media) as f64 / ts + delay_s - preskip_s) / tb.f() - 1e-6).round() as i64 };
        let mut packets: Vec<(i64, i64, i64, u32, u64, bool)> =
            t.samples.iter().map(|s| (conv(s.cts), conv(s.dts), ((s.duration as f64 / ts) / tb.f()).round() as i64, s.size, s.offset, s.sync)).collect();
        if mkv {
            // Matroska blocks carry presentation times; FFmpeg shows dts = pts for them.
            for p in packets.iter_mut() {
                p.1 = p.0;
            }
        }
        // MP4 with an edit list: the stream starts where its presentation starts (priming
        // packets before it have negative times) and lasts min(media, edit) duration.
        let edited = !mkv && t.edits.iter().any(|x| x.media_time >= 0);
        let start_pts = if edited { (delay_s / tb.f()).round() as i64 } else { packets.iter().map(|p| p.0).min().unwrap_or(0) };
        let start_s = start_pts as f64 * tb.f();
        debug_assert!((start_s - track_start_s(m, t)).abs() < 1e-9);
        starts.push(start_s);
        let media_s = t.samples.iter().map(|s| s.duration as i64).sum::<i64>() as f64 / ts;
        let edit_s: f64 = t.edits.iter().filter(|x| x.media_time >= 0).map(|x| x.duration as f64 / m.movie_timescale.max(1) as f64).sum();
        let stream_dur = if edited { media_s.min(edit_s) } else { media_s };
        let end_pts = packets.iter().map(|p| p.0 + p.2).max().unwrap_or(0);
        ends.push(if mkv { end_pts as f64 * tb.f() } else { start_s + stream_dur });
        let mut f: Fields = vec![];
        let mut put = |k: &str, v: V| f.push((k.to_string(), v));
        put("index", V::I(idx));
        let codec = e.codec.clone();
        put("codec_name", V::S(codec.clone()));
        put("codec_long_name", V::S(long_name(&codec).to_string()));
        let frames = match t.kind {
            Kind::Video => {
                let v = video.as_ref().filter(|v| v.track().id == t.id);
                // VP8's profile is a bare number in ffprobe.
                let prof = v
                    .map(|v| if codec == "vp8" { v.info.profile.trim_start_matches("Profile ").to_string() } else { v.info.profile.clone() })
                    .filter(|p| !p.is_empty());
                if let Some(p) = &prof {
                    put("profile", V::S(p.clone()));
                }
                put("codec_type", V::S("video".into()));
                let (tag_s, tag) = tag_of(e, mkv);
                put("codec_tag_string", V::S(tag_s));
                put("codec_tag", V::S(tag));
                let (w, h) = v.map(|v| (v.info.width as i64, v.info.height as i64)).unwrap_or((e.width as i64, e.height as i64));
                put("width", V::I(w));
                put("height", V::I(h));
                put("coded_width", V::I(w));
                put("coded_height", V::I(h));
                let (sn, sd) = e.pixel_aspect();
                put("sample_aspect_ratio", V::S(format!("{sn}:{sd}")));
                let (dn, dd) = (w * sn as i64, h * sd as i64);
                let g = gcd(dn, dd).max(1);
                put("display_aspect_ratio", V::S(format!("{}:{}", dn / g, dd / g)));
                if let Some(v) = v {
                    put("pix_fmt", V::S(v.info.pix_fmt()));
                    put("color_range", V::S(if v.info.full_range { "pc" } else { "tv" }.into()));
                    if v.info.matrix == 1 {
                        put("color_space", V::S("bt709".into()));
                    }
                }
                put("refs", V::I(1));
                let pts_s: Vec<f64> = v.map(|v| v.pts.clone()).unwrap_or_default();
                let r = frame_rate_of(t, mkv, &pts_s);
                put("r_frame_rate", V::S(rate_str(r)));
                let n = v.map(|v| v.frames()).unwrap_or(t.samples.len());
                let span = end_pts as f64 * tb.f() - start_s;
                let avg = if mkv { r } else { Q::from_f64(n as f64 / span.max(1e-9), 1_000_000).reduce() };
                let avg = if !mkv && t.edits.is_empty() {
                    Q::new(n as i64 * t.timescale as i64, t.samples.iter().map(|s| s.duration as i64).sum::<i64>().max(1)).reduce()
                } else {
                    avg
                };
                put("avg_frame_rate", V::S(rate_str(avg)));
                n
            }
            _ => {
                if codec == "aac" {
                    let ot = e.config.first().map(|b| b >> 3).unwrap_or(2);
                    put(
                        "profile",
                        V::S(
                            match ot {
                                1 => "Main",
                                2 => "LC",
                                5 => "HE-AAC",
                                29 => "HE-AACv2",
                                23 => "LD",
                                39 => "ELD",
                                _ => "LC",
                            }
                            .into(),
                        ),
                    );
                }
                put("codec_type", V::S("audio".into()));
                let (tag_s, tag) = tag_of(e, mkv);
                put("codec_tag_string", V::S(tag_s));
                put("codec_tag", V::S(tag));
                put("sample_fmt", V::S(if codec == "pcm_s16le" { "s16".into() } else { "fltp".into() }));
                let rate = if codec == "opus" { 48000 } else { e.sample_rate };
                put("sample_rate", V::N(rate.to_string()));
                put("channels", V::I(e.channels as i64));
                put("channel_layout", V::S(super::run::layout(e.channels as usize)));
                put("bits_per_sample", V::I(if codec == "pcm_s16le" { 16 } else { 0 }));
                put("r_frame_rate", V::S("0/0".into()));
                put("avg_frame_rate", V::S("0/0".into()));
                t.samples.len()
            }
        };
        put("time_base", V::S(rate_str(tb)));
        put("start_pts", V::I(start_pts));
        put("start_time", t6(start_s));
        if !mkv {
            let dur_media: i64 = t.samples.iter().map(|s| s.duration as i64).sum();
            let _ = dur_media;
            let dur = stream_dur;
            put("duration_ts", V::I((dur / tb.f()).round() as i64));
            put("duration", t6(dur));
            let bytes: u64 = t.samples.iter().map(|s| s.size as u64).sum();
            put("bit_rate", V::N(((bytes as f64 * 8.0 / (dur_media as f64 / ts).max(1e-9)) as i64).to_string()));
            put("nb_frames", V::N(t.samples.len().to_string()));
        }
        let lang = String::from_utf8_lossy(&t.language).to_string();
        let mut tags = vec![];
        if lang != "und" && !lang.trim_matches(char::from(0)).is_empty() {
            tags.push(("language".to_string(), lang));
        }
        // Matroska AlphaMode 1: FFmpeg's matroska demuxer shows it as the stream tag alpha_mode.
        if e.alpha {
            tags.push(("alpha_mode".to_string(), "1".to_string()));
        }
        out.push(StreamFacts {
            id: t.id as u64,
            section: Section { name: "stream", kind: Some(t.kind), side_data: t.rotation != 0, fields: f, tags, disposition: vec![("default".into(), 1)] },
            media: t.kind,
            tb,
            packets,
            frames,
        });
        idx += 1;
    }
    // Every stream of the file, in its order: those that are not read too.
    let rows = crate::media::streams::list(std::path::Path::new(path));
    if out.iter().all(|s| rows.iter().any(|r| r.id == s.id)) {
        let mut read = std::mem::take(&mut out);
        for (i, r) in rows.iter().enumerate() {
            match read.iter().position(|s| s.id == r.id && r.id != 0) {
                Some(p) => {
                    let mut s = read.remove(p);
                    describe(&mut s.section, i, r);
                    out.push(s);
                }
                None => out.push(unread(i, r)),
            }
        }
    }
    let start = starts.iter().cloned().fold(f64::INFINITY, f64::min);
    let start = if start.is_finite() { start } else { 0.0 };
    // Matroska: the segment's duration; MP4: the longest stream.
    let dur = if mkv && m.movie_duration > 0 && m.movie_timescale > 0 { m.duration_s() } else { ends.iter().cloned().fold(0.0, f64::max) - start };
    let mut f: Fields = vec![];
    f.push(("filename".into(), V::S(super::stage::shown(path).into())));
    f.push(("nb_streams".into(), V::I(out.len() as i64)));
    f.push(("nb_programs".into(), V::I(0)));
    f.push(("nb_stream_groups".into(), V::I(0)));
    let (fname, flong) = if mkv { ("matroska,webm", "Matroska / WebM") } else { ("mov,mp4,m4a,3gp,3g2,mj2", "QuickTime / MOV") };
    f.push(("format_name".into(), V::S(fname.into())));
    f.push(("format_long_name".into(), V::S(flong.into())));
    f.push(("start_time".into(), t6(start)));
    f.push(("duration".into(), t6(dur)));
    f.push(("size".into(), V::N(m.size.to_string())));
    f.push(("bit_rate".into(), V::N(((m.size as f64 * 8.0 / dur.max(1e-9)) as i64).to_string())));
    f.push(("probe_score".into(), V::I(100)));
    let tags = crate::media::tags::all(std::path::Path::new(path));
    Ok((out, Section { name: "format", kind: None, side_data: false, fields: f, tags, disposition: vec![] }))
}

fn tag_of(e: &crate::media::mp4::Entry, mkv: bool) -> (String, String) {
    if mkv {
        return ("[0][0][0][0]".into(), "0x0000".into());
    }
    let f = e.fourcc;
    let s: String = f.iter().map(|&b| if b.is_ascii_graphic() { (b as char).to_string() } else { format!("[{b}]") }).collect();
    (s, format!("0x{:04x}", u32::from_le_bytes(f)))
}

fn long_name(c: &str) -> &'static str {
    match c {
        "h264" => "H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10",
        "hevc" => "H.265 / HEVC (High Efficiency Video Coding)",
        "vp8" => "On2 VP8",
        "vp9" => "Google VP9",
        "av1" => "Alliance for Open Media AV1",
        "ffv1" => "FFmpeg video codec #1",
        "aac" => "AAC (Advanced Audio Coding)",
        "mp3" => "MP3 (MPEG audio layer 3)",
        "opus" => "Opus (Opus Interactive Audio Codec)",
        "vorbis" => "Vorbis",
        "flac" => "FLAC (Free Lossless Audio Codec)",
        "alac" => "ALAC (Apple Lossless Audio Codec)",
        "pcm_s16le" => "PCM signed 16-bit little-endian",
        _ => "unknown",
    }
}

/// `-read_intervals`: (start, end) in seconds and a packet count limit.
fn intervals(s: &str) -> Result<(Option<f64>, Option<f64>, Option<usize>, bool)> {
    let first = s.split(',').next().unwrap_or("");
    let (a, b) = first.split_once('%').unwrap_or((first, ""));
    let parse = |x: &str| super::args::parse_time(x);
    let (mut start, mut rel_start) = (None, false);
    if !a.is_empty() {
        if let Some(r) = a.strip_prefix('+') {
            start = Some(parse(r)?);
            rel_start = true;
        } else {
            start = Some(parse(a)?);
        }
    }
    let (mut end, mut count) = (None, None);
    if !b.is_empty() {
        if let Some(r) = b.strip_prefix("+#") {
            count = Some(r.parse()?);
        } else if let Some(r) = b.strip_prefix('#') {
            count = Some(r.parse()?);
        } else if let Some(r) = b.strip_prefix('+') {
            end = Some(start.unwrap_or(0.0) + parse(r)?);
            if start.is_none() {
                end = Some(-parse(r)?);
            }
        } else {
            end = Some(parse(b)?);
        }
    }
    Ok((start, end, count, rel_start))
}

/// Entry point for `retina probe <ffprobe arguments>`. Returns the exit code.
pub fn main(argv: &[String]) -> i32 {
    if let Some(text) = super::caps::listing("ffprobe", argv) {
        print!("{text}");
        return 0;
    }
    match run(argv) {
        Ok(text) => {
            use std::io::Write;
            let _ = std::io::stdout().write_all(text.as_bytes());
            0
        }
        Err(e) => super::run::fail(e, 32),
    }
}

fn wanted(o: &Opts, sec: &str) -> Option<Option<Vec<String>>> {
    o.entries.iter().find(|(s, _)| s == sec).map(|(_, e)| e.clone())
}

/// `stream_tags=language,title`, `stream_disposition=attached_pic`: only those.
fn narrow(o: &Opts, sec: &mut Section, name: &str) {
    if let Some(Some(list)) = wanted(o, &format!("{name}_tags")) {
        sec.tags.retain(|(k, _)| list.iter().any(|l| l.eq_ignore_ascii_case(k)));
    }
    if let Some(Some(list)) = wanted(o, &format!("{name}_disposition")) {
        sec.disposition.retain(|(k, _)| list.contains(k));
    }
}

/// ffprobe's dispositions, in its order.
const DISPOSITIONS: [&str; 19] = [
    "default",
    "dub",
    "original",
    "comment",
    "lyrics",
    "karaoke",
    "forced",
    "hearing_impaired",
    "visual_impaired",
    "clean_effects",
    "attached_pic",
    "timed_thumbnails",
    "non_diegetic",
    "captions",
    "descriptions",
    "metadata",
    "dependent",
    "still_image",
    "multilayer",
];

/// What the file says of a stream, added to what its track shows: its number, tags and
/// dispositions.
fn describe(sec: &mut Section, index: usize, r: &Stream) {
    for (k, v) in sec.fields.iter_mut() {
        if k == "index" {
            *v = V::I(index as i64);
        }
    }
    let named = [("language", &r.language), ("title", &r.title), ("handler_name", &r.handler)];
    let mut tags: Vec<(String, String)> = named.into_iter().filter_map(|(k, v)| v.clone().map(|v| (k.to_string(), v))).collect();
    tags.extend(r.tags.iter().cloned());
    tags.extend(std::mem::take(&mut sec.tags).into_iter().filter(|t| t.0 != "language"));
    sec.tags = tags;
    let on = |d: &str| i64::from((d == "default" && r.default && !r.cover) || (d == "attached_pic" && r.cover));
    sec.disposition = DISPOSITIONS.iter().map(|d| (d.to_string(), on(d))).collect();
}

/// A stream Retina does not read (a subtitle, a cover, data...): listed by what the file says.
fn unread(index: usize, r: &Stream) -> StreamFacts {
    let kind = match r.kind {
        'v' => "video",
        'a' => "audio",
        's' => "subtitle",
        't' => "attachment",
        _ => "data",
    };
    let codec = if r.codec.is_empty() { "unknown" } else { &r.codec };
    let mut f: Fields = vec![("index".into(), V::I(index as i64)), ("codec_name".into(), V::S(codec.into())), ("codec_type".into(), V::S(kind.into()))];
    for (k, v) in [("width", r.width), ("height", r.height), ("channels", r.channels)] {
        if v > 0 {
            f.push((k.into(), V::I(v as i64)));
        }
    }
    let media = match r.kind {
        'v' => Kind::Video,
        'a' => Kind::Audio,
        _ => Kind::Other,
    };
    let mut section = Section { name: "stream", kind: Some(media), side_data: false, fields: f, tags: vec![], disposition: vec![] };
    describe(&mut section, index, r);
    StreamFacts { section, media, tb: Q::new(1, 1000), packets: vec![], frames: 0, id: r.id }
}

/// The file's summary as FFmpeg and ffprobe print it on stderr (`Input #0, ...`, `Duration:`,
/// one line per stream), from the facts the writers print.
fn banner(n: usize, path: &str, streams: &[&Section], format: &Section) -> String {
    let get =
        |s: &Section, k: &str| s.fields.iter().find(|(n, _)| n == k).map(|(_, v)| plain(v)).filter(|v| !matches!(v.as_str(), "N/A" | "unknown" | "0/0" | ""));
    let num = |v: Option<String>| v.and_then(|v| v.parse::<f64>().ok());
    let rate = |v: Option<String>| v.and_then(|v| v.split_once('/').and_then(|(a, b)| Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?)));
    // FFmpeg's print_fps: up to two decimals; thousands as `k`.
    let fps = |x: f64| {
        let v = (x * 100.0).round() as i64;
        if v % 100 != 0 {
            format!("{x:.2}")
        } else if v % 100_000 != 0 || v == 0 {
            format!("{x:.0}")
        } else {
            format!("{:.0}k", x / 1000.0)
        }
    };
    let mut s = format!("Input #{n}, {}, from '{}':\n", get(format, "format_name").unwrap_or_default(), super::stage::shown(path));
    let tags = crate::media::tags::global(std::path::Path::new(path));
    if !tags.is_empty() {
        s += "  Metadata:\n";
        for (k, v) in &tags {
            s += &format!("    {k:<16}: {}\n", v.replace('\n', "\n                    : "));
        }
    }
    s += &match num(get(format, "duration")) {
        Some(d) => {
            let cs = (d * 100.0).round() as i64;
            format!("  Duration: {:02}:{:02}:{:02}.{:02}", cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100)
        }
        None => "  Duration: N/A".into(),
    };
    if let Some(t) = get(format, "start_time") {
        s += &format!(", start: {t}");
    }
    s += &match num(get(format, "bit_rate")) {
        Some(b) => format!(", bitrate: {} kb/s\n", (b / 1000.0) as i64),
        None => ", bitrate: N/A\n".into(),
    };
    let mkv = get(format, "format_name").is_some_and(|f| f.starts_with("matroska"));
    let mp4 = get(format, "format_name").is_some_and(|f| f.starts_with("mov"));
    for (i, st) in streams.iter().enumerate() {
        let id = if mp4 { format!("[0x{:x}]", i + 1) } else { String::new() };
        let lang = st.tags.iter().find(|t| t.0 == "language").map(|t| t.1.as_str());
        let lang = match lang {
            Some(l) => format!("({l})"),
            None if mp4 => "(und)".into(),
            None => String::new(),
        };
        let video = matches!(st.kind, Some(Kind::Video));
        let codec = get(st, "codec_name").unwrap_or_default();
        let mut word = get(st, "codec_type").unwrap_or_default();
        word.get_mut(..1).map(str::make_ascii_uppercase);
        s += &format!("  Stream #{n}:{i}{id}{lang}: {word}: {codec}");
        // A stream that is not read: its kind, codec and place are what is known.
        if get(st, "time_base").is_none() && get(st, "codec_tag_string").is_none() && codec != "rawvideo" {
            if st.disposition.iter().any(|d| d.0 == "attached_pic" && d.1 == 1) {
                s += " (attached pic)";
            }
            s.push('\n');
            continue;
        }
        if let Some(p) = get(st, "profile") {
            s += &format!(" ({p})");
        }
        if let (Some(t), Some(x)) = (get(st, "codec_tag_string").filter(|_| !mkv), get(st, "codec_tag")) {
            s += &format!(" ({t} / 0x{})", x.trim_start_matches("0x").to_uppercase());
        }
        let mut parts: Vec<String> = vec![];
        if video {
            let mut p = get(st, "pix_fmt").unwrap_or_else(|| "unknown".into());
            let mut inside: Vec<String> = get(st, "color_range").into_iter().collect();
            let c = [get(st, "color_space"), get(st, "color_primaries"), get(st, "color_transfer")].map(|c| c.unwrap_or_else(|| "unknown".into()));
            if c.iter().any(|x| x != "unknown") {
                // Only the matrix is known to Retina: it stands for the three, as when they agree.
                let one = c[1..].iter().all(|x| *x == "unknown" || *x == c[0]);
                inside.push(if one { c[0].clone() } else { c.join("/") });
            }
            if !inside.is_empty() {
                p += &format!("({})", inside.join(", "));
            }
            parts.push(p);
            let size = format!("{}x{}", get(st, "width").unwrap_or_default(), get(st, "height").unwrap_or_default());
            let sar = match (get(st, "sample_aspect_ratio"), get(st, "display_aspect_ratio")) {
                (Some(a), Some(b)) if mkv => format!(", SAR {a} DAR {b}"),
                (Some(a), Some(b)) => format!(" [SAR {a} DAR {b}]"),
                _ => String::new(),
            };
            parts.push(size + &sar);
        } else {
            parts.extend(get(st, "sample_rate").map(|r| format!("{r} Hz")));
            parts.extend(get(st, "channel_layout").or(get(st, "channels").map(|c| format!("{c} channels"))));
            parts.extend(get(st, "sample_fmt"));
        }
        parts.extend(num(get(st, "bit_rate")).map(|b| format!("{} kb/s", (b / 1000.0) as i64)));
        if video {
            parts.extend(rate(get(st, "avg_frame_rate")).filter(|r| r.is_finite()).map(|r| format!("{} fps", fps(r))));
            parts.extend(rate(get(st, "r_frame_rate")).filter(|r| r.is_finite()).map(|r| format!("{} tbr", fps(r))));
            parts.extend(rate(get(st, "time_base")).filter(|r| *r > 0.0).map(|r| format!("{} tbn", fps(1.0 / r))));
        } else if let (Some(a), true) = (get(st, "start_time"), mkv) {
            if num(Some(a.clone())) != Some(0.0) {
                parts.push(format!("start {a}"));
            }
        }
        s += &format!(", {}", parts.join(", "));
        if st.disposition.iter().any(|d| d.0 == "default" && d.1 == 1) {
            s += " (default)";
        }
        s.push('\n');
    }
    s
}

/// [`banner`] of input `n` of an `ffmpeg` command with no output.
pub fn summary(n: usize, path: &str) -> Result<String> {
    let p = std::path::Path::new(path);
    if let Some((stream, format)) = png_facts(path)? {
        return Ok(banner(n, path, &[&stream.section], &format));
    }
    if let Some(info) = crate::media::nut::probe(p)? {
        let (st, f) = nut_sections(path, &info);
        return Ok(banner(n, path, &[&st], &f));
    }
    match Mp4::open(p) {
        Ok(m) => {
            let (streams, format) = facts(&m, path)?;
            Ok(banner(n, path, &streams.iter().map(|s| &s.section).collect::<Vec<_>>(), &format))
        }
        Err(e) if e.downcast_ref::<crate::media::mp4::Unsupported>().is_some_and(|u| !u.known() || crate::media::mp4::is_sound(&u.detected)) => {
            let (st, f, _) = sound_sections(path)?;
            Ok(banner(n, path, &st.iter().collect::<Vec<_>>(), &f))
        }
        Err(e) => Err(e),
    }
}

pub fn run(argv: &[String]) -> Result<String> {
    let o = parse_args(argv)?;
    if !o.not_read.is_empty() && o.level >= 24 {
        eprintln!("[retina] without effect here: {} (Retina reads streams and the format only)", o.not_read.join(", "));
    }
    let mut path = super::args::file_name(o.input.as_deref().unwrap());
    let kept = super::input::spool(&super::args::Input { path: path.clone(), ..Default::default() })?;
    if let Some(s) = &kept {
        path = s.path().to_string_lossy().into_owned();
    }
    if !std::path::Path::new(&path).exists() {
        bail!("{path}: No such file or directory");
    }
    super::caps::check_protocols(o.protocol_whitelist.as_deref(), &path)?;
    if let Some(info) = crate::media::nut::probe(std::path::Path::new(&path))? {
        super::caps::check_format(o.format_whitelist.as_deref(), "nut", &path)?;
        return probe_nut(&o, &path, &info);
    }
    let (streams, format) = if let Some((stream, format)) = png_facts(&path)? {
        super::caps::check_format(o.format_whitelist.as_deref(), "png_pipe", &path)?;
        (vec![stream], format)
    } else {
        let m = match Mp4::open(std::path::Path::new(&path)) {
            Ok(m) => m,
            Err(e) if e.downcast_ref::<crate::media::mp4::Unsupported>().is_some_and(|u| !u.known() || crate::media::mp4::is_sound(&u.detected)) => {
                super::caps::check_format(o.format_whitelist.as_deref(), super::caps::demuxer_of_ext(&path), &path)?;
                return probe_other(&o, &path);
            }
            Err(e) => return Err(e),
        };
        let demuxer = if m.container == "mp4" { "mov,mp4,m4a,3gp,3g2,mj2" } else { "matroska,webm" };
        super::caps::check_format(o.format_whitelist.as_deref(), demuxer, &path)?;
        facts(&m, &path)?
    };
    probe_streams(o, &path, streams, format)
}

fn probe_streams(o: Opts, path: &str, mut streams: Vec<StreamFacts>, format: Section) -> Result<String> {
    if o.level >= 32 {
        eprint!("{}", banner(0, path, &streams.iter().map(|s| &s.section).collect::<Vec<_>>(), &format));
    }
    // Stream selection.
    let rows: Vec<Stream> = streams.iter().map(|s| s.section.as_stream()).collect();
    let keep = (0..rows.len()).map(|i| super::select::names(o.select.as_deref().unwrap_or(""), &rows, i, true)).collect::<Result<Vec<bool>>>()?;
    let ivl = o.intervals.as_deref().map(intervals).transpose()?;
    // nb_read_frames / nb_read_packets.
    for (s, k) in streams.iter_mut().zip(&keep) {
        if !*k {
            continue;
        }
        if o.count_frames {
            s.section.fields.push(("nb_read_frames".into(), V::N(s.frames.to_string())));
        }
        if o.count_packets {
            s.section.fields.push(("nb_read_packets".into(), V::N(s.packets.len().to_string())));
        }
    }
    let show_streams = o.show_streams || wanted(&o, "stream").is_some() || wanted(&o, "stream_tags").is_some() || wanted(&o, "stream_disposition").is_some();
    let show_format = o.show_format || wanted(&o, "format").is_some() || wanted(&o, "format_tags").is_some();
    let show_packets = o.show_packets || wanted(&o, "packet").is_some();
    let show_frames = o.show_frames || wanted(&o, "frame").is_some();
    // Packets and frames, in file order across the selected streams.
    let mut pk: Vec<Section> = vec![];
    let mut fr: Vec<Section> = vec![];
    if show_packets || show_frames {
        let mut all: Vec<(u64, usize, usize)> = vec![];
        for (si, s) in streams.iter().enumerate() {
            if !keep[si] {
                continue;
            }
            for (pi, p) in s.packets.iter().enumerate() {
                all.push((p.4, si, pi));
            }
        }
        all.sort();
        let mut count = 0usize;
        for (_, si, pi) in all {
            let s = &streams[si];
            let (pts, dts, dur, size, pos, key) = s.packets[pi];
            let t = pts as f64 * s.tb.f();
            if let Some((st, en, n, _)) = ivl {
                if st.is_some_and(|x| t < x - 1e-9) {
                    continue;
                }
                // ffprobe stops reading at the first packet (file order) past the end, so a
                // B-frame stream loses the pictures decoded after a later reference.
                if en.is_some_and(|x| x >= 0.0 && t >= x - 1e-9) || en.is_some_and(|x| x < 0.0 && t >= -x - 1e-9) {
                    break;
                }
                if n.is_some_and(|n| count >= n) {
                    break;
                }
            }
            count += 1;
            let ty = if s.media == Kind::Video { "video" } else { "audio" };
            let index = si as i64;
            if show_packets {
                let mut f: Fields = vec![];
                f.push(("codec_type".into(), V::S(ty.into())));
                f.push(("stream_index".into(), V::I(index)));
                f.push(("pts".into(), V::I(pts)));
                f.push(("pts_time".into(), t6(t)));
                f.push(("dts".into(), V::I(dts)));
                f.push(("dts_time".into(), t6(dts as f64 * s.tb.f())));
                f.push(("duration".into(), V::I(dur)));
                f.push(("duration_time".into(), t6(dur as f64 * s.tb.f())));
                f.push(("size".into(), V::N(size.to_string())));
                f.push(("pos".into(), V::N(pos.to_string())));
                f.push(("flags".into(), V::S(format!("{}__", if key { 'K' } else { '_' }))));
                // Priming packets before the presentation start carry FFmpeg's skip-samples side data.
                let side = s.media == Kind::Audio && pts < 0;
                pk.push(Section { name: "packet", kind: None, side_data: side, fields: f, tags: vec![], disposition: vec![] });
            }
            // FFmpeg 8's VP9 decoder ignores -skip_frame (see input::skip_nokey).
            let vp9 = s.section.fields.iter().any(|(k, v)| k == "codec_name" && matches!(v, V::S(c) if c == "vp9"));
            if show_frames && !(o.skip_nokey && s.media == Kind::Video && !key && !vp9) {
                let mut f: Fields = vec![];
                f.push(("media_type".into(), V::S(ty.into())));
                f.push(("stream_index".into(), V::I(index)));
                f.push(("key_frame".into(), V::I(key as i64)));
                f.push(("pts".into(), V::I(pts)));
                f.push(("pts_time".into(), t6(t)));
                f.push(("pkt_dts".into(), V::I(dts)));
                f.push(("pkt_dts_time".into(), t6(dts as f64 * s.tb.f())));
                f.push(("best_effort_timestamp".into(), V::I(pts)));
                f.push(("best_effort_timestamp_time".into(), t6(t)));
                f.push(("duration".into(), V::I(dur)));
                f.push(("duration_time".into(), t6(dur as f64 * s.tb.f())));
                f.push(("pkt_pos".into(), V::N(pos.to_string())));
                f.push(("pkt_size".into(), V::N(size.to_string())));
                for (k, v) in &s.section.fields {
                    if matches!(k.as_str(), "width" | "height" | "pix_fmt" | "sample_aspect_ratio" | "sample_fmt" | "channels" | "channel_layout") {
                        f.push((k.clone(), v.clone()));
                    }
                }
                if s.media == Kind::Video {
                    f.push(("pict_type".into(), V::S(if key { "I" } else { "P" }.into())));
                }
                fr.push(Section { name: "frame", kind: None, side_data: false, fields: f, tags: vec![], disposition: vec![] });
            }
        }
        // Frames come out in presentation order per stream.
        fr.sort_by(|a, b| {
            let g = |s: &Section, k: &str| s.fields.iter().find(|(n, _)| n == k).and_then(|(_, v)| if let V::I(i) = v { Some(*i) } else { None }).unwrap_or(0);
            (g(a, "stream_index"), g(a, "pts")).cmp(&(g(b, "stream_index"), g(b, "pts")))
        });
    }
    // Field filtering.
    let filt = |sec: &mut Section, name: &str, show_all: bool| -> bool {
        narrow(&o, sec, name);
        match wanted(&o, name) {
            Some(Some(list)) => {
                let tags_w = wanted(&o, &format!("{name}_tags"));
                sec.fields.retain(|(k, _)| list.iter().any(|l| l == k));
                // Asked for but not known: N/A, in ffprobe's order.
                let order = order_of(sec.name);
                let audio = sec.fields.iter().any(|(k, v)| k == "codec_type" && matches!(v, V::S(x) if x == "audio")) || sec.kind == Some(Kind::Audio);
                for l in list.iter() {
                    if sec.name == "stream" && ((audio && VIDEO_ONLY.contains(&l.as_str())) || (!audio && AUDIO_ONLY.contains(&l.as_str()))) {
                        continue;
                    }
                    if order.contains(&l.as_str()) && !sec.fields.iter().any(|(k, _)| k == l) {
                        sec.fields.push((l.clone(), V::Na));
                    }
                }
                sec.fields.sort_by_key(|(k, _)| order.iter().position(|x| x == k).unwrap_or(usize::MAX));
                if !list.iter().any(|l| l == "tags") && tags_w.is_none() {
                    sec.tags.clear();
                }
                if !list.iter().any(|l| l == "disposition") && wanted(&o, &format!("{name}_disposition")).is_none() {
                    sec.disposition.clear();
                }
                true
            }
            Some(None) => true,
            None => {
                if show_all {
                    true
                } else {
                    // Only tags or disposition were asked for.
                    let t = wanted(&o, &format!("{name}_tags"));
                    sec.fields.clear();
                    if t.is_none() {
                        sec.tags.clear();
                    }
                    if wanted(&o, &format!("{name}_disposition")).is_none() {
                        sec.disposition.clear();
                    }
                    true
                }
            }
        }
    };
    let mut out_streams = vec![];
    if show_streams {
        for (s, k) in streams.into_iter().zip(&keep) {
            if *k {
                let mut sec = s.section;
                filt(&mut sec, "stream", o.show_streams);
                out_streams.push(sec);
            }
        }
    }
    let mut out_format = None;
    if show_format {
        let mut f = format;
        filt(&mut f, "format", o.show_format);
        out_format = Some(f);
    }
    for p in pk.iter_mut() {
        filt(p, "packet", o.show_packets);
    }
    for f in fr.iter_mut() {
        filt(f, "frame", o.show_frames);
    }
    Ok(write(&o, &pk, &fr, &out_streams, out_format.as_ref(), show_packets, show_frames, show_streams))
}

/// A standalone PNG as a one-packet stream. Check the image data before reporting a frame.
fn png_facts(path: &str) -> Result<Option<(StreamFacts, Section)>> {
    use png::{BitDepth, ColorType};
    use std::io::{BufRead, BufReader};
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut input = BufReader::new(file);
    if !input.fill_buf()?.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok(None);
    }
    let mut reader = png::Decoder::new(input).read_info()?;
    let info = reader.info();
    if info.animation_control.is_some() {
        return Err(unsupported("animated PNG is not supported by probe"));
    }
    let (w, h) = (info.width, info.height);
    super::filter::check_picture_size(w as usize, h as usize)?;
    let wide = info.bit_depth == BitDepth::Sixteen;
    let transparent = info.trns.is_some();
    let pix_fmt = match (info.color_type, wide, transparent) {
        (ColorType::Indexed, _, _) => "pal8",
        (ColorType::Grayscale, true, true) | (ColorType::GrayscaleAlpha, true, _) => "ya16be",
        (ColorType::Grayscale, false, true) | (ColorType::GrayscaleAlpha, false, _) => "ya8",
        (ColorType::Grayscale, true, false) => "gray16be",
        (ColorType::Grayscale, false, false) if info.bit_depth == BitDepth::One => "monob",
        (ColorType::Grayscale, false, false) => "gray",
        (ColorType::Rgb, true, true) | (ColorType::Rgba, true, _) => "rgba64be",
        (ColorType::Rgb, false, true) | (ColorType::Rgba, false, _) => "rgba",
        (ColorType::Rgb, true, false) => "rgb48be",
        (ColorType::Rgb, false, false) => "rgb24",
    };
    let rgb = matches!(info.color_type, ColorType::Rgb | ColorType::Rgba);
    let (sar_x, sar_y) = info.pixel_dims.filter(|p| p.xppu > 0 && p.yppu > 0).map(|p| (p.yppu as i64, p.xppu as i64)).unwrap_or((1, 1));
    let ratio = |x: i64, y: i64| format!("{}:{}", x / gcd(x, y), y / gcd(x, y));
    while reader.next_row()?.is_some() {}
    reader.finish()?;
    let mut st = Section {
        name: "stream",
        kind: Some(Kind::Video),
        side_data: false,
        fields: vec![
            ("index".into(), V::I(0)),
            ("codec_name".into(), V::S("png".into())),
            ("codec_long_name".into(), V::S("PNG (Portable Network Graphics) image".into())),
            ("codec_type".into(), V::S("video".into())),
            ("codec_tag_string".into(), V::S("[0][0][0][0]".into())),
            ("codec_tag".into(), V::S("0x0000".into())),
            ("width".into(), V::I(w as i64)),
            ("height".into(), V::I(h as i64)),
            ("coded_width".into(), V::I(w as i64)),
            ("coded_height".into(), V::I(h as i64)),
            ("has_b_frames".into(), V::I(0)),
            ("sample_aspect_ratio".into(), V::S(ratio(sar_x, sar_y))),
            ("display_aspect_ratio".into(), V::S(ratio(w as i64 * sar_x, h as i64 * sar_y))),
            ("pix_fmt".into(), V::S(pix_fmt.into())),
            ("level".into(), V::I(-99)),
            ("color_range".into(), V::S("pc".into())),
            ("color_space".into(), if rgb { V::S("gbr".into()) } else { V::Unknown }),
            ("refs".into(), V::I(1)),
            ("r_frame_rate".into(), V::S("25/1".into())),
            ("avg_frame_rate".into(), V::S("25/1".into())),
            ("time_base".into(), V::S("1/25".into())),
        ],
        tags: vec![],
        disposition: vec![],
    };
    describe(&mut st, 0, &Stream::default());
    let format = Section {
        name: "format",
        kind: None,
        side_data: false,
        fields: vec![
            ("filename".into(), V::S(super::stage::shown(path).into())),
            ("nb_streams".into(), V::I(1)),
            ("nb_programs".into(), V::I(0)),
            ("nb_stream_groups".into(), V::I(0)),
            ("format_name".into(), V::S("png_pipe".into())),
            ("format_long_name".into(), V::S("piped png sequence".into())),
            ("size".into(), V::N(size.to_string())),
            ("probe_score".into(), V::I(99)),
        ],
        tags: vec![],
        disposition: vec![],
    };
    let packets = vec![(0, 0, 1, u32::try_from(size)?, 0, true)];
    Ok(Some((StreamFacts { section: st, id: 0, media: Kind::Video, tb: Q::new(1, 25), packets, frames: 1 }, format)))
}

/// The channel layout ffprobe gives a WAV stream. Only a WAVE_FORMAT_EXTENSIBLE header names
/// speakers (its channel mask); a plain PCM or float header leaves the order unspecified, which
/// ffprobe prints as an optional "unknown" (not at all in JSON). A mask whose speaker count is
/// not the channel count is unspecified too.
fn wav_layout(path: &str, channels: usize) -> V {
    match wav_channel_mask(std::path::Path::new(path)) {
        Some(m) if m != 0 && m.count_ones() as usize == channels => V::S(mask_layout_name(m)),
        _ => V::Unknown,
    }
}

/// The channel mask of a RIFF/RF64 WAVE file's `fmt ` chunk when its format tag is
/// WAVE_FORMAT_EXTENSIBLE, else `None`.
fn wav_channel_mask(path: &std::path::Path) -> Option<u32> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    if !matches!(&head[0..4], b"RIFF" | b"RF64" | b"BW64") || &head[8..12] != b"WAVE" {
        return None;
    }
    // Walk the chunks up to `fmt ` (it comes before `data`); a bounded walk on damaged files.
    for _ in 0..64 {
        let mut ch = [0u8; 8];
        f.read_exact(&mut ch).ok()?;
        let len = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as u64;
        if &ch[0..4] == b"fmt " {
            let mut fmt = vec![0u8; len.min(64) as usize];
            f.read_exact(&mut fmt).ok()?;
            let tag = u16::from_le_bytes([*fmt.first()?, *fmt.get(1)?]);
            // cbSize at 16 must cover the 22 extension bytes; the mask sits at 20.
            if tag != 0xFFFE || fmt.len() < 40 || u16::from_le_bytes([fmt[16], fmt[17]]) < 22 {
                return None;
            }
            return Some(u32::from_le_bytes([fmt[20], fmt[21], fmt[22], fmt[23]]));
        }
        if &ch[0..4] == b"data" {
            return None;
        }
        // Chunks are padded to an even size.
        f.seek(SeekFrom::Current((len + (len & 1)) as i64)).ok()?;
    }
    None
}

/// FFmpeg's name for a channel mask (WAVE bit order): a standard layout's name, else
/// "N channels (A+B+...)" with each speaker's short name. Names checked against ffprobe 8.
fn mask_layout_name(m: u32) -> String {
    let named = match m {
        0x4 => "mono",
        0x3 => "stereo",
        0x60000000 => "downmix",
        0xb => "2.1",
        0x7 => "3.0",
        0x103 => "3.0(back)",
        0x107 => "4.0",
        0x33 => "quad",
        0x603 => "quad(side)",
        0xf => "3.1",
        0x37 => "5.0",
        0x607 => "5.0(side)",
        0x10f => "4.1",
        0x3f => "5.1",
        0x60f => "5.1(side)",
        0x707 => "6.0",
        0x6c3 => "6.0(front)",
        0x137 => "hexagonal",
        0x70f => "6.1",
        0x13f => "6.1(back)",
        0x6cb => "6.1(front)",
        0x637 => "7.0",
        0x6c7 => "7.0(front)",
        0x63f => "7.1",
        0xff => "7.1(wide)",
        0x6cf => "7.1(wide-side)",
        0x737 => "octagonal",
        _ => "",
    };
    if !named.is_empty() {
        return named.into();
    }
    const SHORT: [&str; 18] = ["FL", "FR", "FC", "LFE", "BL", "BR", "FLC", "FRC", "BC", "SL", "SR", "TC", "TFL", "TFC", "TFR", "TBL", "TBC", "TBR"];
    let names: Vec<String> = (0..32)
        .filter(|b| m & (1u32 << b) != 0)
        .map(|b| match b {
            0..=17 => SHORT[b as usize].to_string(),
            29 => "DL".into(),
            30 => "DR".into(),
            31 => "WL".into(),
            _ => format!("USR{b}"),
        })
        .collect();
    format!("{} channels ({})", names.len(), names.join("+"))
}

/// The stream and format sections of a WAV/MP3/FLAC/OGG file, and its sound.
fn sound_sections(path: &str) -> Result<(Vec<Section>, Section, crate::media::audio::Pcm)> {
    let (pcm, st) = crate::media::audio::decode_file_stream(std::path::Path::new(path))?.ok_or_else(|| anyhow!("{path}: no audio stream"))?;
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let dur = pcm.duration_s();
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let (fname, flong) = match ext.as_str() {
        "wav" => ("wav", "WAV / WAVE (Waveform Audio)"),
        "mp3" => ("mp3", "MP2/3 (MPEG audio layer 2/3)"),
        "flac" => ("flac", "raw FLAC"),
        "ogg" | "oga" | "opus" => ("ogg", "Ogg"),
        _ => ("unknown", "unknown"),
    };
    let codec = if st.codec.is_empty() { "pcm_s16le".to_string() } else { st.codec.clone() };
    let wav_start = if fname == "wav" { V::Na } else { t6(0.0) };
    let f: Fields = vec![
        ("index".into(), V::I(0)),
        ("codec_name".into(), V::S(codec.clone())),
        ("codec_long_name".into(), V::S(long_name(&codec).into())),
        ("codec_type".into(), V::S("audio".into())),
        ("sample_fmt".into(), V::S(if codec == "pcm_s16le" { "s16" } else { "fltp" }.into())),
        ("sample_rate".into(), V::N(pcm.rate.to_string())),
        ("channels".into(), V::I(pcm.channels as i64)),
        ("channel_layout".into(), if fname == "wav" { wav_layout(path, pcm.channels) } else { V::S(super::run::layout(pcm.channels)) }),
        ("r_frame_rate".into(), V::S("0/0".into())),
        ("avg_frame_rate".into(), V::S("0/0".into())),
        ("time_base".into(), V::S(format!("1/{}", pcm.rate))),
        // The WAV demuxer gives no start time ("N/A", left out of JSON); the others start at 0.
        ("start_time".into(), wav_start.clone()),
        ("duration_ts".into(), V::I(pcm.frames() as i64)),
        ("duration".into(), t6(dur)),
    ];
    let mut stream = vec![Section { name: "stream", kind: Some(Kind::Audio), side_data: false, fields: f, tags: vec![], disposition: vec![] }];
    let rows = crate::media::streams::list(std::path::Path::new(path));
    describe(&mut stream[0], 0, rows.first().unwrap_or(&Stream::default()));
    // The cover picture.
    stream.extend(rows.iter().enumerate().skip(1).map(|(i, r)| unread(i, r).section));
    let fmt = Section {
        name: "format",
        kind: None,
        side_data: false,
        fields: vec![
            ("filename".into(), V::S(super::stage::shown(path).into())),
            ("nb_streams".into(), V::I(stream.len() as i64)),
            ("nb_programs".into(), V::I(0)),
            ("nb_stream_groups".into(), V::I(0)),
            ("format_name".into(), V::S(fname.into())),
            ("format_long_name".into(), V::S(flong.into())),
            ("start_time".into(), wav_start),
            ("duration".into(), t6(dur)),
            ("size".into(), V::N(size.to_string())),
            ("bit_rate".into(), V::N(((size as f64 * 8.0 / dur.max(1e-9)) as i64).to_string())),
            ("probe_score".into(), V::I(if fname == "wav" { 99 } else { 51 })),
        ],
        tags: crate::media::tags::all(std::path::Path::new(path)),
        disposition: vec![],
    };
    Ok((stream, fmt, pcm))
}

/// A WAV/MP3/FLAC/OGG file: format and one audio stream.
fn probe_other(o: &Opts, path: &str) -> Result<String> {
    let (mut streams, fmt, pcm) = sound_sections(path)?;
    let wav = fmt.fields.iter().any(|(k, v)| k == "format_name" && plain(v) == "wav");
    if o.level >= 32 {
        eprint!("{}", banner(0, path, &streams.iter().collect::<Vec<_>>(), &fmt));
    }
    if o.count_frames {
        streams[0].fields.push(("nb_read_frames".into(), V::N(pcm.frames().div_ceil(1024).to_string())));
    }
    let rows: Vec<Stream> = streams.iter().map(Section::as_stream).collect();
    let keep = (0..rows.len()).map(|i| super::select::names(o.select.as_deref().unwrap_or(""), &rows, i, true)).collect::<Result<Vec<bool>>>()?;
    // What was asked of a section: its fields, its tags, its dispositions.
    let asked = |sec: &mut Section, all: bool| {
        narrow(o, sec, sec.name);
        match wanted(o, sec.name) {
            Some(Some(list)) => {
                sec.fields.retain(|(k, _)| list.contains(k));
                if !list.iter().any(|l| l == "tags") && wanted(o, &format!("{}_tags", sec.name)).is_none() {
                    sec.tags.clear();
                }
                if !list.iter().any(|l| l == "disposition") && wanted(o, &format!("{}_disposition", sec.name)).is_none() {
                    sec.disposition.clear();
                }
            }
            None if !all => {
                sec.fields.clear();
                if wanted(o, &format!("{}_tags", sec.name)).is_none() {
                    sec.tags.clear();
                }
                if wanted(o, &format!("{}_disposition", sec.name)).is_none() {
                    sec.disposition.clear();
                }
            }
            _ => {}
        }
    };
    let show_streams = o.show_streams || ["stream", "stream_tags", "stream_disposition"].iter().any(|s| wanted(o, s).is_some());
    let show_format = o.show_format || ["format", "format_tags"].iter().any(|s| wanted(o, s).is_some());
    let facts = streams[0].fields.clone();
    let mut fmt_opt = None;
    if show_format {
        let mut f = fmt;
        asked(&mut f, o.show_format);
        fmt_opt = Some(f);
    }
    streams.iter_mut().for_each(|s| asked(s, o.show_streams));
    let mut kept = keep.iter();
    streams.retain(|_| *kept.next().unwrap());
    // Frames of a WAV file as FFmpeg's wav demuxer cuts them: 4096-sample packets from the
    // start, or from the -read_intervals start (it seeks to that sample).
    let show_frames = o.show_frames || wanted(o, "frame").is_some();
    let mut fr: Vec<Section> = vec![];
    if show_frames && wav {
        let rate = pcm.rate.max(1) as f64;
        let total = pcm.frames() as i64;
        let ivl = o.intervals.as_deref().map(intervals).transpose()?;
        let mut at = ivl.and_then(|(st, _, _, _)| st).map(|t| (t * rate).round().max(0.0) as i64).unwrap_or(0);
        let mut count = 0usize;
        let (fields_src, ch) = (&facts, pcm.channels as i64);
        while at < total {
            let n = 4096.min(total - at);
            let t = at as f64 / rate;
            if let Some((_, en, cnt, _)) = ivl {
                if en.is_some_and(|x| x >= 0.0 && t >= x - 1e-9) || en.is_some_and(|x| x < 0.0 && t >= -x - 1e-9) || cnt.is_some_and(|c| count >= c) {
                    break;
                }
            }
            count += 1;
            let mut f: Fields = vec![
                ("media_type".into(), V::S("audio".into())),
                ("stream_index".into(), V::I(0)),
                ("key_frame".into(), V::I(1)),
                ("pts".into(), V::I(at)),
                ("pts_time".into(), t6(t)),
                ("pkt_dts".into(), V::I(at)),
                ("pkt_dts_time".into(), t6(t)),
                ("best_effort_timestamp".into(), V::I(at)),
                ("best_effort_timestamp_time".into(), t6(t)),
                ("duration".into(), V::I(n)),
                ("duration_time".into(), t6(n as f64 / rate)),
                ("pkt_pos".into(), V::N((44 + at * 2 * ch).to_string())),
                ("pkt_size".into(), V::N((n * 2 * ch).to_string())),
            ];
            for (k, v) in fields_src {
                if matches!(k.as_str(), "sample_fmt" | "channels" | "channel_layout") {
                    f.push((k.clone(), v.clone()));
                }
            }
            f.push(("nb_samples".into(), V::I(n)));
            fr.push(Section { name: "frame", kind: None, side_data: false, fields: f, tags: vec![], disposition: vec![] });
            at += n;
        }
        if let Some(Some(list)) = wanted(o, "frame") {
            for sec in fr.iter_mut() {
                sec.fields.retain(|(k, _)| list.iter().any(|l| l == k));
            }
        }
    }
    if !show_streams {
        streams.clear();
    }
    Ok(write(o, &[], &fr, &streams, fmt_opt.as_ref(), false, show_frames, show_streams))
}

/// The stream and format sections of a NUT file.
fn nut_sections(path: &str, info: &crate::media::nut::NutInfo) -> (Section, Section) {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut f: Fields = vec![
        ("index".into(), V::I(0)),
        ("codec_name".into(), V::S("rawvideo".into())),
        ("codec_long_name".into(), V::S("raw video".into())),
        ("codec_type".into(), V::S("video".into())),
        ("codec_tag_string".into(), V::S(String::from_utf8_lossy(&info.fourcc).into_owned())),
        ("width".into(), V::I(info.width as i64)),
        ("height".into(), V::I(info.height as i64)),
    ];
    if let Some(p) = info.pix_fmt {
        f.push(("pix_fmt".into(), V::S(p.into())));
    }
    f.push(("time_base".into(), V::S(format!("{}/{}", info.tb.0, info.tb.1))));
    let stream = Section { name: "stream", kind: Some(Kind::Video), side_data: false, fields: f, tags: vec![], disposition: vec![] };
    let fmt = Section {
        name: "format",
        kind: None,
        side_data: false,
        fields: vec![
            ("filename".into(), V::S(super::stage::shown(path).into())),
            ("nb_streams".into(), V::I(1)),
            ("nb_programs".into(), V::I(0)),
            ("nb_stream_groups".into(), V::I(0)),
            ("format_name".into(), V::S("nut".into())),
            ("format_long_name".into(), V::S("NUT".into())),
            ("size".into(), V::N(size.to_string())),
            ("probe_score".into(), V::I(100)),
        ],
        tags: vec![],
        disposition: vec![],
    };
    (stream, fmt)
}

/// A NUT file of raw video (what `-c:v rawvideo -f nut` writes): its stream as ffprobe shows it.
fn probe_nut(o: &Opts, path: &str, info: &crate::media::nut::NutInfo) -> Result<String> {
    let (stream, fmt) = nut_sections(path, info);
    if o.level >= 32 {
        eprint!("{}", banner(0, path, &[&stream], &fmt));
    }
    let mut streams = vec![stream];
    let show_streams = o.show_streams || wanted(o, "stream").is_some();
    let show_format = o.show_format || wanted(o, "format").is_some();
    let mut fmt_opt = None;
    if show_format {
        let mut f = fmt;
        if let Some(Some(list)) = wanted(o, "format") {
            f.fields.retain(|(k, _)| list.contains(k));
        }
        fmt_opt = Some(f);
    }
    if let Some(Some(list)) = wanted(o, "stream") {
        for s in streams.iter_mut() {
            s.fields.retain(|(k, _)| list.contains(k));
        }
    }
    if !show_streams {
        streams.clear();
    }
    Ok(write(o, &[], &[], &streams, fmt_opt.as_ref(), false, false, show_streams))
}

fn wopt<'a>(o: &'a Opts, keys: &[&str]) -> Option<&'a str> {
    o.wopts.iter().rev().find(|(k, _)| keys.contains(&k.as_str())).map(|(_, v)| v.as_str())
}

fn plain(v: &V) -> String {
    match v {
        V::I(i) => i.to_string(),
        V::S(s) | V::N(s) => s.clone(),
        V::Na => "N/A".into(),
        V::Unknown => "unknown".into(),
    }
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}

#[allow(clippy::too_many_arguments)]
fn write(
    o: &Opts,
    packets: &[Section],
    frames: &[Section],
    streams: &[Section],
    format: Option<&Section>,
    show_packets: bool,
    show_frames: bool,
    show_streams: bool,
) -> String {
    let mut s = String::new();
    // Packets and frames interleave in one list when both are shown.
    let mut pf: Vec<&Section> = vec![];
    pf.extend(packets.iter());
    pf.extend(frames.iter());
    match o.writer.as_str() {
        "json" => {
            let compact = wopt(o, &["compact", "c"]).is_some_and(|v| v != "0");
            let (nl, ind) = if compact { (" ", "") } else { ("\n", "    ") };
            let obj = |sec: &Section, depth: usize| -> String {
                let pad = ind.repeat(depth + 1);
                let mut items: Vec<String> = sec
                    .fields
                    .iter()
                    .filter_map(|(k, v)| match v {
                        V::I(i) => Some(format!("{pad}{}: {i}", json_str(k))),
                        V::S(x) | V::N(x) => Some(format!("{pad}{}: {}", json_str(k), json_str(x))),
                        V::Na | V::Unknown => None,
                    })
                    .collect();
                if !sec.disposition.is_empty() {
                    let inner: Vec<String> = sec.disposition.iter().map(|(k, v)| format!("{pad}{ind}{}: {v}", json_str(k))).collect();
                    items.push(format!("{pad}\"disposition\": {{{nl}{}{nl}{pad}}}", inner.join(&format!(",{nl}"))));
                }
                if !sec.tags.is_empty() {
                    let inner: Vec<String> = sec.tags.iter().map(|(k, v)| format!("{pad}{ind}{}: {}", json_str(k), json_str(v))).collect();
                    items.push(format!("{pad}\"tags\": {{{nl}{}{nl}{pad}}}", inner.join(&format!(",{nl}"))));
                }
                format!("{}{{{nl}{}{nl}{}}}", ind.repeat(depth), items.join(&format!(",{nl}")), ind.repeat(depth))
            };
            let mut parts = vec![];
            if show_packets && show_frames {
                let items: Vec<String> = pf.iter().map(|x| obj(x, 2)).collect();
                parts.push(format!("{ind}\"packets_and_frames\": [{nl}{}{nl}{ind}]", items.join(&format!(",{nl}"))));
            } else if show_packets {
                let items: Vec<String> = packets.iter().map(|x| obj(x, 2)).collect();
                parts.push(format!("{ind}\"packets\": [{nl}{}{nl}{ind}]", items.join(&format!(",{nl}"))));
            } else if show_frames {
                let items: Vec<String> = frames.iter().map(|x| obj(x, 2)).collect();
                parts.push(format!("{ind}\"frames\": [{nl}{}{nl}{ind}]", items.join(&format!(",{nl}"))));
            }
            if show_streams {
                parts.push(format!("{ind}\"programs\": [{nl}{nl}{ind}]"));
                parts.push(format!("{ind}\"stream_groups\": [{nl}{nl}{ind}]"));
                let items: Vec<String> = streams.iter().map(|x| obj(x, 2)).collect();
                parts.push(format!("{ind}\"streams\": [{nl}{}{nl}{ind}]", items.join(&format!(",{nl}"))));
            }
            if let Some(f) = format {
                let body = obj(f, 1);
                parts.push(format!("{ind}\"format\": {}", body.trim_start()));
            }
            s.push_str(&format!("{{{nl}{}{nl}}}\n", parts.join(&format!(",{nl}"))));
        }
        "csv" | "compact" => {
            let csv = o.writer == "csv";
            let sep = wopt(o, &["item_sep", "s"]).unwrap_or(if csv { "," } else { "|" }).to_string();
            let nokey = wopt(o, &["nokey", "nk"]).map(|v| v != "0").unwrap_or(csv);
            let print_section = wopt(o, &["print_section", "p"]).map(|v| v != "0").unwrap_or(true);
            let line = |sec: &Section| -> String {
                let mut items: Vec<String> = vec![];
                if print_section {
                    items.push(sec.name.to_string());
                }
                for (k, v) in &sec.fields {
                    items.push(if nokey { plain(v) } else { format!("{k}={}", plain(v)) });
                }
                for (k, v) in &sec.disposition {
                    items.push(if nokey { v.to_string() } else { format!("disposition:{k}={v}") });
                }
                for (k, v) in &sec.tags {
                    items.push(if nokey { v.clone() } else { format!("tag:{k}={v}") });
                }
                // A section with side data (display matrix, skip samples) ends with an empty item.
                if sec.side_data {
                    items.push(String::new());
                }
                items.join(&sep)
            };
            for x in &pf {
                s.push_str(&line(x));
                s.push('\n');
            }
            for x in streams {
                s.push_str(&line(x));
                s.push('\n');
            }
            if let Some(f) = format {
                s.push_str(&line(f));
                s.push('\n');
            }
        }
        "flat" => {
            let sep = wopt(o, &["sep_char", "s"]).unwrap_or(".").to_string();
            let item = |prefix: &str, sec: &Section, s: &mut String| {
                for (k, v) in &sec.fields {
                    match v {
                        V::I(i) => s.push_str(&format!("{prefix}{sep}{k}={i}\n")),
                        V::S(x) | V::N(x) => s.push_str(&format!("{prefix}{sep}{k}={}\n", json_str(x))),
                        V::Na => s.push_str(&format!("{prefix}{sep}{k}=\"N/A\"\n")),
                        V::Unknown => s.push_str(&format!("{prefix}{sep}{k}=\"unknown\"\n")),
                    }
                }
                for (k, v) in &sec.disposition {
                    s.push_str(&format!("{prefix}{sep}disposition{sep}{k}={v}\n"));
                }
                for (k, v) in &sec.tags {
                    s.push_str(&format!("{prefix}{sep}tags{sep}{k}={}\n", json_str(v)));
                }
            };
            for (i, x) in packets.iter().enumerate() {
                item(&format!("packets{sep}packet{sep}{i}"), x, &mut s);
            }
            for (i, x) in frames.iter().enumerate() {
                item(&format!("frames{sep}frame{sep}{i}"), x, &mut s);
            }
            for (i, x) in streams.iter().enumerate() {
                item(&format!("streams{sep}stream{sep}{i}"), x, &mut s);
            }
            if let Some(f) = format {
                item("format", f, &mut s);
            }
        }
        _ => {
            let nokey = wopt(o, &["nokey", "nk"]).is_some_and(|v| v != "0");
            let nowrap = wopt(o, &["noprint_wrappers", "nw"]).is_some_and(|v| v != "0");
            let sec = |x: &Section, s: &mut String| {
                let up = x.name.to_ascii_uppercase();
                if !nowrap {
                    s.push_str(&format!("[{up}]\n"));
                }
                for (k, v) in &x.fields {
                    s.push_str(&if nokey { format!("{}\n", plain(v)) } else { format!("{k}={}\n", plain(v)) });
                }
                for (k, v) in &x.disposition {
                    s.push_str(&if nokey { format!("{v}\n") } else { format!("DISPOSITION:{k}={v}\n") });
                }
                for (k, v) in &x.tags {
                    s.push_str(&if nokey { format!("{v}\n") } else { format!("TAG:{k}={v}\n") });
                }
                if !nowrap {
                    s.push_str(&format!("[/{up}]\n"));
                }
            };
            for x in &pf {
                sec(x, &mut s);
            }
            for x in streams {
                sec(x, &mut s);
            }
            if let Some(f) = format {
                sec(f, &mut s);
            }
        }
    }
    s
}
