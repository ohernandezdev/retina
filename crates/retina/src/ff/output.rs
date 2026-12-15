//! Outputs: muxers and encoders behind FFmpeg's output names. MP4 with OpenH264
//! (OpenH264) and Opus, FLAC or PCM audio; image2 (PNG, JPEG, single or `%03d` sequences);
//! WAV; animated GIF and WebP; rawvideo; framemd5; null.

use super::args::{unsupported, Output};
use super::filter::*;
use super::options::{self, ColorTags, Enc, KeyForcer};
use super::pixfmt::OutPix;
use super::stage::{self, Staged};
use crate::media::audio::Pcm;
use crate::media::encode::H264Writer;
use anyhow::{anyhow, bail, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fmt {
    Null,
    Mp4,
    Image2,
    Wav,
    Gif,
    Webp,
    Raw,
    FrameMd5,
    Md5,
    Flac,
    /// Opus in Ogg (.opus, .ogg).
    Ogg,
    /// AAC in ADTS (.aac).
    Adts,
    Webm,
    Mkv,
    /// NUT with one raw video stream (`-c:v rawvideo -f nut`).
    Nut,
}

impl Fmt {
    pub fn name(&self) -> &'static str {
        match self {
            Fmt::Null => "null",
            Fmt::Mp4 => "mp4",
            Fmt::Image2 => "image2",
            Fmt::Wav => "wav",
            Fmt::Gif => "gif",
            Fmt::Webp => "webp",
            Fmt::Raw => "rawvideo",
            Fmt::FrameMd5 => "framemd5",
            Fmt::Md5 => "md5",
            Fmt::Flac => "flac",
            Fmt::Ogg => "ogg",
            Fmt::Adts => "adts",
            Fmt::Webm => "webm",
            Fmt::Mkv => "matroska",
            Fmt::Nut => "nut",
        }
    }
    pub fn has_video(&self) -> bool {
        !matches!(self, Fmt::Wav | Fmt::Flac | Fmt::Ogg | Fmt::Adts)
    }
    pub fn has_audio(&self) -> bool {
        matches!(self, Fmt::Null | Fmt::Mp4 | Fmt::Wav | Fmt::FrameMd5 | Fmt::Md5 | Fmt::Flac | Fmt::Ogg | Fmt::Adts | Fmt::Webm | Fmt::Mkv)
    }
}

/// The output format from `-f` or the file name.
pub fn format_of(o: &Output) -> Result<Fmt> {
    if let Some(f) = &o.format {
        return Ok(match f.as_str() {
            "null" => Fmt::Null,
            "mp4" | "mov" | "ipod" | "m4v" => Fmt::Mp4,
            "image2" | "image2pipe" | "mjpeg" | "singlejpeg" => Fmt::Image2,
            "wav" => Fmt::Wav,
            "gif" => Fmt::Gif,
            "webp" => Fmt::Webp,
            "rawvideo" => Fmt::Raw,
            f if super::audio_out::raw_pcm(f).is_some() => Fmt::Raw,
            "framemd5" => Fmt::FrameMd5,
            "md5" => Fmt::Md5,
            "flac" => Fmt::Flac,
            "ogg" | "opus" => Fmt::Ogg,
            "adts" => Fmt::Adts,
            "webm" => Fmt::Webm,
            "matroska" | "mkv" => Fmt::Mkv,
            "nut" => Fmt::Nut,
            other => {
                return Err(unsupported(format!(
                    "output format '{other}' is not supported (mp4, webm, matroska, image2, wav, gif, webp, rawvideo, nut, framemd5, md5, flac, null are)"
                )))
            }
        });
    }
    let ext = o.path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    Ok(match ext.as_str() {
        "mp4" | "m4v" | "mov" => Fmt::Mp4,
        "png" | "jpg" | "jpeg" | "bmp" | "ppm" => Fmt::Image2,
        "wav" => Fmt::Wav,
        "gif" => Fmt::Gif,
        "webp" => Fmt::Webp,
        "flac" => Fmt::Flac,
        "opus" | "ogg" | "oga" => Fmt::Ogg,
        "aac" => Fmt::Adts,
        "m4a" => Fmt::Mp4,
        "rgb" | "yuv" | "raw" => Fmt::Raw,
        "webm" => Fmt::Webm,
        "mkv" => Fmt::Mkv,
        "nut" => Fmt::Nut,
        "mp3" => {
            return Err(unsupported(format!(
                "{}: MP3 output needs an MP3 encoder Retina does not ship (LAME is LGPL): write .m4a (AAC), .opus, .flac or .wav",
                o.path
            )))
        }
        _ => return Err(unsupported(format!("{}: cannot tell the output format from the name; use -f", o.path))),
    })
}

/// Encoder names Retina accepts, and what they become.
pub fn video_codec_ok(fmt: Fmt, name: &str) -> Result<()> {
    let ok = match fmt {
        Fmt::Mp4 => matches!(name, "libx264" | "h264" | "libopenh264"),
        Fmt::Image2 => matches!(name, "png" | "mjpeg" | "jpeg" | "bmp" | "ppm"),
        Fmt::Gif => name == "gif",
        Fmt::Webp => matches!(name, "libwebp" | "libwebp_anim" | "webp"),
        Fmt::Raw | Fmt::Nut => name == "rawvideo",
        Fmt::Webm => matches!(name, "libvpx-vp9" | "vp9" | "libvpx" | "vp8"),
        Fmt::Mkv => matches!(name, "libvpx-vp9" | "vp9" | "libvpx" | "vp8") || matches!(name, "libx264" | "h264" | "libopenh264"),
        _ => true,
    };
    if matches!(name, "libaom-av1" | "libsvtav1" | "librav1e" | "av1" | "av1_nvenc") {
        return Err(unsupported(format!("video encoder '{name}' is not available: Retina has no AV1 encoder (use libvpx-vp9 for WebM, libx264 for MP4)")));
    }
    // These encode on a GPU (or VideoToolbox), and Retina's encoders run on the CPU: an encoder
    // that was asked for by name is never another one in silence.
    if ["_nvenc", "_qsv", "_vaapi", "_amf", "_videotoolbox", "_vulkan", "_v4l2m2m", "_mf"].iter().any(|e| name.ends_with(e)) {
        return Err(unsupported(format!("hardware encoder '{name}' is not available: Retina encodes on the CPU (-c:v libx264, encoded with OpenH264)")));
    }
    if ok || name == "copy" {
        Ok(())
    } else {
        Err(unsupported(format!("video encoder '{name}' is not available for {} output (MP4: libx264, encoded with OpenH264)", fmt.name())))
    }
}

pub enum Audio {
    None,
    Opus(u32),
    Flac,
    Pcm16,
    /// WAV with this PCM codec.
    Wav(super::audio_out::PcmFmt),
    /// AAC at this bit rate.
    Aac(u32),
    /// `-c:a copy`: the input's audio packets (see [`OutFile::copy_audio`]).
    Copy,
}

fn audio_codec(fmt: Fmt, spec: &Output) -> Result<Audio> {
    let name = spec.codec(Media::Audio);
    // A headerless format holds its own codec only.
    if let (Some(f), Some(c)) = (spec.format.as_deref().filter(|f| super::audio_out::raw_pcm(f).is_some()), name) {
        if c != format!("pcm_{f}") {
            bail!("{f} output takes only the codec pcm_{f}, not {c}");
        }
    }
    let bitrate = spec.ba;
    if name == Some("libfdk_aac") {
        return Err(unsupported("audio encoder 'libfdk_aac' is not available: use -c:a aac (VisualOn AAC-LC)"));
    }
    let br = bitrate.map(|b| b.clamp(6000, 510_000) as u32).unwrap_or(128_000);
    Ok(match (fmt, name) {
        (Fmt::Wav, n) => Audio::Wav(super::audio_out::wav_codec(n, spec.sample_fmt.as_deref())?),
        (Fmt::Flac, None | Some("flac")) => Audio::Flac,
        (Fmt::Flac, Some(n)) => return Err(unsupported(format!("FLAC output takes the flac encoder, not {n}"))),
        (Fmt::Ogg, None | Some("libopus") | Some("opus")) => Audio::Opus(bitrate.map(|b| b.clamp(6000, 510_000) as u32).unwrap_or(96_000)),
        (Fmt::Ogg, Some(n)) => return Err(unsupported(format!("Ogg output takes libopus, not {n} (Vorbis is not built in)"))),
        (Fmt::Adts, None | Some("aac")) => Audio::Aac(br),
        (Fmt::Adts, Some(n)) => return Err(unsupported(format!(".aac output takes the aac encoder, not {n}"))),
        // MP4: AAC (VisualOn's encoder) as FFmpeg; Opus, FLAC or PCM when asked for.
        (Fmt::Mp4, None | Some("aac")) => Audio::Aac(br),
        (Fmt::Mp4, Some("libopus") | Some("opus")) => Audio::Opus(br),
        (Fmt::Mp4, Some("flac")) => Audio::Flac,
        (Fmt::Mp4, Some("pcm_s16le")) => Audio::Pcm16,
        (Fmt::Mp4, Some("copy")) => Audio::Copy,
        (Fmt::Mp4, Some(n)) => return Err(unsupported(format!("audio encoder '{n}' is not available (aac, libopus, flac, pcm_s16le)"))),
        (Fmt::Webm | Fmt::Mkv, Some(n @ ("libvorbis" | "vorbis"))) => {
            return Err(unsupported(format!(
                "audio encoder '{n}' is not available: Retina has no Vorbis encoder (use -c:a libopus, which plays wherever WebM does)"
            )))
        }
        (Fmt::Webm, None | Some("libopus" | "opus")) => Audio::Opus(br),
        // Matroska: AAC when asked for (family B's encoder), Opus otherwise.
        (Fmt::Mkv, Some("aac")) => Audio::Aac(br),
        (Fmt::Mkv, None | Some("libopus" | "opus")) => Audio::Opus(br),
        (Fmt::Webm | Fmt::Mkv, Some(n)) => return Err(unsupported(format!("audio encoder '{n}' is not available for WebM/MKV (libopus is; aac for MKV)"))),
        _ => Audio::None,
    })
}

/// A track whose sound starts `at` seconds into the file, as FFmpeg's MP4 muxer keeps it: AAC
/// skips that much less of its priming (the decoder then plays the priming's tail), other
/// codecs get an empty edit first.
fn late_start(mut t: crate::media::mux::OutTrack, at: f64, rate: u32) -> crate::media::mux::OutTrack {
    if at <= 0.0005 {
        return t;
    }
    let lead = (at * rate as f64).round() as i64;
    let aac = t.entry.get(4..8) == Some(b"mp4a");
    match t.edits.first_mut() {
        Some(e) if aac && lead <= e.1 => {
            e.1 -= lead;
            e.0 += crate::media::mux::ticks(lead as f64 / rate as f64);
        }
        _ => t.edits.insert(0, (crate::media::mux::ticks(at), -1)),
    }
    t
}

/// One output file being written.
pub struct OutFile {
    pub spec: Output,
    pub fmt: Fmt,
    pub path: PathBuf,
    video: Option<VideoEnc>,
    audio_kind: Audio,
    pcm: Option<Pcm>,
    pub v_info: Option<VInfo>,
    pub a_info: Option<AInfo>,
    pub v_frames: u64,
    pub a_samples: u64,
    pub bytes: u64,
    md5: Option<Box<dyn Write + Send>>,
    /// `-f md5`: every byte of the stream.
    whole: md5::Md5,
    /// `-pix_fmt`: the layout frames are converted to before they are written or hashed.
    pix: Option<OutPix>,
    /// Log level (`-v`), for the warnings FFmpeg prints when it picks another layout.
    pub level: i32,
    first_v_pts: Option<i64>,
    /// Time of the first audio sample, seconds (to keep A/V offset in MP4).
    first_a_t: Option<f64>,
    /// -shortest: where the audio ends (the video's end, file time in seconds).
    pub audio_end: Option<f64>,
    /// -c:a copy: the input file whose audio track is copied packet for packet.
    pub copy_audio: Option<PathBuf>,
    /// The stretch of the source `-c:a copy` keeps (`-ss`/`-t`/`-to`): start, length.
    pub copy_window: Option<(f64, Option<f64>)>,
    last_ms: i64,
    /// The colour the stream is tagged with where it is not the pictures' own.
    colors: ColorTags,
    /// `-colorspace`/`-color_range`: pictures are converted from the first to the second
    /// (matrix, full range) before they are encoded.
    recolor: Option<((u32, bool), (u32, bool))>,
    forcer: Option<KeyForcer>,
    /// The tags of the two streams, for Matroska (MP4: [`crate::media::mux::with_container`]).
    pub video_tags: crate::media::mkvmux::StreamTags,
    pub audio_tags: crate::media::mkvmux::StreamTags,
    /// -c:v copy beside an encoded sound: the input file whose video track is copied.
    pub copy_video: Option<PathBuf>,
    /// The output's streams in order, with the tags of their sources.
    pub sources: Vec<crate::media::streams::Stream>,
    /// The files being written, renamed into place by [`stage::commit`] when the job is done.
    pub staged: Vec<Staged>,
}

enum VideoEnc {
    H264(H264Writer, bool),
    /// NUT with raw video.
    /// The writer, the frames' format and whether they are written as yuva420p (from RGBA).
    Nut(Option<crate::media::nut::NutWriter>, Pix, bool),
    Images {
        n: u64,
        pattern: Option<String>,
        jpeg_q: ImgEnc,
        /// Numbered files are written by worker threads (FFmpeg's image encoders use frame
        /// threads too); a single file that each frame replaces stays in order.
        pool: ImagePool,
        /// Standard output, a pipe or a device: the pictures one after another.
        stream: Option<Box<dyn Write + Send>>,
    },
    Gif(gif::Encoder<std::io::BufWriter<std::fs::File>>, Option<(Vec<u8>, i64)>),
    Webp(crate::edit::WebpAnim),
    /// VP8/VP9 for WebM/MKV: the encoder, its packets so far (time base 1/1000).
    Vpx(Box<crate::media::vpxenc::VpxEnc>, Vec<crate::media::vpxenc::Packet>, bool, (i32, i32), Option<AlphaEnc>),
    /// H.264 in Matroska: the encoder and every frame's time (seconds).
    H264Mkv(H264Writer, Vec<f64>),
    Raw(Box<dyn Write>, OutPix),
    Null,
}

/// Whether a name stands for many pictures: it has a `%d` (or `%05d`), and no other `%` than `%%`.
pub fn is_pattern(p: &str) -> bool {
    expand(p, 0).is_some()
}

/// The name of picture `n`: each `%d`/`%05d` is the number (padded with zeros), each `%%` is a
/// `%`. None: not a pattern, the name is taken as it is (`at 50%.png`), as ffmpeg takes it.
pub fn expand(pattern: &str, n: u64) -> Option<String> {
    let (mut out, mut rest, mut found) = (String::new(), pattern, false);
    while let Some(p) = rest.find('%') {
        out += &rest[..p];
        rest = &rest[p + 1..];
        if let Some(after) = rest.strip_prefix('%') {
            out.push('%');
            rest = after;
            continue;
        }
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let width: usize = if digits == 0 { 0 } else { rest[..digits].parse().ok().filter(|w| *w < 64)? };
        rest = rest[digits..].strip_prefix('d')?;
        out += &format!("{n:0width$}");
        found = true;
    }
    out += rest;
    found.then_some(out)
}

impl OutFile {
    pub fn new(spec: Output, fmt: Fmt, sources: Vec<crate::media::streams::Stream>) -> Result<OutFile> {
        let path = PathBuf::from(&spec.path);
        let audio_kind = if sources.iter().any(|s| s.kind == 'a') { audio_codec(fmt, &spec)? } else { Audio::None };
        Ok(OutFile {
            spec,
            fmt,
            path,
            video: None,
            audio_kind,
            pcm: None,
            v_info: None,
            a_info: None,
            v_frames: 0,
            a_samples: 0,
            bytes: 0,
            md5: None,
            whole: Default::default(),
            pix: None,
            level: 32,
            first_v_pts: None,
            first_a_t: None,
            audio_end: None,
            copy_audio: None,
            copy_window: None,
            last_ms: i64::MIN,
            colors: ColorTags::default(),
            recolor: None,
            forcer: None,
            video_tags: Default::default(),
            audio_tags: Default::default(),
            copy_video: None,
            sources,
            staged: vec![],
        })
    }

    /// Where a copied video track ends (seconds), when there is one.
    pub fn copied_video_end(&self) -> Result<Option<f64>> {
        let Some(p) = &self.copy_video else { return Ok(None) };
        let m = crate::media::mp4::Mp4::open(p)?;
        let t = m.video().ok_or_else(|| anyhow!("{}: no video track", p.display()))?;
        let times = crate::media::mp4::presentation(t, m.movie_timescale);
        let last = t.samples.last().map_or(0.0, |s| s.duration as f64 / t.timescale.max(1) as f64);
        Ok(Some(times.iter().flatten().fold(0.0, |a: f64, b| a.max(*b)) + last))
    }

    /// Choose where the bytes go: a new file next to the destination, or the pipe or device
    /// itself. Called once the job is known to be valid, before the encoders start.
    pub fn stage(&mut self) -> Result<()> {
        let streams = matches!(self.fmt, Fmt::Raw | Fmt::Nut | Fmt::FrameMd5 | Fmt::Md5 | Fmt::Image2);
        if self.fmt == Fmt::Null || (self.fmt == Fmt::Image2 && is_pattern(&self.spec.path)) || (streams && stage::direct(&self.spec.path)) {
            return Ok(());
        }
        let s = stage::whole(&self.spec.path, self.fmt == Fmt::Mp4)?;
        self.path = s.path().to_path_buf();
        self.staged.push(s);
        Ok(())
    }

    /// The writer of a format written as it comes (raw samples, NUT, checksums).
    fn open_stream(&self) -> Result<Box<dyn Write + Send>> {
        if stage::direct(&self.spec.path) {
            return stage::open_direct(&self.spec.path);
        }
        let f = std::fs::File::create(&self.path).with_context(|| format!("{}: cannot create", self.spec.path))?;
        Ok(Box::new(std::io::BufWriter::new(f)))
    }

    /// The encoders this output uses, for the options only some of them read.
    pub fn encoders(&self) -> options::Encoders {
        let image = || {
            let ext = self.spec.path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            if matches!(ext.as_str(), "jpg" | "jpeg") || matches!(self.vcodec(), Some("mjpeg" | "jpeg")) {
                Enc::Jpeg
            } else {
                Enc::Png
            }
        };
        let vpx = || if matches!(self.vcodec(), Some("libvpx" | "vp8")) { Enc::Vp8 } else { Enc::Vp9 };
        let video = match self.fmt {
            Fmt::Mp4 => Some(Enc::H264),
            Fmt::Mkv if !self.vcodec().is_some_and(|c| c.contains("vp")) => Some(Enc::H264),
            Fmt::Webm | Fmt::Mkv => Some(vpx()),
            Fmt::Image2 => Some(image()),
            Fmt::Gif => Some(Enc::Gif),
            Fmt::Webp => Some(Enc::Webp),
            Fmt::Raw | Fmt::FrameMd5 | Fmt::Md5 | Fmt::Nut => Some(Enc::Raw),
            _ => None,
        };
        let audio = match self.audio_kind {
            Audio::Opus(_) => Some(Enc::Opus),
            Audio::Aac(_) => Some(Enc::Aac),
            Audio::Flac => Some(Enc::Flac),
            Audio::Pcm16 | Audio::Wav(_) => Some(Enc::Pcm),
            Audio::Copy => Some(Enc::Copy),
            Audio::None => None,
        };
        options::Encoders { video: video.filter(|_| self.sources.iter().any(|s| s.kind == 'v')), audio }
    }

    /// What the command asks for that this output does not do, for the one warning line.
    pub fn without_effect(&self) -> Result<Option<String>> {
        let e = self.encoders();
        let mut v: Vec<String> = options::check(&self.spec.enc, e)?.into_iter().collect();
        if let (Some(Enc::H264), Some(m), true) = (e.video, self.spec.enc_opt("maxrate", "v"), self.spec.bv.is_none_or(|b| b == 0)) {
            v.push(format!("-maxrate {m} (it caps -b:v only)"));
        }
        if let Some(q) = self.spec.qa.as_ref().filter(|_| matches!(e.audio, Some(Enc::Aac | Enc::Opus))) {
            v.push(format!("-q:a {q} (use -b:a)"));
        }
        let acodec = self.spec.codecs.iter().rev().find(|(s, _)| s.starts_with('a')).map(|c| c.1.as_str());
        if let (Some(c @ ("libvorbis" | "vorbis" | "aac")), Audio::Opus(_)) = (acodec, &self.audio_kind) {
            v.push(format!("-c:a {c} (the sound is written as Opus)"));
        }
        Ok((!v.is_empty()).then(|| v.join(", ")))
    }

    fn opus_opts(&self) -> Result<crate::media::audio::OpusOpts> {
        use crate::media::audio::OpusOpts;
        let get = |n: &str| self.spec.enc_opt(n, "a");
        Ok(OpusOpts {
            application: match get("application") {
                Some(v) => {
                    Some(OpusOpts::application(v).ok_or_else(|| anyhow!("Unable to parse option value \"{v}\" (-application takes audio, voip or lowdelay)"))?)
                }
                None => None,
            },
            vbr: match get("vbr") {
                None => None,
                Some("off" | "0") => Some((false, false)),
                Some("on" | "1") => Some((true, false)),
                Some("constrained" | "2") => Some((true, true)),
                Some(v) => bail!("Unable to parse option value \"{v}\" (-vbr takes off, on or constrained)"),
            },
            complexity: match get("compression_level") {
                Some(v) => {
                    Some(v.parse::<i32>().ok().filter(|c| (0..=10).contains(c)).ok_or_else(|| anyhow!("invalid -compression_level {v} (Opus: 0 to 10)"))?)
                }
                None => None,
            },
        })
    }

    /// `-c:a copy`.
    pub fn copies_audio(&self) -> bool {
        matches!(self.audio_kind, Audio::Copy)
    }

    /// Samples per frame of the audio encoder, when fixed (FFmpeg cuts -t in these frames).
    pub fn audio_frame_size(&self, rate: u32) -> Option<usize> {
        match self.audio_kind {
            Audio::Aac(_) => Some(1024),
            Audio::Opus(_) => Some((rate as usize / 50).max(1)),
            // FFmpeg's FLAC encoder: the largest standard block size within 105 ms.
            Audio::Flac => {
                let target = rate as usize * 105 / 1000;
                Some([192, 576, 1152, 2304, 4608, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768].into_iter().filter(|&b| b <= target).max().unwrap_or(192))
            }
            _ => None,
        }
    }

    /// Bytes the file holds so far (encoded video plus the audio at its bit rate), for -fs.
    pub fn size_so_far(&self) -> u64 {
        let v = match &self.video {
            Some(VideoEnc::H264(w, _)) | Some(VideoEnc::H264Mkv(w, _)) => w.encoded_bytes(),
            Some(VideoEnc::Vpx(_, pk, _, _, a)) => {
                pk.iter().map(|p| p.data.len() as u64).sum::<u64>() + a.as_ref().map_or(0, |a| a.1.iter().map(|p| p.data.len() as u64).sum())
            }
            _ => std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0),
        };
        v + self.audio_bytes_so_far()
    }

    /// The audio's share of [`Self::size_so_far`]: its bytes once encoded (bit rate for the
    /// lossy codecs, 16-bit samples for FLAC and PCM).
    fn audio_bytes_so_far(&self) -> u64 {
        match (&self.audio_kind, &self.a_info) {
            (Audio::Opus(br) | Audio::Aac(br), Some(i)) => self.a_samples * *br as u64 / 8 / i.rate.max(1) as u64,
            (Audio::Flac | Audio::Pcm16, Some(i)) => self.a_samples * 2 * i.channels as u64,
            _ => 0,
        }
    }

    /// `-fs`: the bytes the video packets may take, the limit less the audio's share.
    fn fs_video_budget(&self) -> Option<u64> {
        self.spec.fs.map(|lim| lim.saturating_sub(self.audio_bytes_so_far()))
    }

    /// `-fs` holds for the packets: the file keeps the video packets (in decode order) that fit
    /// under the limit, and drops the one that crossed it and any an encoder still held (its
    /// look-ahead, flushed at the end). FFmpeg writes both, so its file ends past the limit by
    /// as much as the encoder's delay and by a packet whose size depends on the encoder's
    /// threads; only the container's index comes on top here.
    fn fs_trim_packets(&mut self, pk: &mut Vec<crate::media::vpxenc::Packet>) {
        let Some(budget) = self.fs_video_budget() else { return };
        let mut total = 0u64;
        let mut keep = 0usize;
        for (i, p) in pk.iter().enumerate() {
            if i > 0 && total + p.data.len() as u64 > budget {
                break;
            }
            total += p.data.len() as u64;
            keep = i + 1;
        }
        self.v_frames = self.v_frames.saturating_sub((pk.len() - keep) as u64);
        pk.truncate(keep);
    }

    /// `-movflags +use_metadata_tags`: every -metadata key is written by name.
    fn mdta(&self) -> bool {
        self.spec.movflags.as_deref().is_some_and(|m| m.contains("use_metadata_tags"))
    }

    /// The video encoder asked for with -c:v / -codec:v / -vcodec.
    fn vcodec(&self) -> Option<&str> {
        self.spec.codecs.iter().rev().find(|(s, _)| s.is_empty() || s.starts_with('v')).map(|(_, c)| c.as_str())
    }

    fn h264_writer(&self, info: &VInfo, fps: f64) -> Result<H264Writer> {
        if info.w % 2 != 0 || info.h % 2 != 0 {
            bail!("[libx264] width not divisible by 2 ({}x{}): use scale=trunc(iw/2)*2:trunc(ih/2)*2", info.w, info.h);
        }
        let p = self.h264_params(info, fps)?;
        let mut w = H264Writer::with_params(&p)?;
        if let Some(l) = self.spec.enc_opt("level", "v") {
            w.set_level(options::level(l)?);
        }
        if info.sar.num > 0 && info.sar != Q::new(1, 1) {
            w.set_sar((info.sar.num as u32, info.sar.den as u32));
        }
        Ok(w)
    }

    /// libx264's options on OpenH264. -crf N is a constant quantiser N + 3, which gave the
    /// same PSNR as x264's CRF N on the RD test clips (files are larger: OpenH264 has no
    /// B-frames or psy tuning); -qp N is N. -b:v/-maxrate are OpenH264's bit-rate control.
    /// -profile:v baseline is CAVLC, otherwise Main with CABAC (15-20% fewer bits). -g is the
    /// key frame interval (x264's default 250). Threads encode one slice each.
    fn h264_params(&self, info: &VInfo, fps: f64) -> Result<crate::media::h264raw::Params> {
        use crate::media::h264raw::{Params, Rc};
        let sp = &self.spec;
        let rate = |n: &str| -> Result<Option<u64>> { sp.enc_opt(n, "v").map(super::args::parse_bitrate).transpose() };
        let qp = match (sp.qp, sp.crf) {
            (Some(q), _) => q as f64,
            (None, Some(c)) => c + 3.0,
            (None, None) => 26.0,
        };
        let qp = qp.round().clamp(0.0, 51.0) as u8;
        let rc = match sp.bv.filter(|&b| b > 0) {
            Some(b) => Rc::Bitrate { target: b.min(u32::MAX as u64) as u32, max: rate("maxrate")?.map(|m| m.min(u32::MAX as u64) as u32) },
            None => Rc::Qp(qp),
        };
        let profile = sp.enc_opt("profile", "v").unwrap_or("high");
        let complexity = match sp.preset.as_deref().unwrap_or("medium") {
            "ultrafast" | "superfast" | "veryfast" => 0,
            "faster" | "fast" | "medium" => 1,
            "slow" | "slower" | "veryslow" | "placebo" => 2,
            v => bail!("Error setting preset {v}: the presets are ultrafast, superfast, veryfast, faster, fast, medium, slow, slower, veryslow and placebo"),
        };
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
        let mut keyint = sp.gop.unwrap_or(250);
        for (k, v) in sp.enc.iter().filter(|e| matches!(e.0.as_str(), "x264-params" | "x264opts")).flat_map(|e| options::x264_pairs(&e.2)) {
            if k == "keyint" {
                keyint = if v == "infinite" { 0 } else { v.parse().map_err(|_| anyhow!("invalid x264 option keyint={v}"))? };
            }
        }
        let quant = |n: &str, d: u8| -> Result<u8> {
            sp.enc_opt(n, "v").map_or(Ok(d), |v| v.parse::<i64>().map_err(|_| anyhow!("invalid -{n} {v}")).map(|q| if q < 0 { d } else { q.min(51) as u8 }))
        };
        let (qmin, qmax) = (quant("qmin", 0)?, quant("qmax", 51)?);
        if qmin > qmax {
            bail!("-qmin {qmin} is above -qmax {qmax}");
        }
        Ok(Params {
            width: info.w,
            height: info.h,
            fps,
            rc,
            keyint,
            cabac: !matches!(profile, "baseline" | "constrained_baseline"),
            threads,
            complexity,
            aq: false,
            scene_cut: false,
            ref_frames: 1,
            color: (self.colors.matrix.map_or(info.matrix, u32::from), self.colors.full.unwrap_or(info.full_range)),
            prim_trc: (self.colors.primaries, self.colors.transfer),
            qp_range: (qmin, qmax),
        })
    }

    /// libvpx settings from FFmpeg's options.
    fn vpx_opts(&self, vp9: bool) -> Result<crate::media::vpxenc::VpxOpts> {
        let sp = &self.spec;
        let num = |n: &str| -> Result<Option<i64>> { sp.enc_opt(n, "v").map(|v| v.parse::<i64>().map_err(|_| anyhow!("invalid -{n} {v}"))).transpose() };
        let rate = |n: &str| -> Result<Option<u64>> { sp.enc_opt(n, "v").map(super::args::parse_bitrate).transpose() };
        // libvpx's crf goes up to 63 (FFmpeg rejects more).
        if let Some(c) = sp.crf.filter(|&c| c > 63.0) {
            bail!("Error setting option crf to value {c}.");
        }
        Ok(crate::media::vpxenc::VpxOpts {
            vp9,
            crf: sp.crf.map(|c| c.round().clamp(0.0, 63.0) as u32),
            bitrate: sp.bv,
            maxrate: rate("maxrate")?,
            minrate: rate("minrate")?,
            bufsize: rate("bufsize")?,
            deadline: match sp.enc_opt("deadline", "v").or(sp.enc_opt("quality", "v")).unwrap_or("good") {
                d if matches!(d, "best" | "good" | "realtime") || d.parse::<u64>().is_ok() => d.to_string(),
                d => bail!("invalid -deadline {d} (best, good, realtime)"),
            },
            cpu_used: num("cpu-used")?.or(num("speed")?).map(|v| v as i32),
            keyint: sp.gop,
            row_mt: num("row-mt")?.map(|v| v != 0),
            tile_columns: num("tile-columns")?.map(|v| v as i32),
            lag: num("lag-in-frames")?.map(|v| v.max(0) as u32),
            auto_alt_ref: num("auto-alt-ref")?.map(|v| v.max(0) as u32),
            threads: 0,
            qmin: num("qmin")?.map(|v| v.clamp(0, 63) as u32),
            qmax: num("qmax")?.map(|v| v.clamp(0, 63) as u32),
            lossless: num("lossless")?.map(|v| v != 0),
            aq_mode: num("aq-mode")?.filter(|v| *v >= 0).map(|v| v as i32),
            frame_parallel: num("frame-parallel")?.map(|v| v != 0),
            color: self.v_info.as_ref().map(|i| (i.matrix, i.full_range)).unwrap_or((6, false)),
        })
    }

    /// `-pix_fmt` against what this output writes: the layout to convert to (None: the
    /// output's own), a warning where FFmpeg auto-selects another one, an error where Retina
    /// cannot write it. Never ignored.
    fn out_pix(&self, info: &VInfo) -> Result<Option<OutPix>> {
        let Some(name) = self.spec.pix_fmt.as_deref() else {
            return Ok(match self.fmt {
                Fmt::Raw | Fmt::FrameMd5 | Fmt::Md5 => Some(super::pixfmt::native(info)?),
                Fmt::Nut => {
                    super::pixfmt::native(info)?;
                    None
                }
                _ => None,
            });
        };
        let vpx = matches!(self.video_kind(), Some(true));
        if name == "yuva420p" && (vpx || matches!(self.fmt, Fmt::Webm | Fmt::Nut | Fmt::Webp)) {
            return Ok(None);
        }
        let op = OutPix::parse(name)?;
        let refuse = |what: &str| -> Result<Option<OutPix>> { Err(unsupported(format!("-pix_fmt {name}: {what}"))) };
        match self.fmt {
            Fmt::Raw | Fmt::FrameMd5 | Fmt::Md5 => {
                op.check_depth(info.depth)?;
                Ok(Some(op))
            }
            Fmt::Nut => match Pix::parse(name) {
                Some(_) => Ok(Some(op)),
                None => refuse("NUT output holds yuv420p, gray, rgb24 or rgba"),
            },
            Fmt::Null => Ok(None),
            Fmt::Mp4 | Fmt::Mkv | Fmt::Webm => match op {
                OutPix::Yuv420p | OutPix::Nv12 => Ok(None),
                _ => refuse(if vpx || self.fmt == Fmt::Webm {
                    "the VP8/VP9 encoder (libvpx) writes yuv420p (and yuva420p)"
                } else {
                    "the H.264 encoder (OpenH264) writes limited-range yuv420p only"
                }),
            },
            Fmt::Image2 => {
                let jpeg = matches!(self.spec.path.rsplit('.').next().map(|e| e.to_ascii_lowercase()).as_deref(), Some("jpg" | "jpeg"))
                    || self.vcodec() == Some("mjpeg");
                if jpeg {
                    return match op {
                        OutPix::Yuv420p | OutPix::Yuvj420p => Ok(None),
                        _ => refuse("Retina writes 4:2:0 JPEG (yuvj420p) only"),
                    };
                }
                match op {
                    OutPix::Rgb24 | OutPix::Rgba | OutPix::Gray => Ok(Some(op)),
                    OutPix::Yuva420p => Ok(Some(OutPix::Rgba)),
                    OutPix::Yuv420p | OutPix::Yuvj420p | OutPix::Yuv444p | OutPix::Nv12 => {
                        // FFmpeg's png encoder takes RGB: it converts and says so.
                        if self.level >= WARNING {
                            eprintln!("Incompatible pixel format '{name}' for codec 'png', auto-selecting format 'rgb24'");
                        }
                        Ok(Some(OutPix::Rgb24))
                    }
                    OutPix::Yuv420p10le => refuse("FFmpeg writes 16-bit PNG (rgb48be) for it; Retina writes 8-bit PNG only"),
                }
            }
            Fmt::Webp => match op {
                OutPix::Yuv420p => Ok(None),
                _ => refuse("the WebP encoder (libwebp) writes yuv420p only"),
            },
            Fmt::Gif => refuse("Retina's GIF encoder picks its own palette (FFmpeg's would write pal8, rgb8 or gray)"),
            _ => Ok(None),
        }
    }

    /// Whether the video goes to a VP8/VP9 encoder (Some(true)), another encoder (Some(false)).
    fn video_kind(&self) -> Option<bool> {
        match self.fmt {
            Fmt::Webm => Some(true),
            Fmt::Mkv => Some(self.vcodec().is_some_and(|c| c.contains("vp"))),
            Fmt::Mp4 => Some(false),
            _ => None,
        }
    }

    /// `-aspect`, `-colorspace`, `-color_range`, `-color_primaries`, `-color_trc` and the colours
    /// of `-x264-params`: the pictures' new description, and how they are converted to it.
    fn apply_color_and_aspect(&mut self, info: &mut VInfo) -> Result<()> {
        if let Some(a) = &self.spec.aspect {
            info.sar = options::sar_for(options::aspect(a)?, info.w, info.h);
        }
        let get = |n: &str| self.spec.enc_opt(n, "v").map(String::from);
        let (from, mut to) = ((info.matrix, info.full_range), (info.matrix, info.full_range));
        if let Some(m) = get("colorspace") {
            to.0 = options::matrix(&m)? as u32;
        }
        if let Some(r) = get("color_range") {
            to.1 = options::range(&r)?;
        }
        if from != to {
            self.recolor = Some((from, to));
            (info.matrix, info.full_range) = to;
        }
        (self.colors.primaries, self.colors.transfer) = info.prim_trc;
        if let Some(p) = get("color_primaries") {
            self.colors.primaries = Some(options::primaries(&p)?);
        }
        if let Some(t) = get("color_trc") {
            self.colors.transfer = Some(options::transfer(&t)?);
        }
        if self.encoders().video == Some(Enc::H264) {
            let pairs: Vec<(String, String)> = self
                .spec
                .enc
                .iter()
                .filter(|e| matches!(e.0.as_str(), "x264-params" | "x264opts"))
                .flat_map(|e| options::x264_pairs(&e.2))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            for (k, v) in pairs {
                match k.as_str() {
                    "colorprim" => self.colors.primaries = Some(options::primaries(&v)?),
                    "transfer" => self.colors.transfer = Some(options::transfer(&v)?),
                    "colormatrix" => self.colors.matrix = Some(options::matrix(&v)?),
                    "range" => self.colors.full = Some(options::range(&v)?),
                    "fullrange" => self.colors.full = Some(matches!(v.as_str(), "on" | "1")),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Prepare the video encoder for frames of `info`.
    pub fn start_video(&mut self, info: &VInfo) -> Result<()> {
        let mut info = info.clone();
        self.apply_color_and_aspect(&mut info)?;
        self.forcer = self.spec.enc_opt("force_key_frames", "v").map(KeyForcer::parse).transpose()?;
        let info = &info;
        self.v_info = Some(info.clone());
        // Sizes the formats store in fewer bits than a picture may have.
        let jpeg = self.fmt == Fmt::Image2 && matches!(self.spec.path.rsplit('.').next().map(str::to_ascii_lowercase).as_deref(), Some("jpg" | "jpeg"))
            || self.vcodec().is_some_and(|c| matches!(c, "mjpeg" | "jpeg"));
        let (name, most) = match self.fmt {
            Fmt::Gif => ("GIF", 65_535),
            Fmt::Webp => ("WebP", 16_383),
            _ if jpeg => ("JPEG", 65_500),
            _ => ("", usize::MAX),
        };
        if info.w.max(info.h) > most {
            bail!("{name} pictures are at most {most}x{most}, not {}x{}", info.w, info.h);
        }
        self.pix = self.out_pix(info)?;
        let fps = if info.fps.num > 0 { info.fps.f() } else { 25.0 };
        self.video = Some(match self.fmt {
            Fmt::Mp4 => VideoEnc::H264(self.h264_writer(info, fps)?, info.fps.num == 0),
            Fmt::Webm | Fmt::Mkv if self.fmt == Fmt::Webm || self.vcodec().is_some_and(|c| c.contains("vp")) => {
                let vp9 = !matches!(self.vcodec(), Some("libvpx" | "vp8"));
                let o = self.vpx_opts(vp9)?;
                // The frame period as the time base, as FFmpeg gives libvpx (its real-time rate
                // control reads the frame rate from it); milliseconds for a variable rate, and for
                // pictures that keep their own times (-fps_mode passthrough).
                let tb = match (i32::try_from(info.fps.den), i32::try_from(info.fps.num)) {
                    (Ok(d), Ok(n)) if info.fps.num > 0 && info.fps.den > 0 && !matches!(self.spec.fps_mode.as_deref(), Some("passthrough" | "0")) => (d, n),
                    _ => (1, 1000),
                };
                let e = crate::media::vpxenc::VpxEnc::new(info.w, info.h, tb, &o)?;
                // -pix_fmt yuva420p: the alpha plane goes through a second encoder with the
                // same settings, as libvpx's FFmpeg wrapper does (WebM BlockAdditions).
                // FFmpeg's choice too for pictures that come with an alpha channel.
                let alpha = if self.spec.pix_fmt.as_deref().map_or(info.pix == Pix::Rgba, |p| p == "yuva420p") {
                    Some((Box::new(crate::media::vpxenc::VpxEnc::new(info.w, info.h, tb, &o)?), vec![]))
                } else {
                    None
                };
                VideoEnc::Vpx(Box::new(e), vec![], vp9, tb, alpha)
            }
            Fmt::Mkv => VideoEnc::H264Mkv(self.h264_writer(info, fps)?, vec![]),
            Fmt::Image2 => {
                let pattern = is_pattern(&self.spec.path).then(|| self.spec.path.clone());
                // -q:v 1..31: the mjpeg qscale, which picks the quantiser (see `mjpeg_table`).
                let jpeg_q = ImgEnc {
                    jpeg_q: self.spec.qv.unwrap_or(4.0).round().clamp(1.0, 31.0) as u8,
                    // -compression_level 0..9: zlib's level, Paeth-filtered rows (FFmpeg's png).
                    png_level: self.spec.enc_opt("compression_level", "v").and_then(|v| v.parse::<i64>().ok()).filter(|l| *l >= 0).map(|l| l.min(9) as u32),
                };
                // A pipe, and the formats that put the pictures one after another in a file.
                let joined = stage::direct(&self.spec.path) || matches!(self.spec.format.as_deref(), Some("image2pipe" | "mjpeg"));
                let stream = if pattern.is_none() && joined { Some(self.open_stream()?) } else { None };
                VideoEnc::Images { n: self.spec.start_number.unwrap_or(1).max(0) as u64, pattern, jpeg_q, pool: ImagePool::default(), stream }
            }
            Fmt::Gif => {
                let f = std::fs::File::create(&self.path).with_context(|| format!("{}: cannot create", self.path.display()))?;
                let mut e = gif::Encoder::new(std::io::BufWriter::new(f), info.w as u16, info.h as u16, &[])?;
                let rep = match self.spec.loop_out {
                    Some(-1) => None,
                    None | Some(0) => Some(gif::Repeat::Infinite),
                    Some(n) => Some(gif::Repeat::Finite(u16::try_from(n).map_err(|_| anyhow!("invalid GIF -loop {n} (expected -1 to 65535)"))?)),
                };
                if let Some(r) = rep {
                    e.set_repeat(r)?;
                }
                VideoEnc::Gif(e, None)
            }
            Fmt::Webp => {
                let num = |n: &str, d: f64, max: f64| -> Result<f64> {
                    self.spec
                        .enc_opt(n, "v")
                        .map_or(Ok(d), |v| v.parse::<f64>().ok().filter(|x| (0.0..=max).contains(x)).ok_or_else(|| anyhow!("invalid -{n} {v} (0 to {max})")))
                };
                let quality = num("quality", self.spec.qv.unwrap_or(75.0).clamp(0.0, 100.0), 100.0)?;
                let n = self.spec.loop_out.unwrap_or(1);
                let loops = u16::try_from(n).map_err(|_| anyhow!("invalid WebP -loop {n} (expected 0 to 65535)"))?;
                let w = crate::edit::WebpAnim::with(
                    info.w,
                    info.h,
                    quality as f32,
                    num("lossless", 0.0, 1.0)? != 0.0,
                    num("compression_level", 4.0, 6.0)? as i32,
                    i32::from(loops),
                )?;
                VideoEnc::Webp(w)
            }
            Fmt::Raw => {
                let pix = self.pix.unwrap_or(OutPix::Yuv420p);
                VideoEnc::Raw(self.open_stream()?, pix)
            }
            Fmt::Nut => {
                // No -pix_fmt: the frames' own format, as FFmpeg's rawvideo keeps it (yuva420p for a
                // VP8/VP9 decoded with its alpha: what render engines probe for).
                let yuva = info.yuva && info.pix == Pix::Rgba;
                let name = match self.spec.pix_fmt.as_deref() {
                    Some(p) => p.to_string(),
                    None if yuva => "yuva420p".into(),
                    None => info.pix.name().to_string(),
                };
                let pix = if name == "yuva420p" {
                    Pix::Rgba
                } else {
                    Pix::parse(&name).ok_or_else(|| unsupported(format!("rawvideo pixel format '{name}' is not supported")))?
                };
                let w = crate::media::nut::NutWriter::new(
                    self.open_stream()?,
                    info.w as u32,
                    info.h as u32,
                    &name,
                    (info.tb.num.max(1) as u64, info.tb.den.max(1) as u64),
                )
                .map_err(|e| unsupported(format!("{e:#}")))?;
                VideoEnc::Nut(Some(w), pix, name == "yuva420p")
            }
            Fmt::FrameMd5 | Fmt::Md5 => {
                self.open_md5()?;
                VideoEnc::Null
            }
            _ => VideoEnc::Null,
        });
        Ok(())
    }

    fn open_md5(&mut self) -> Result<()> {
        if self.md5.is_none() {
            self.md5 = Some(self.open_stream()?);
            if self.fmt == Fmt::FrameMd5 {
                let m = self.md5.as_mut().unwrap();
                writeln!(m, "#format: frame checksums")?;
                writeln!(m, "#version: 2")?;
                writeln!(m, "#hash: MD5")?;
                writeln!(m, "#software: retina {}", env!("CARGO_PKG_VERSION"))?;
                if let Some(v) = &self.v_info {
                    let tb = if v.fps.num > 0 { v.fps.inv() } else { v.tb };
                    writeln!(m, "#tb 0: {}/{}", tb.num, tb.den)?;
                    writeln!(m, "#media_type 0: video")?;
                    writeln!(m, "#codec_id 0: rawvideo")?;
                    writeln!(m, "#dimensions 0: {}x{}", v.w, v.h)?;
                    writeln!(m, "#sar 0: {}/{}", v.sar.num.max(1), v.sar.den.max(1))?;
                }
                writeln!(m, "#stream#, dts,        pts, duration,     size, hash")?;
            }
        }
        Ok(())
    }

    /// Dynamic loudnorm runs above the AAC encoder's maximum rate. An
    /// explicit -ar is preserved so unsupported requests still fail.
    pub fn encoded_rate(&self, rate: u32) -> u32 {
        if matches!(self.audio_kind, Audio::Aac(_)) && self.spec.ar.is_none() {
            rate.min(super::aac::MAX_RATE)
        } else {
            rate
        }
    }

    pub fn start_audio(&mut self, info: &AInfo) -> Result<()> {
        self.a_info = Some(info.clone());
        self.pcm = Some(Pcm { rate: info.rate, channels: info.channels, channel_mask: 0, samples: vec![], codec: String::new() });
        if matches!(self.fmt, Fmt::FrameMd5 | Fmt::Md5) {
            self.open_md5()?;
        }
        Ok(())
    }

    pub fn video_frame(&mut self, f: VFrame) -> Result<()> {
        let info = self.v_info.clone().ok_or_else(|| anyhow!("video encoder not started"))?;
        let (w, h) = (f.img.w(), f.img.h());
        if (w, h) != (info.w, info.h) && self.fmt != Fmt::Null {
            return Err(unsupported(format!(
                "a picture of {w}x{h} after pictures of {}x{}, which FFmpeg scales to the first size: add -vf scale={}:{}",
                info.w, info.h, info.w, info.h
            )));
        }
        self.v_frames += 1;
        let first = *self.first_v_pts.get_or_insert(f.pts);
        let t = f.pts as f64 * info.tb.f();
        let mut f = f;
        if let (Some((from, to)), Img::Yuv(y)) = (self.recolor, &f.img) {
            // RGB pictures only change their description: they are converted to it below.
            f.img = Img::Yuv(super::filters::video::recolor(y, from, to));
        }
        let key = match self.forcer.as_mut() {
            Some(k) => k.next((f.pts - first) as f64 * info.tb.f(), f.key)?,
            None => false,
        };
        match self.video.as_mut().unwrap() {
            VideoEnc::H264(w, _) | VideoEnc::H264Mkv(w, _) if key => w.force_key()?,
            VideoEnc::Vpx(e, _, _, _, a) if key => {
                e.force_key();
                if let Some((ae, _)) = a {
                    ae.force_key();
                }
            }
            _ => {}
        }
        match self.video.as_mut().unwrap() {
            VideoEnc::H264(w, _vfr) => {
                let y = super::filters::to_yuv(&f.img, info.full_range, info.matrix);
                // Times must increase: a repeated timestamp moves on by a hair.
                w.push_at(&y, t.max(0.0) + 1e-9 * self.v_frames as f64)?;
            }
            VideoEnc::Vpx(e, pk, _, tb, alpha) => {
                let y = super::filters::to_yuv(&f.img, info.full_range, info.matrix);
                let a_plane = alpha.as_ref().map(|_| alpha_plane(&f.img));
                let unit = tb.0 as f64 / tb.1 as f64;
                let ts = (t / unit).round() as i64;
                let dur = ((f.dur as f64 * info.tb.f()) / unit).round().max(1.0) as i64;
                // Times must increase: a repeated tick moves on by one.
                let ts = if self.v_frames == 1 { ts } else { ts.max(self.last_ms + 1) };
                self.last_ms = ts;
                e.push(&y, ts, dur)?;
                pk.extend(e.take());
                if let (Some((ae, apk)), Some(a)) = (alpha.as_mut(), a_plane) {
                    ae.push(&a, ts, dur)?;
                    apk.extend(ae.take());
                }
            }
            VideoEnc::H264Mkv(w, ts) => {
                let y = super::filters::to_yuv(&f.img, info.full_range, info.matrix);
                let t = t.max(0.0).max(ts.last().map_or(0.0, |l| l + 0.001));
                w.push_at(&y, t)?;
                ts.push(t);
            }
            VideoEnc::Images { n, pattern, jpeg_q, pool, stream } => {
                let jq = *jpeg_q;
                // What -c:v says, else the name's ending; FFmpeg's pipes are mjpeg by default.
                let asked = match self.spec.codec(Media::Video) {
                    Some(c @ ("png" | "bmp" | "ppm")) => Some(c),
                    Some("mjpeg" | "jpeg") => Some("jpg"),
                    _ => None,
                };
                let mut f = f;
                if let Some(p) = self.pix {
                    let base = match p {
                        OutPix::Rgba => Pix::Rgba,
                        OutPix::Gray => Pix::Gray,
                        _ => Pix::Rgb24,
                    };
                    super::filters::convert(&mut f, base, info.full_range, info.matrix);
                }
                *n += 1;
                match (pattern, stream) {
                    (Some(p), _) => {
                        let path = expand(p, *n - 1).unwrap_or_else(|| p.clone());
                        if stage::direct(&path) {
                            bail!("{path}: numbered pictures need regular files");
                        }
                        stage::reserve(&path)?;
                        let s = Staged::new(path)?;
                        pool.write(s.path().to_path_buf(), asked, f.img, info, jq)?;
                        self.staged.push(s);
                    }
                    (None, Some(w)) => {
                        let kind = asked.unwrap_or("jpg");
                        let data = encode_image(kind, &f.img, &info, jq)?;
                        w.write_all(&data)?;
                        self.bytes += data.len() as u64;
                    }
                    (None, None) => {
                        // FFmpeg stops here too; its file holds the first picture.
                        if self.v_frames > 1 && !self.spec.update {
                            bail!(
                                "{}: the output has more than one picture and its name has no number: use a pattern such as %03d, -frames:v 1 for the first one, or -update 1 for the last",
                                self.spec.path
                            );
                        }
                        write_image(&self.path, asked, &f.img, &info, jq)?
                    }
                }
            }
            VideoEnc::Gif(e, pending) => {
                // paletteuse's transparent pixels stay so (FFmpeg flattens other pictures too).
                let rgb = match &f.img {
                    Img::Packed { pix: Pix::Rgba, data, .. } if info.named.is_some_and(|n| n.0 == "pal8") => data.clone(),
                    img => super::filters::to_rgb(img, info.full_range, info.matrix),
                };
                if let Some((prev, pt)) = pending.take() {
                    // Times rounded to centiseconds, then differenced (FFmpeg's gif muxer runs in a
                    // 1/100 time base): 30 fps gives 3, 4, 3 cs and keeps the clip's length; a
                    // delay rounded on its own would be 3 cs every frame, 10% fast.
                    let cs = |p: i64| (p as f64 * info.tb.f() * 100.0).round();
                    let delay = (cs(f.pts) - cs(pt)).max(2.0) as u16;
                    gif_write(e, &prev, info.w, info.h, delay)?;
                }
                *pending = Some((rgb, f.pts));
            }
            VideoEnc::Webp(e) => {
                // A picture with transparency keeps it.
                let (data, alpha) = match &f.img {
                    Img::Packed { pix: Pix::Rgba, data, .. } => (data.clone(), true),
                    img => (super::filters::to_rgb(img, info.full_range, info.matrix), false),
                };
                e.add(&data, alpha, (((f.pts - first) as f64 * info.tb.f()) * 1000.0).round() as i32)?;
            }
            VideoEnc::Nut(w, pix, yuva) => {
                let mut f = f;
                super::filters::convert(&mut f, *pix, info.full_range, info.matrix);
                let mut data = vec![];
                match &f.img {
                    Img::Packed { data: d, w: pw, h: ph, .. } if *yuva => {
                        let rgb: Vec<u8> = d.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
                        let y = super::scale::rgb_to_yuv(&rgb, *pw, *ph, info.full_range, info.matrix);
                        data.extend_from_slice(&y.y);
                        data.extend_from_slice(&y.u);
                        data.extend_from_slice(&y.v);
                        data.extend(d.chunks_exact(4).map(|p| p[3]));
                    }
                    Img::Yuv(y) => {
                        data.extend_from_slice(&y.y);
                        data.extend_from_slice(&y.u);
                        data.extend_from_slice(&y.v);
                    }
                    Img::Packed { data: d, .. } => data.extend_from_slice(d),
                }
                if let Some(w) = w.as_mut() {
                    w.frame(f.pts.max(0), &data)?; // a late first picture stays late
                }
            }
            VideoEnc::Raw(w, pix) => {
                w.write_all(&super::pixfmt::bytes(&f.img, *pix, info.full_range, info.matrix))?;
            }
            VideoEnc::Null => {
                let pix = self.pix;
                if let Some(m) = self.md5.as_mut() {
                    let mut h = md5::Md5::default();
                    use md5::Digest;
                    let size = match pix {
                        Some(p) => {
                            let b = super::pixfmt::bytes(&f.img, p, info.full_range, info.matrix);
                            h.update(&b);
                            if self.fmt == Fmt::Md5 {
                                self.whole.update(&b);
                            }
                            b.len()
                        }
                        None => {
                            let y = super::filters::to_yuv(&f.img, info.full_range, info.matrix);
                            h.update(&y.y);
                            h.update(&y.u);
                            h.update(&y.v);
                            if self.fmt == Fmt::Md5 {
                                [&y.y, &y.u, &y.v].into_iter().for_each(|p| self.whole.update(p));
                            }
                            y.y.len() + y.u.len() + y.v.len()
                        }
                    };
                    let d = h.finalize();
                    if self.fmt == Fmt::FrameMd5 {
                        // Timestamps in the encoder's time base, 1/frame rate.
                        let (ts, dur) =
                            if info.fps.num > 0 { (((f.pts as f64 * info.tb.f()) * info.fps.f()).round() as i64, 1) } else { (f.pts, f.dur.max(1)) };
                        writeln!(m, "0, {ts:>10}, {ts:>10}, {dur:>8}, {size:>8}, {d:x}")?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn audio_frame(&mut self, a: AFrame) -> Result<()> {
        if self.first_a_t.is_none() {
            self.first_a_t = self.a_info.as_ref().map(|i| a.pts as f64 * i.tb.f());
        }
        self.a_samples += a.samples() as u64;
        if let Some(p) = self.pcm.as_mut() {
            if !matches!(self.fmt, Fmt::Null) {
                p.samples.extend_from_slice(&a.data);
            }
        }
        Ok(())
    }

    /// Write the file and return its size in bytes.
    pub fn finish(&mut self) -> Result<u64> {
        if let Some(VideoEnc::Images { pool, stream, .. }) = self.video.as_mut() {
            pool.wait()?;
            if let Some(w) = stream {
                w.flush()?;
            }
        }
        let mut pcm = self.pcm.take();
        if let Some(p) = pcm.as_mut().filter(|p| p.rate != self.encoded_rate(p.rate) && p.channels <= 2) {
            *p = crate::media::audio::resample(p, self.encoded_rate(p.rate))?;
            self.a_samples = p.frames() as u64;
        }
        if self.fmt != Fmt::Null && self.v_frames == 0 && self.a_samples == 0 {
            bail!("{}: output is empty, no frames or samples were encoded", self.spec.path);
        }
        match self.video.take() {
            Some(VideoEnc::H264(mut w, _)) => {
                if w.frames() == 0 {
                    bail!("Output file is empty, nothing was encoded");
                }
                if let Some(budget) = self.fs_video_budget() {
                    self.v_frames = self.v_frames.saturating_sub(w.keep_within(budget));
                }
                // Both tracks keep their times on the output timeline: the video writer puts an
                // empty edit before a late first picture, and the audio gets one before a late
                // first sample (samples before 0 are cut).
                let mut late = 0.0;
                if let (Some(p), Some(at)) = (pcm.as_mut(), self.first_a_t) {
                    let off = at;
                    let n = (off.abs() * p.rate as f64).round() as usize * p.channels.max(1);
                    if off > 0.0005 && n > 0 {
                        // A late start is an empty edit, as FFmpeg writes it (no silence added).
                        late = off;
                    } else if off < -0.0005 && n > 0 {
                        p.samples.drain(..n.min(p.samples.len()));
                    }
                }
                // -t / -to are applied before the encoder (atrim, and whole frames past -t in
                // `deliver`), as FFmpeg applies them; -shortest ends the audio with the video.
                let limit = match (self.audio_end, self.first_v_pts, self.v_info.as_ref()) {
                    (Some(end), Some(vp), Some(vi)) => Some(end - vp as f64 * vi.tb.f()),
                    _ => None,
                };
                if let (Some(p), Some(t)) = (pcm.as_mut(), limit) {
                    let max = ((t - late).max(0.0) * p.rate as f64).round() as usize * p.channels.max(1);
                    p.samples.truncate(max);
                }
                let mut extra = match (&pcm, &self.audio_kind) {
                    (Some(p), _) if p.samples.is_empty() => vec![],
                    (Some(p), Audio::Opus(br)) => vec![crate::media::audio::opus_track_with(p, *br as i32, &self.opus_opts()?)?],
                    (Some(p), Audio::Aac(br)) => vec![super::aac::track(p, *br)?],
                    (Some(p), Audio::Flac) => {
                        let ints = crate::media::flac::quantize(&p.samples, 16);
                        vec![crate::media::flac::track(&ints, p.channels, p.rate, 16, crate::media::mux::ticks(p.duration_s()))?]
                    }
                    (Some(_), Audio::Pcm16) => return Err(unsupported("PCM audio in MP4 is not supported; use -c:a flac or libopus")),
                    _ => vec![],
                };
                if late > 0.0 {
                    let rate = pcm.as_ref().map(|p| p.rate).unwrap_or(48_000);
                    extra = extra.into_iter().map(|t| late_start(t, late, rate)).collect();
                }
                let mut tracks = vec![w.into_track()?];
                tracks.extend(extra);
                // -c:a copy: the source's audio track, packet for packet.
                let mut src = None;
                if let (Audio::Copy, Some(p)) = (&self.audio_kind, &self.copy_audio) {
                    match crate::edit::audio_copy(p, self.copy_window)? {
                        Some((t, m)) => {
                            tracks.push(t);
                            src = Some(m);
                        }
                        None => return Err(unsupported(format!("{}: its audio cannot be copied into MP4 as it is; re-encode it (-c:a aac)", p.display()))),
                    }
                }
                let inputs: Vec<&crate::media::mp4::Mp4> = src.iter().collect();
                let n = crate::media::mux::write_with_meta(&self.path, &tracks, &inputs, &self.spec.metadata, self.mdta())?;
                self.bytes = n;
            }
            Some(VideoEnc::Vpx(e, mut pk, vp9, tb, alpha)) => {
                pk.extend(e.finish()?);
                self.fs_trim_packets(&mut pk);
                // The alpha frames, by timestamp (each encoder makes one packet per frame).
                let mut adds: std::collections::HashMap<i64, Vec<u8>> = Default::default();
                if let Some((ae, mut apk)) = alpha {
                    apk.extend(ae.finish()?);
                    for p in apk {
                        adds.insert(p.pts, p.data);
                    }
                }
                if pk.is_empty() {
                    bail!("Output file is empty, nothing was encoded");
                }
                let info = self.v_info.clone().unwrap();
                let blocks: Vec<crate::media::mkvmux::Block> = pk
                    .into_iter()
                    .map(|p| crate::media::mkvmux::Block {
                        track: 1,
                        ms: (p.pts as f64 * tb.0 as f64 * 1000.0 / tb.1 as f64).round() as i64,
                        key: p.key,
                        additional: adds.remove(&p.pts),
                        data: p.data,
                        discard_ns: 0,
                    })
                    .collect();
                let codec = if vp9 { crate::media::mkvmux::VCodec::Vp9 } else { crate::media::mkvmux::VCodec::Vp8 };
                self.bytes = self.write_mkv(codec, &info, blocks, pcm.take())?;
            }
            Some(VideoEnc::H264Mkv(mut w, ts)) => {
                if w.frames() == 0 {
                    bail!("Output file is empty, nothing was encoded");
                }
                if let Some(budget) = self.fs_video_budget() {
                    self.v_frames = self.v_frames.saturating_sub(w.keep_within(budget));
                }
                let info = self.v_info.clone().unwrap();
                let (sps, pps, samples) = w.into_parts()?;
                let t0 = ts.first().copied().unwrap_or(0.0);
                let first = self.first_v_pts.map(|p| p as f64 * info.tb.f()).unwrap_or(0.0);
                let blocks = samples
                    .into_iter()
                    .zip(&ts)
                    .map(|(s, t)| crate::media::mkvmux::Block {
                        track: 1,
                        ms: ((t - t0 + first) * 1000.0).round() as i64,
                        key: s.sync,
                        data: match s.src {
                            crate::media::mux::Src::Mem(d) => d,
                            crate::media::mux::Src::File(..) => vec![],
                        },
                        discard_ns: 0,
                        additional: None,
                    })
                    .collect();
                self.bytes = self.write_mkv(crate::media::mkvmux::VCodec::H264(crate::media::mkvmux::avcc(&sps, &pps)), &info, blocks, pcm.take())?;
            }
            Some(VideoEnc::Gif(mut e, pending)) => {
                if let Some((prev, pt)) = pending {
                    let info = self.v_info.as_ref().unwrap();
                    // The last frame lasts one frame period, on the same rounded-time grid.
                    let t = pt as f64 * info.tb.f();
                    let d = if info.fps.num > 0 { (((t + 1.0 / info.fps.f()) * 100.0).round() - (t * 100.0).round()).max(2.0) as u16 } else { 4 };
                    gif_write(&mut e, &prev, info.w, info.h, d)?;
                }
                e.into_inner()?.flush()?;
            }
            Some(VideoEnc::Webp(e)) => {
                let info = self.v_info.as_ref().unwrap();
                let end = ((self.v_frames as f64) / info.fps.f().max(1e-9) * 1000.0).round() as i32;
                e.finish(end.max(1), &self.path)?;
            }
            Some(VideoEnc::Raw(mut w, _)) => w.flush()?,
            Some(VideoEnc::Nut(w, _, _)) => {
                if let Some(w) = w {
                    w.finish()?;
                }
            }
            None if matches!(self.fmt, Fmt::Webm | Fmt::Mkv) => {
                // Audio-only WebM/MKV.
                let p = pcm.take();
                if p.as_ref().is_none_or(|p| p.samples.is_empty()) {
                    bail!("Output file does not contain any stream");
                }
                self.bytes = self.write_mkv_audio_only(p)?;
            }
            Some(VideoEnc::Images { .. }) | Some(VideoEnc::Null) | None => {
                if self.fmt == Fmt::Mp4 {
                    if self.copy_video.is_some() && pcm.as_ref().is_none_or(|p| p.samples.is_empty()) {
                        bail!("No encoded audio beside the copied video: use -an -c:v copy to keep only the picture");
                    }
                    // Audio only MP4: a stream that starts late keeps its start as FFmpeg
                    // keeps it, in the edit list (see `late_start`).
                    let at = self.first_a_t.unwrap_or(0.0);
                    if let Some(p) = &pcm {
                        if !p.samples.is_empty() {
                            let t = match self.audio_kind {
                                Audio::Aac(br) => super::aac::track(p, br)?,
                                Audio::Opus(br) => crate::media::audio::opus_track_with(p, br as i32, &self.opus_opts()?)?,
                                Audio::Flac => {
                                    let ints = crate::media::flac::quantize(&p.samples, 16);
                                    crate::media::flac::track(&ints, p.channels, p.rate, 16, crate::media::mux::ticks(p.duration_s()))?
                                }
                                _ => return Err(unsupported("cannot write this audio track into MP4: use -c:a aac or libopus")),
                            };
                            let mut tracks = vec![late_start(t, at, p.rate)];
                            let source = self.copy_video.as_deref().map(crate::media::mp4::Mp4::open).transpose()?;
                            if let Some(m) = &source {
                                tracks.extend(crate::edit::whole_track(m, crate::media::mp4::Kind::Video));
                                // FFmpeg would end the picture with the sound, at a packet.
                                let end = at + p.duration_s();
                                if self.spec.shortest && self.copied_video_end()?.is_some_and(|v| end + 0.05 < v) {
                                    return Err(unsupported(format!(
                                        "-c:v copy with -shortest: the sound ends at {end:.2} s, before the picture, which is copied whole; re-encode it (-c:v libx264)"
                                    )));
                                }
                                tracks.reverse();
                            }
                            let inputs: Vec<&crate::media::mp4::Mp4> = source.iter().collect();
                            self.bytes = crate::media::mux::write_with_meta(&self.path, &tracks, &inputs, &self.spec.metadata, self.mdta())?;
                        }
                    }
                }
            }
        }
        match self.fmt {
            Fmt::Wav | Fmt::Flac | Fmt::Ogg | Fmt::Adts => {
                let p = pcm.ok_or_else(|| anyhow!("Output file does not contain any stream"))?;
                self.bytes = match (self.fmt, &self.audio_kind) {
                    (Fmt::Wav, Audio::Wav(f)) => super::audio_out::write_wav(&p, &self.path, *f, &self.spec.metadata)?,
                    (Fmt::Flac, _) => {
                        // FFmpeg's FLAC encoder: -sample_fmt s16 or a 16-bit source gives 16 bits,
                        // s32 or a float source 24.
                        let bits = match self.spec.sample_fmt.as_deref().map(|f| f.trim_end_matches('p')) {
                            Some("s16") => 16,
                            Some("s32") => 24,
                            Some(f) => bail!("Specified sample format {f} is not supported by the flac encoder (s16 or s32)"),
                            None if self.a_info.as_ref().is_some_and(|i| matches!(i.fmt, SampleFmt::S16 | SampleFmt::U8)) => 16,
                            None => 24,
                        };
                        super::audio_out::write_flac(&p, &self.path, bits, &self.spec.metadata)?
                    }
                    (Fmt::Ogg, Audio::Opus(br)) => {
                        // The stream's own tags come first; the file's fill in the others.
                        let a = &self.audio_tags;
                        let mut t: Vec<(String, String)> = [("language", &a.language), ("title", &a.title)]
                            .into_iter()
                            .filter_map(|(k, v)| v.clone().map(|v| (k.to_string(), v)))
                            .chain(a.other.iter().cloned())
                            .collect();
                        for m in &self.spec.metadata {
                            if !t.iter().any(|x| x.0.eq_ignore_ascii_case(&m.0)) {
                                t.push(m.clone());
                            }
                        }
                        super::audio_out::write_ogg_opus(&p, &self.path, *br as i32, &self.opus_opts()?, &t)?
                    }
                    (Fmt::Adts, Audio::Aac(br)) => super::aac::write_adts(&p, &self.path, *br)?,
                    _ => bail!("no audio encoder for {}", self.fmt.name()),
                };
            }
            Fmt::Md5 if self.v_info.is_none() => {
                use md5::Digest;
                let mut b = vec![];
                if let Some(p) = &pcm {
                    super::audio_out::write_raw(p, &mut b, super::audio_out::PcmFmt::S16)?;
                }
                self.whole.update(&b);
            }
            Fmt::Raw if self.v_info.is_none() => {
                if let Some(p) = pcm {
                    let mut out = self.open_stream()?;
                    let f = self.spec.format.as_deref().and_then(super::audio_out::raw_pcm).unwrap_or(super::audio_out::PcmFmt::S16);
                    super::audio_out::write_raw(&p, &mut out, f)?;
                    out.flush()?;
                }
            }
            _ => {}
        }
        if let Some(mut m) = self.md5.take() {
            if self.fmt == Fmt::Md5 {
                use md5::Digest;
                writeln!(m, "MD5={:x}", std::mem::take(&mut self.whole).finalize())?;
            }
            m.flush()?;
        }
        if self.bytes == 0 {
            // The image workers have finished. Count this job's concrete files, never the pattern.
            for file in &self.staged {
                self.bytes += std::fs::metadata(file.path())?.len();
            }
        }
        Ok(self.bytes)
    }
}

impl OutFile {
    /// Opus blocks for WebM/MKV, shifted by the audio's start against the video (seconds).
    fn opus_blocks(&self, mut p: crate::media::audio::Pcm, offset: f64) -> Result<(crate::media::mkvmux::ATrack, Vec<crate::media::mkvmux::Block>)> {
        let br = match self.audio_kind {
            Audio::Opus(b) => b as i32,
            _ => 128_000,
        };
        let mut late = 0.0;
        if offset < -0.0005 {
            let n = ((-offset) * p.rate as f64).round() as usize * p.channels.max(1);
            p.samples.drain(..n.min(p.samples.len()));
        } else if offset > 0.0005 {
            late = offset;
        }
        let t = crate::media::audio::opus_track_with(&p, br, &self.opus_opts()?)?;
        let preskip = t.edits.first().map(|e| e.1.max(0) as u16).unwrap_or(312);
        let ch = p.channels.clamp(1, 2) as u16;
        let mut pos = 0u64;
        let mut blocks = vec![];
        // Samples coded past the end (the last frame's padding), dropped by DiscardPadding.
        let coded: u64 = t.samples.iter().map(|s| s.duration as u64).sum();
        let real = (p.frames() as f64 * 48_000.0 / p.rate.max(1) as f64).round() as u64;
        let pad = coded.saturating_sub(real + preskip as u64);
        let n = t.samples.len();
        for (i, s) in t.samples.into_iter().enumerate() {
            let ms = (late * 1000.0 + pos as f64 * 1000.0 / 48_000.0).round() as i64;
            pos += s.duration as u64;
            if let crate::media::mux::Src::Mem(d) = s.src {
                let discard_ns = if i + 1 == n { (pad * 1_000_000_000 / 48_000) as i64 } else { 0 };
                blocks.push(crate::media::mkvmux::Block { track: 2, ms, key: true, data: d, discard_ns, additional: None });
            }
        }
        Ok((crate::media::mkvmux::ATrack { channels: ch, rate: p.rate, preskip, aac: None, tags: Default::default() }, blocks))
    }

    /// The audio track of a Matroska file: AAC when asked for (`-c:a aac`), Opus otherwise.
    fn audio_blocks(&self, p: crate::media::audio::Pcm, offset: f64) -> Result<(crate::media::mkvmux::ATrack, Vec<crate::media::mkvmux::Block>)> {
        let (mut t, b) = match self.audio_kind {
            Audio::Aac(br) => aac_blocks(p, offset, br),
            _ => self.opus_blocks(p, offset),
        }?;
        t.tags = self.audio_tags.clone();
        Ok((t, b))
    }

    fn write_mkv(
        &mut self,
        codec: crate::media::mkvmux::VCodec,
        info: &VInfo,
        mut blocks: Vec<crate::media::mkvmux::Block>,
        pcm: Option<crate::media::audio::Pcm>,
    ) -> Result<u64> {
        // Times on the output timeline, as in MP4 (a late first picture stays late).
        for b in blocks.iter_mut() {
            b.ms = b.ms.max(0);
        }
        let alpha = blocks.iter().any(|b| b.additional.is_some());
        let mut atrack = None;
        if let (Some(p), Some(at)) = (pcm.filter(|p| !p.samples.is_empty()), self.first_a_t) {
            let (a, ab) = self.audio_blocks(p, at)?;
            atrack = Some(a);
            blocks.extend(ab);
        }
        // As FFmpeg writes it: the aspect ratio in Matroska, pixels in WebM.
        let display = (info.sar.num > 0 && info.sar.num != info.sar.den).then(|| {
            if self.fmt == Fmt::Webm {
                (((info.w as i64 * info.sar.num + info.sar.den / 2) / info.sar.den.max(1)).max(1) as u32, info.h as u32)
            } else {
                let q = Q::new(info.w as i64 * info.sar.num, info.h as i64 * info.sar.den).reduce();
                (q.num as u32, q.den as u32)
            }
        });
        let default_ns = (info.fps.num > 0).then(|| (1e9 / info.fps.f()).round() as u64);
        let v = crate::media::mkvmux::VTrack {
            codec,
            width: info.w as u32,
            height: info.h as u32,
            display,
            color: Some((self.colors.matrix.map_or(info.matrix, u32::from), self.colors.full.unwrap_or(info.full_range))),
            prim_trc: (self.colors.primaries, self.colors.transfer),
            default_ns,
            alpha,
            tags: self.video_tags.clone(),
        };
        crate::media::mkvmux::write(&self.path, self.fmt == Fmt::Webm, Some(&v), atrack.as_ref(), blocks, &self.spec.metadata)
    }

    fn write_mkv_audio_only(&mut self, pcm: Option<crate::media::audio::Pcm>) -> Result<u64> {
        let p = pcm.ok_or_else(|| anyhow!("Output file does not contain any stream"))?;
        let (a, blocks) = self.audio_blocks(p, 0.0)?;
        crate::media::mkvmux::write(&self.path, self.fmt == Fmt::Webm, None, Some(&a), blocks, &self.spec.metadata)
    }
}

/// AAC blocks for Matroska as FFmpeg's muxer writes them: one block per 1024-sample frame from
/// time 0, the first holding the priming, which CodecDelay tells the reader to skip.
fn aac_blocks(mut p: crate::media::audio::Pcm, offset: f64, br: u32) -> Result<(crate::media::mkvmux::ATrack, Vec<crate::media::mkvmux::Block>)> {
    let mut late = 0.0;
    if offset < -0.0005 {
        let n = ((-offset) * p.rate as f64).round() as usize * p.channels.max(1);
        p.samples.drain(..n.min(p.samples.len()));
    } else if offset > 0.0005 {
        late = offset;
    }
    let frames = super::aac::encode(&p, br, false)?;
    let rate = p.rate.max(1) as f64;
    let blocks = frames
        .into_iter()
        .enumerate()
        .map(|(i, data)| {
            let ms = (late * 1000.0 + i as f64 * 1024.0 * 1000.0 / rate).round() as i64;
            crate::media::mkvmux::Block { track: 2, ms, key: true, data, discard_ns: 0, additional: None }
        })
        .collect();
    let a = crate::media::mkvmux::ATrack {
        channels: p.channels.clamp(1, 2) as u16,
        rate: p.rate,
        preskip: 1024,
        aac: Some(super::aac::asc(p.rate, p.channels).to_vec()),
        tags: Default::default(),
    };
    Ok((a, blocks))
}

fn gif_write<W: Write>(e: &mut gif::Encoder<W>, rgb: &[u8], w: usize, h: usize, delay: u16) -> Result<()> {
    if rgb.len() == w * h * 4 && w * h > 0 {
        return gif_write_clear(e, rgb, w, h, delay);
    }
    // A frame of 256 colours or fewer (paletteuse's output) keeps them exactly; others are
    // quantised here.
    let mut index: std::collections::HashMap<[u8; 3], u8> = Default::default();
    let mut pal = vec![];
    let mut px = Vec::with_capacity(w * h);
    for p in rgb.chunks_exact(3) {
        let c = [p[0], p[1], p[2]];
        let n = index.len();
        let k = *index.entry(c).or_insert_with(|| {
            pal.extend_from_slice(&c);
            n.min(255) as u8
        });
        if index.len() > 256 {
            break;
        }
        px.push(k);
    }
    let mut f = if index.len() <= 256 {
        gif::Frame::from_palette_pixels(w as u16, h as u16, px, pal, None)
    } else {
        gif::Frame::from_rgb_speed(w as u16, h as u16, rgb, 10)
    };
    f.delay = delay;
    e.write_frame(&f)?;
    Ok(())
}

/// A picture of at most 255 colours with fully transparent pixels (RGBA, paletteuse's output):
/// the transparent entry is the last of its palette, and the picture is cleared before the next.
fn gif_write_clear<W: Write>(e: &mut gif::Encoder<W>, rgba: &[u8], w: usize, h: usize, delay: u16) -> Result<()> {
    let mut index: std::collections::HashMap<[u8; 3], u8> = Default::default();
    let mut pal = vec![];
    let px: Vec<Option<u8>> = rgba
        .chunks_exact(4)
        .map(|p| {
            (p[3] >= 128).then(|| {
                let (c, n) = ([p[0], p[1], p[2]], index.len());
                *index.entry(c).or_insert_with(|| {
                    pal.extend_from_slice(&c);
                    n.min(254) as u8
                })
            })
        })
        .collect();
    if index.len() > 255 {
        bail!("GIF: a transparent picture of more than 255 colours (use palettegen's reserve_transparent)");
    }
    let clear = index.len() as u8;
    pal.extend_from_slice(&[0; 3]);
    let px = px.into_iter().map(|p| p.unwrap_or(clear)).collect::<Vec<u8>>();
    let mut f = gif::Frame::from_palette_pixels(w as u16, h as u16, px, pal, Some(clear));
    f.delay = delay;
    f.dispose = gif::DisposalMethod::Background;
    e.write_frame(&f)?;
    Ok(())
}

/// The alpha encoder of a VP8/VP9 output with `-pix_fmt yuva420p`, and its packets.
type AlphaEnc = (Box<crate::media::vpxenc::VpxEnc>, Vec<crate::media::vpxenc::Packet>);

/// A picture's alpha as a 4:2:0 frame (luma = alpha, neutral chroma), full range as libvpx's
/// alpha plane is coded; opaque for a picture without alpha.
fn alpha_plane(img: &Img) -> crate::media::frame::Yuv {
    let (w, h) = (img.w(), img.h());
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let y = match img {
        Img::Packed { pix: Pix::Rgba, data, .. } => data.chunks_exact(4).map(|p| p[3]).collect(),
        _ => vec![255u8; w * h],
    };
    crate::media::frame::Yuv { w, h, y, u: vec![128; cw * ch], v: vec![128; cw * ch] }
}

/// Interleaved full-range YCbCr (each chroma sample repeated over its 2x2 block) from 4:2:0.
/// A 4:2:0 picture handed to the JPEG encoder row by row, widened to the full range JPEG uses
/// and its chroma repeated over each pair of columns (as `ycbcr_full` lays it out), without an
/// interleaved full-size copy.
struct PlanarJpeg<'a> {
    y: &'a crate::media::frame::Yuv,
    ly: [u8; 256],
    lc: [u8; 256],
}

impl<'a> PlanarJpeg<'a> {
    fn new(y: &'a crate::media::frame::Yuv, full: bool) -> Self {
        let (ly, lc) = full_range_luts(full);
        PlanarJpeg { y, ly, lc }
    }
}

impl jpeg_encoder::ImageBuffer for PlanarJpeg<'_> {
    fn get_jpeg_color_type(&self) -> jpeg_encoder::JpegColorType {
        jpeg_encoder::JpegColorType::Ycbcr
    }
    fn width(&self) -> u16 {
        self.y.w as u16
    }
    fn height(&self) -> u16 {
        self.y.h as u16
    }
    fn fill_buffers(&self, row: u16, buffers: &mut [Vec<u8>; 4]) {
        let (w, cw, row) = (self.y.w, self.y.w.div_ceil(2), row as usize);
        let c = (row / 2) * cw;
        buffers[0].extend(self.y.y[row * w..row * w + w].iter().map(|&v| self.ly[v as usize]));
        for (b, p) in [(1, &self.y.u), (2, &self.y.v)] {
            let src = &p[c..c + cw];
            buffers[b].extend((0..w).map(|x| self.lc[src[x / 2] as usize]));
        }
    }
}

/// Limited-to-full-range lookup tables for luma and chroma (identity for full-range input).
fn full_range_luts(full: bool) -> ([u8; 256], [u8; 256]) {
    let ly: [u8; 256] = std::array::from_fn(|v| if full { v as u8 } else { (((v as i32 - 16) * 255 + 109) / 219).clamp(0, 255) as u8 });
    let lc: [u8; 256] =
        std::array::from_fn(|v| if full { v as u8 } else { (((v as i32 - 128) * 255 + if v >= 128 { 112 } else { -112 }) / 224 + 128).clamp(0, 255) as u8 });
    (ly, lc)
}

/// Image files written on the shared worker threads, a bounded number at a time.
#[derive(Default)]
pub struct ImagePool {
    state: std::sync::Arc<(std::sync::Mutex<(usize, Option<String>)>, std::sync::Condvar)>,
}

impl ImagePool {
    fn limit() -> usize {
        rayon::current_num_threads().clamp(1, 32) * 2
    }

    fn write(&self, name: PathBuf, kind: Option<&str>, img: Img, info: VInfo, jpeg_q: ImgEnc) -> Result<()> {
        let (m, cv) = &*self.state;
        {
            let mut g = m.lock().unwrap();
            while g.0 >= Self::limit() && g.1.is_none() {
                g = cv.wait(g).unwrap();
            }
            if let Some(e) = &g.1 {
                bail!("{e}");
            }
            g.0 += 1;
        }
        let state = self.state.clone();
        let kind = kind.map(String::from);
        rayon::spawn(move || {
            let r = write_image(&name, kind.as_deref(), &img, &info, jpeg_q);
            let (m, cv) = &*state;
            let mut g = m.lock().unwrap();
            g.0 -= 1;
            if let Err(e) = r {
                g.1.get_or_insert(format!("{e:#}"));
            }
            cv.notify_all();
        });
        Ok(())
    }

    /// Wait for every file; the first error, if one failed.
    fn wait(&self) -> Result<()> {
        let (m, cv) = &*self.state;
        let mut g = m.lock().unwrap();
        while g.0 > 0 {
            g = cv.wait(g).unwrap();
        }
        match &g.1 {
            Some(e) => bail!("{e}"),
            None => Ok(()),
        }
    }
}

/// How image files are encoded: the JPEG qscale (-q:v) and, when -compression_level is given,
/// the PNG zlib level.
#[derive(Clone, Copy, Debug)]
pub struct ImgEnc {
    pub jpeg_q: u8,
    pub png_level: Option<u32>,
}

/// An 8-bit PNG as FFmpeg's png encoder writes it with `-compression_level`: every row Paeth
/// filtered (the first row, with nothing above, as Sub), one zlib stream at that level.
fn png_paeth(data: &[u8], w: usize, h: usize, ch: usize, level: u32) -> Result<Vec<u8>> {
    use std::io::Write;
    let stride = w * ch;
    let mut raw = vec![0u8; (stride + 1) * h];
    {
        use rayon::prelude::*;
        raw.par_chunks_mut(stride + 1).enumerate().for_each(|(y, out)| {
            let cur = &data[y * stride..(y + 1) * stride];
            if y == 0 {
                out[0] = 1;
                for x in 0..stride {
                    let a = if x >= ch { cur[x - ch] } else { 0 };
                    out[1 + x] = cur[x].wrapping_sub(a);
                }
                return;
            }
            out[0] = 4;
            let up = &data[(y - 1) * stride..y * stride];
            for x in 0..stride {
                let (a, b, c) = if x >= ch { (cur[x - ch] as i16, up[x] as i16, up[x - ch] as i16) } else { (0, up[x] as i16, 0) };
                let p = a + b - c;
                let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                let pred = if pa <= pb && pa <= pc {
                    a
                } else if pb <= pc {
                    b
                } else {
                    c
                };
                out[1 + x] = cur[x].wrapping_sub(pred as u8);
            }
        });
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::with_capacity(raw.len() / 2), flate2::Compression::new(level));
    z.write_all(&raw)?;
    let idat = z.finish()?;
    let mut out = Vec::with_capacity(idat.len() + 64);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let chunk = |out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        let mut c = crc32fast::Hasher::new();
        c.update(kind);
        c.update(body);
        out.extend_from_slice(&c.finalize().to_be_bytes());
    };
    let color = match ch {
        4 => 6u8,
        1 => 0,
        _ => 2,
    };
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, color, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

/// FFmpeg's mjpeg quantiser at qscale `q` (`-q:v`): MPEG-1's default intra matrix times q / 8,
/// the DC entry left at 8, one table for luma and chroma (mpegvideo_enc's MJPEG set-up). In
/// natural order, as jpeg-encoder takes custom tables. -q:v 2 thus writes the DQT
/// 8, 4, 4, 4, ... (zigzag) that FFmpeg's JPEGs carry.
fn mjpeg_table(q: u8) -> [u16; 64] {
    const MPEG1_INTRA: [u16; 64] = [
        8, 16, 19, 22, 26, 27, 29, 34, 16, 16, 22, 24, 27, 29, 34, 37, 19, 22, 26, 27, 29, 34, 34, 38, 22, 22, 26, 27, 29, 34, 37, 40, 22, 26, 27, 29, 32, 35,
        40, 48, 26, 27, 29, 32, 35, 40, 48, 58, 26, 27, 29, 34, 38, 46, 56, 69, 27, 29, 35, 38, 46, 56, 69, 83,
    ];
    let mut t = [0u16; 64];
    for (i, (o, &m)) in t.iter_mut().zip(&MPEG1_INTRA).enumerate() {
        *o = if i == 0 { m } else { ((m as u32 * q as u32) >> 3).clamp(1, 255) as u16 };
    }
    t
}

/// Write one picture to a file, as `kind` or in the format its name ends in.
pub fn write_image(path: &Path, kind: Option<&str>, img: &Img, info: &VInfo, enc: ImgEnc) -> Result<()> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let bytes = encode_image(kind.unwrap_or(&ext), img, info, enc)?;
    std::fs::write(path, bytes).with_context(|| format!("{}: cannot create", path.display()))
}

/// One picture as PNG (8-bit RGB, or gray/RGBA when the picture is), JPEG (4:2:0 with FFmpeg's
/// quantiser for the -q:v qscale), BMP (24 bits) or PPM; `kind` is the name's ending.
fn encode_image(kind: &str, img: &Img, info: &VInfo, enc: ImgEnc) -> Result<Vec<u8>> {
    let (w, h) = (img.w(), img.h());
    match kind {
        "jpg" | "jpeg" => {
            let mut buf = vec![];
            let mut e = jpeg_encoder::Encoder::new(&mut buf, 100);
            e.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
            let t = mjpeg_table(enc.jpeg_q);
            e.set_quantization_tables(jpeg_encoder::QuantizationTableType::Custom(Box::new(t)), jpeg_encoder::QuantizationTableType::Custom(Box::new(t)));
            match img {
                // 4:2:0 pictures go in as YCbCr, only widened to the full range JPEG uses (as
                // FFmpeg's mjpeg encoder takes yuvj420p): no detour through RGB.
                Img::Yuv(y) => e.encode_image(PlanarJpeg::new(y, info.full_range)),
                _ => e.encode(&super::filters::to_rgb(img, info.full_range, info.matrix), w as u16, h as u16, jpeg_encoder::ColorType::Rgb),
            }
            .map_err(|e| anyhow!("JPEG: {e}"))?;
            Ok(buf)
        }
        "bmp" => {
            // BITMAPINFOHEADER, rows from the bottom up, padded to 4 bytes, as blue, green, red.
            let rgb = super::filters::to_rgb(img, info.full_range, info.matrix);
            let stride = (w * 3).div_ceil(4) * 4;
            let size = u32::try_from(54 + stride * h).map_err(|_| anyhow!("{w}x{h} is too large for a BMP file"))?;
            let mut b = Vec::with_capacity(size as usize);
            b.extend(b"BM");
            b.extend([size, 0, 54, 40, w as u32, h as u32].iter().flat_map(|v| v.to_le_bytes()));
            b.extend([1u8, 0, 24, 0]);
            b.extend([0, size - 54, 0, 0, 0, 0].iter().flat_map(|v: &u32| v.to_le_bytes()));
            for row in rgb.chunks_exact(w * 3).rev() {
                b.extend(row.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0]]));
                b.resize(b.len() + stride - w * 3, 0);
            }
            Ok(b)
        }
        "ppm" => {
            let mut b = format!("P6\n{w} {h}\n255\n").into_bytes();
            b.extend(super::filters::to_rgb(img, info.full_range, info.matrix));
            Ok(b)
        }
        _ => {
            let (data, ct, ch) = match img {
                Img::Packed { pix: Pix::Rgba, data, .. } => (data.clone(), png::ColorType::Rgba, 4),
                Img::Packed { pix: Pix::Gray, data, .. } => (data.clone(), png::ColorType::Grayscale, 1),
                other => (super::filters::to_rgb(other, info.full_range, info.matrix), png::ColorType::Rgb, 3),
            };
            if let Some(level) = enc.png_level {
                // Compact files matter beyond the encoder: HyperFrames' Chrome decodes every frame
                // (fdeflate's 2.3x larger files cost its capture about 3 s in a 12 s render).
                return png_paeth(&data, w, h, ch, level);
            }
            let mut b = vec![];
            let mut e = png::Encoder::new(&mut b, w as u32, h as u32);
            e.set_color(ct);
            e.set_depth(png::BitDepth::Eight);
            e.set_compression(png::Compression::Fast);
            let mut wr = e.write_header()?;
            wr.write_image_data(&data)?;
            drop(wr);
            Ok(b)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// -q:v 2 writes the DQT FFmpeg's JPEGs carry: 8, 4, 4, 4, 4, 4, 5, 5 ... in zigzag.
    #[test]
    fn mjpeg_table_is_ffmpegs() {
        let t = mjpeg_table(2);
        let zigzag = [0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5];
        let z: Vec<u16> = zigzag.iter().map(|&i| t[i]).collect();
        assert_eq!(z, [8, 4, 4, 4, 4, 4, 5, 5, 5, 5, 5, 5, 6, 6, 6, 6]);
        assert!(mjpeg_table(31).iter().all(|&v| (1..=255).contains(&v)));
    }

    /// png_paeth writes a file any decoder reads back to the same pixels.
    #[test]
    fn png_paeth_roundtrip() {
        for ch in [1usize, 3, 4] {
            let (w, h) = (23usize, 7usize);
            let data: Vec<u8> = (0..w * h * ch).map(|i| (i * 31 % 253) as u8).collect();
            let bytes = png_paeth(&data, w, h, ch, 1).unwrap();
            let dec = png::Decoder::new(std::io::Cursor::new(bytes));
            let mut r = dec.read_info().unwrap();
            let mut buf = vec![0; r.output_buffer_size()];
            let info = r.next_frame(&mut buf).unwrap();
            assert_eq!((info.width as usize, info.height as usize), (w, h));
            assert_eq!(&buf[..info.buffer_size()], &data[..]);
        }
    }
}
