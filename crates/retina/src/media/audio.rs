//! Audio: decode (Symphonia for AAC/MP3/FLAC/ALAC/PCM/Vorbis, statically linked libopus for Opus), loudness
//! analysis for agents (silences, active segments, peaks, clipping), 16-bit WAV output, and
//! Opus encoding into MP4 (statically linked libopus).

use super::mp4::{Kind, Mp4, Track, Unsupported};
use super::mux::{self, OutSample, OutTrack, Src};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{
    CodecParameters, CodecType, DecoderOptions, CODEC_TYPE_AAC, CODEC_TYPE_ALAC, CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CODEC_TYPE_NULL, CODEC_TYPE_OPUS,
    CODEC_TYPE_VORBIS,
};
use symphonia::core::formats::Packet;

/// Decoded audio, interleaved `f32` in [-1, 1] (lossy codecs can overshoot slightly).
#[derive(Clone, Debug)]
pub struct Pcm {
    pub rate: u32,
    pub channels: usize,
    /// Speaker positions in WAVE bit order, zero when unknown.
    pub channel_mask: u32,
    pub samples: Vec<f32>,
    pub codec: String,
}

impl Pcm {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }
    pub fn duration_s(&self) -> f64 {
        self.frames() as f64 / self.rate.max(1) as f64
    }
    pub fn mono(&self) -> Vec<f32> {
        let c = self.channels.max(1);
        self.samples.chunks_exact(c).map(|f| f.iter().sum::<f32>() / c as f32).collect()
    }
}

/// Sample rates a stream may have, Hz. Anything else is damage (a rate of 1 Hz or 2 GHz would
/// make resampling allocate gigabytes).
pub const RATES: std::ops::RangeInclusive<u32> = 1_000..=768_000;
/// Channel counts a stream may have.
pub const CHANNELS: std::ops::RangeInclusive<usize> = 1..=64;
/// Most samples (all channels) held in memory at once: 4 GiB of `f32`, over 3 hours of 48 kHz
/// stereo. A longer export is refused while it decodes, before it can exhaust memory.
pub const MAX_PCM_SAMPLES: usize = 1 << 30;
/// Silence an edit list may add beyond the audio the track actually decodes, seconds in all.
/// Empty edits and late starts are silence that costs no input bytes: without this bound, a
/// 16 KB file could ask for a day of it.
pub const MAX_SILENCE_S: u64 = 600;
/// Decoded audio held back for a later step of an edit list that plays media out of order,
/// seconds (and at most [`MAX_HELD_SAMPLES`] f32 values across all channels, so a 64-channel
/// high-rate file cannot allocate gigabytes). Without this bound, an edit that goes back to
/// the start would keep the whole decode in memory, even for `info`.
pub const MAX_HELD_S: u64 = 60;
const MAX_HELD_SAMPLES: usize = 64 << 20;

/// Where decoded audio goes, block by block: the analysis keeps running statistics, a WAV or
/// Opus export collects the samples. `start` comes once, before the first block.
pub trait Sink {
    fn start(&mut self, rate: u32, channels: usize);
    /// Interleaved samples, whole frames. An error stops the decode.
    fn push(&mut self, samples: &[f32]) -> Result<()>;
    /// Keep the whole last packet of an MP4 track (its padding too) instead of cutting it to
    /// the declared duration: what FFmpeg's decoders output (the ffmpeg-compatible CLI).
    fn keep_tail(&self) -> bool {
        false
    }
}

/// Collects everything into a [`Pcm`], up to [`MAX_PCM_SAMPLES`].
pub struct Collect(pub Pcm);

impl Sink for Collect {
    fn start(&mut self, rate: u32, channels: usize) {
        self.0.rate = rate;
        self.0.channels = channels;
    }
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        if self.0.samples.len() + samples.len() > MAX_PCM_SAMPLES {
            bail!(
                "the audio is too long to hold in memory (over {} samples, {:.1} h at {} Hz and {} channels): cut it first",
                MAX_PCM_SAMPLES,
                MAX_PCM_SAMPLES as f64 / self.0.channels.max(1) as f64 / self.0.rate.max(1) as f64 / 3600.0,
                self.0.rate,
                self.0.channels
            );
        }
        self.0.samples.try_reserve(samples.len()).context("not enough memory for decoded audio")?;
        self.0.samples.extend_from_slice(samples);
        Ok(())
    }
}

/// What a decode produced, besides the samples.
#[derive(Clone, Debug)]
pub struct Stream {
    pub rate: u32,
    pub channels: usize,
    /// Speaker positions in WAVE bit order, zero when unknown.
    pub channel_mask: u32,
    pub codec: String,
    /// Where the track's first sound sits relative to the time the output starts at (the first
    /// video frame for [`decode_file`]), seconds: positive when the audio starts after it.
    pub offset_s: f64,
}

/// Decode the first audio track of a file: MP4/MOV/M4A and Matroska/WebM natively, anything
/// else (WAV, MP3, FLAC, OGG, AIFF) through symphonia's format readers. The output starts at
/// the file's time 0 ([`super::mp4::origin`]: its first video frame): a track that starts
/// later begins with silence, sound before the first frame is dropped. `Ok(None)`: the file
/// has no audio.
pub fn decode_file_into(path: &Path, sink: &mut dyn Sink) -> Result<Option<Stream>> {
    match Mp4::open(path) {
        Ok(m) => match m.audio() {
            Some(t) => decode_track_at(&m, t, super::mp4::origin(&m), sink).map(Some),
            None => Ok(None),
        },
        Err(e) if e.downcast_ref::<Unsupported>().is_some() => decode_other(path, sink).map(Some),
        Err(e) => Err(e),
    }
}

/// [`decode_file_into`], collected in memory.
pub fn decode_file(path: &Path) -> Result<Option<Pcm>> {
    Ok(decode_file_stream(path)?.map(|(p, _)| p))
}

/// [`decode_file`] with what the decode found (the offset of the track).
pub fn decode_file_stream(path: &Path) -> Result<Option<(Pcm, Stream)>> {
    let mut c = Collect(Pcm { channel_mask: 0, rate: 0, channels: 1, samples: vec![], codec: String::new() });
    Ok(decode_file_into(path, &mut c)?.map(|st| (Pcm { channel_mask: st.channel_mask, codec: st.codec.clone(), ..c.0 }, st)))
}

/// The audio of a file measured while it decodes, without holding its samples: the `audio`
/// section of `info`, `analyze` and `qa`, times from the first video frame. `Ok(None)`: no
/// audio track.
pub fn measure_file(path: &Path, o: &AudioOpts) -> Result<Option<Value>> {
    let mut a = Analyzer::with(o);
    let Some(st) = decode_file_into(path, &mut a)? else { return Ok(None) };
    let mut v = a.finish(&st.codec, o);
    v["offset_s"] = json!(r3(st.offset_s));
    Ok(Some(v))
}

fn symphonia_codec(t: &Track) -> CodecType {
    match t.codec() {
        "aac" => CODEC_TYPE_AAC,
        "mp3" => CODEC_TYPE_MP3,
        "flac" => CODEC_TYPE_FLAC,
        "alac" => CODEC_TYPE_ALAC,
        "vorbis" => CODEC_TYPE_VORBIS,
        _ => CODEC_TYPE_NULL,
    }
}

/// Decode an MP4 audio track as it plays from presentation time `from_s` (seconds) to its
/// end: the edit list applied (encoder priming and padding cut, empty edits as silence,
/// joined segments in turn), silence until the track starts when it starts after `from_s`.
pub fn decode_track(m: &Mp4, t: &Track, from_s: f64) -> Result<Pcm> {
    let mut c = Collect(Pcm { channel_mask: 0, rate: 0, channels: 1, samples: vec![], codec: String::new() });
    let st = decode_track_at(m, t, from_s, &mut c)?;
    Ok(Pcm { channel_mask: st.channel_mask, codec: st.codec, ..c.0 })
}

/// [`decode_track`] into a sink, block by block.
pub fn decode_track_at(m: &Mp4, t: &Track, from_s: f64, sink: &mut dyn Sink) -> Result<Stream> {
    decode_track_span(m, t, from_s, None, sink)
}

/// The audio of `t` as it plays from `from_s` to `to_s` seconds of its presentation
/// timeline (to its end when `to_s` is `None`), into a [`Pcm`]. Silence where the timeline
/// has no sound; it ends where the track's sound ends when that is earlier. Packets well
/// before `from_s` are not decoded and decoding stops at `to_s`, so a short window of a long
/// recording costs about as much as the window.
pub fn decode_window(m: &Mp4, t: &Track, from_s: f64, to_s: f64) -> Result<Pcm> {
    let mut c = Collect(Pcm { channel_mask: 0, rate: 0, channels: 1, samples: vec![], codec: String::new() });
    let st = decode_track_span(m, t, from_s, Some(to_s), &mut c)?;
    Ok(Pcm { channel_mask: st.channel_mask, codec: st.codec, ..c.0 })
}

fn decode_track_span(m: &Mp4, t: &Track, from_s: f64, to_s: Option<f64>, sink: &mut dyn Sink) -> Result<Stream> {
    let e = t.entry();
    let codec = t.codec().to_string();
    let channels = e.channels as usize;
    if !CHANNELS.contains(&channels) {
        bail!("the audio of {} declares {channels} channels (1 to 64 are supported): the file is damaged", m.path.display());
    }
    // A sample entry cannot hold rates above 65535 Hz (version 0): the track's timescale does.
    let rate = if RATES.contains(&e.sample_rate) {
        e.sample_rate
    } else if RATES.contains(&t.timescale) {
        t.timescale
    } else {
        bail!("the audio of {} declares a sample rate of {} Hz (1000 to 768000 are supported): the file is damaged", m.path.display(), e.sample_rate);
    };
    let segs = super::mp4::segments(t, m.movie_timescale);
    // FFmpeg keeps the last packet whole when the last edit plays to the end of the media.
    let keep_tail = sink.keep_tail() && to_s.is_none() && m.container == "mp4" && {
        let end = t.samples.last().map_or(0, |s| s.dts);
        segs.iter().rev().find_map(|sg| sg.media).is_some_and(|mt| {
            let last = segs.iter().rev().find(|sg| sg.media.is_some()).unwrap();
            mt as f64 + last.dur * t.timescale.max(1) as f64 >= end as f64
        })
    };
    let last_media = segs.iter().rposition(|sg| sg.media.is_some());
    let offset_s = segs.iter().find(|s| s.media.is_some()).map(|s| s.start - from_s).unwrap_or(0.0);
    let base = t.samples.first().map(|s| s.cts).unwrap_or(0);
    let ts = t.timescale.max(1) as f64;
    let stop = to_s.unwrap_or(f64::INFINITY);
    // The earliest media time the window plays: packets ending well before it are skipped
    // (MP4 only, where packet times are sample-exact; codecs whose output per packet is its
    // duration). Decoder warm-up: two packets, at least 120 ms for Opus.
    let mut skip = 0usize;
    if to_s.is_some() && m.container == "mp4" && (matches!(codec.as_str(), "aac" | "opus" | "flac") || codec.starts_with("pcm_")) {
        let need = segs
            .iter()
            .filter(|sg| sg.start + sg.dur > from_s && sg.start < stop)
            .filter_map(|sg| sg.media.map(|mt| mt + ((from_s - sg.start).max(0.0) * ts).floor() as i64))
            .min();
        if let Some(need) = need {
            let warm = if codec == "opus" { (0.12 * ts) as i64 } else { 0 };
            let first = t.samples.partition_point(|s| s.dts + s.duration as i64 <= need - warm);
            let back = if codec == "flac" || codec.starts_with("pcm_") { 0 } else { 2 };
            let cand = first.saturating_sub(back);
            // Only where the packet times count the decoded samples: in decode order, and for
            // AAC one packet size throughout (recorders that round AAC times to a coarser clock
            // write 1040/960 for 1024-sample packets), for Opus its frame sizes at 48 kHz, for
            // FLAC the stream's own rate. PCM counts its bytes.
            let before = &t.samples[..cand];
            let regular = t.samples.windows(2).all(|w| w[1].dts >= w[0].dts)
                && match codec.as_str() {
                    "aac" => {
                        t.timescale == e.sample_rate
                            && before.iter().all(|s| s.duration == before.first().map_or(1024, |f| f.duration))
                            && before.first().is_none_or(|f| f.duration == 1024 || f.duration == 960)
                    }
                    "opus" => t.timescale == 48_000 && before.iter().all(|s| matches!(s.duration, 120 | 240 | 480 | 960 | 1920 | 2880)),
                    "flac" => t.timescale == e.sample_rate,
                    _ => true,
                };
            if regular {
                skip = cand;
            }
        }
    }
    let plan = move |rate: u32| -> Vec<Item> {
        let r = rate as f64;
        // Half a sample rounds up, whatever floating point makes of the tie (a frame
        // boundary can fall exactly between two 44.1 kHz samples).
        let pos = |x: f64| ((x - from_s) * r + 1e-7).round().max(0.0) as u64;
        let mut items = vec![];
        let mut cursor = from_s;
        for (si, sg) in segs.iter().enumerate() {
            if cursor >= stop {
                break;
            }
            let end = (sg.start + sg.dur).min(stop);
            if end <= cursor {
                continue;
            }
            let s0 = sg.start.max(cursor);
            if s0 > cursor {
                items.push(Item::Silence(pos(s0) - pos(cursor)));
            }
            let n = pos(end) - pos(s0);
            match sg.media {
                // How much silence in all is bounded when it is written (Mapper::drain).
                None => items.push(Item::Silence(n)),
                Some(mt) => {
                    let a = (mt.saturating_sub(base) as f64 / ts + (s0 - sg.start)).max(0.0);
                    let a = (a * r + 1e-7).round() as u64;
                    let b = if keep_tail && Some(si) == last_media { u64::MAX } else { a.saturating_add(n) };
                    items.push(Item::Range(a, b));
                }
            }
            cursor = end;
        }
        items
    };
    // In MP4 the final AAC or Opus packet can describe fewer samples than
    // the decoder emits. After a copy join that tail may be anywhere in the
    // stream. Discard padding before it advances the mapper's media cursor.
    // Coarse Matroska timestamps do not describe sample-accurate packet sizes.
    let first_dts = t.samples.first().map_or(0, |s| s.dts);
    let last_dts = t.samples.last().map_or(i64::MIN, |s| s.dts);
    let packet_len = |s: &super::mp4::Sample, rate: u32, ch: usize, decoded: usize, cursor: u64| {
        if m.container != "mp4" || t.timescale == 0 || s.duration == 0 || (keep_tail && s.dts == last_dts) {
            return decoded;
        }
        // Round the end on the sample clock. This avoids accumulating
        // fractional samples when the media and decoder clocks differ.
        let end = s.dts.saturating_sub(first_dts).max(0) as u128 + s.duration as u128;
        let ts = t.timescale as u128;
        let frames = (end * rate as u128 + ts / 2) / ts;
        decoded.min(frames.saturating_sub(cursor as u128).saturating_mul(ch as u128).min(usize::MAX as u128) as usize)
    };
    let mut map = Mapper::new(sink, Box::new(plan));
    map.source = m.path.display().to_string();
    let first_skipped = t.samples.get(skip).map_or(first_dts, |s| s.dts);
    if skip > 0 {
        map.skip = Some(((first_skipped - first_dts).max(0) as u64, t.timescale.max(1)));
    }
    let bounded = to_s.is_some();
    let out_codec = codec.clone();
    if codec.starts_with("pcm_") {
        let bytes: usize = match codec.as_str() {
            // G.711 (`ulaw`, `alaw`) is companded, not linear: it falls through to Unsupported
            // rather than being misread as 8-bit PCM.
            "pcm_u8" | "pcm_s8" => 1,
            "pcm_s16le" | "pcm_s16be" => 2,
            "pcm_s24le" | "pcm_s24be" => 3,
            "pcm_s32le" | "pcm_s32be" | "pcm_f32be" | "pcm_f32le" => 4,
            "pcm_f64be" | "pcm_f64le" => 8,
            _ => return Err(Unsupported { what: "audio", detected: codec, path: m.path.clone() }.into()),
        };
        let le = codec.ends_with("le");
        let kind = codec.as_str();
        // Validate rate/channels before slicing packets into frame-aligned chunks.
        map.begin(rate, channels)?;
        let frame_bytes = bytes * channels;
        // Process raw PCM in bounded chunks (<= 65,536 frames, <= 1 MiB of f32) so a single
        // 256 MiB u8 packet never expands into a 1+ GiB buffer before Mapper::drain enforces
        // its memory cap.
        let chunk_frames = 65_536usize.min((262_144 / channels).max(1));
        let chunk_bytes = chunk_frames * frame_bytes;
        let mut block: Vec<f32> = Vec::with_capacity(chunk_frames * channels);
        let skipped: u64 = t.samples[..skip].iter().map(|s| (s.size as usize / frame_bytes) as u64).sum();
        map.skip = None;
        map.decoded = skipped;
        map.buf_at = skipped;
        for s in &t.samples[skip..] {
            if bounded && map.complete() {
                break;
            }
            if s.size > super::mp4::MAX_SAMPLE_BYTES {
                bail!(
                    "{}: a sample of {} bytes is larger than the {} MiB a frame can be: the index is damaged",
                    m.path.display(),
                    s.size,
                    super::mp4::MAX_SAMPLE_BYTES >> 20
                );
            }
            if s.offset.checked_add(s.size as u64).is_none_or(|e| e > m.size) {
                bail!(
                    "{}: {} bytes at byte {} lie past the end of the file ({} bytes): the file is truncated or damaged",
                    m.path.display(),
                    s.size,
                    s.offset,
                    m.size
                );
            }
            // Whole frames only.
            let whole_bytes = (s.size as usize / frame_bytes) * frame_bytes;
            let mut pos = 0usize;
            while pos < whole_bytes {
                let take = (whole_bytes - pos).min(chunk_bytes);
                let d = m.read(s.offset + pos as u64, take)?;
                block.clear();
                block.extend(d.chunks_exact(bytes).map(|c| pcm_value(kind, c, le)));
                map.push(rate, channels, &block)?;
                pos += take;
            }
        }
        map.finish(rate, channels)?;
        return Ok(Stream { channel_mask: e.channel_mask, rate: map.rate, channels: map.channels, codec: out_codec, offset_s });
    }
    if codec == "opus" {
        // dOps (big endian): version, channels, pre-skip, input rate, output gain (Q7.8 dB),
        // mapping family.
        let c = &e.config;
        let ch = if c.len() >= 2 { c[1] as usize } else { channels };
        let gain_q8 = if c.len() >= 10 { i16::from_be_bytes([c[8], c[9]]) } else { 0 };
        let mapping = if c.len() >= 11 { c[10] } else { 0 };
        if ch == 0 {
            bail!("{}: Opus track declares 0 channels: the file is damaged", m.path.display());
        }
        if ch > 2 || mapping != 0 {
            return Err(
                Unsupported { what: "audio", detected: format!("multichannel opus ({ch} channels, mapping family {mapping})"), path: m.path.clone() }.into()
            );
        }
        let mut dec = OpusDec::new(ch, gain_q8)?;
        let mut bad = 0usize;
        let mut block = vec![];
        for (i, s) in t.samples.iter().enumerate().skip(skip) {
            if bounded && map.complete() {
                break;
            }
            let d = m.read_sample(s)?;
            block.clear();
            if !dec.decode(&d, &mut block) {
                bad += 1;
                if bad > 50 && bad * 2 > i {
                    bail!("Opus audio of {} does not decode", m.path.display());
                }
                continue;
            }
            map.push(48_000, ch, &block[..packet_len(s, 48_000, ch, block.len(), map.decoded)])?;
        }
        if bad > 0 && map.decoded == 0 {
            bail!("Opus audio of {} does not decode", m.path.display());
        }
        map.finish(48_000, ch)?;
        return Ok(Stream { channel_mask: e.channel_mask, rate: map.rate, channels: map.channels, codec: out_codec, offset_s });
    }
    let ct = symphonia_codec(t);
    if ct == CODEC_TYPE_NULL {
        return Err(Unsupported { what: "audio", detected: codec, path: m.path.clone() }.into());
    }
    let mut params = CodecParameters::new();
    params.for_codec(ct).with_sample_rate(rate);
    let extra: Vec<u8> = match codec.as_str() {
        // dfLa: full box header, then metadata blocks; STREAMINFO follows its 4-byte header.
        "flac" => e.config.get(8..42).map(|s| s.to_vec()).unwrap_or_default(),
        "alac" => e.config.get(4..).map(|s| s.to_vec()).unwrap_or_default(),
        "vorbis" => vorbis_headers(&e.config).ok_or_else(|| anyhow!("{}: bad Vorbis codec private data", m.path.display()))?,
        _ => e.config.clone(),
    };
    if !extra.is_empty() {
        params.with_extra_data(extra.into_boxed_slice());
    }
    // Symphonia's decoders panic on some damaged streams (an index out of bounds, a failed
    // assertion): each call into them is contained and the panic becomes an error.
    let damaged = |what: &str, m: &Mp4, msg: String| anyhow!("the {what} audio of {} is damaged: the decoder failed ({msg})", m.path.display());
    let mut dec = super::guard::catch(|| symphonia::default::get_codecs().make(&params, &DecoderOptions::default()))
        .map_err(|msg| damaged(&codec, m, msg))?
        .with_context(|| format!("{codec} decoder"))?;
    let mut mask = None;
    let mut sb = Interleave::default();
    let mut errors = 0usize;
    for (i, s) in t.samples.iter().enumerate().skip(skip) {
        if bounded && map.complete() {
            break;
        }
        let d = m.read_sample(s)?;
        let pkt = Packet::new_from_slice(0, s.dts as u64, s.duration as u64, &d);
        let mut out: Option<(u32, usize)> = None;
        let r = super::guard::catch(|| match dec.decode(&pkt) {
            Ok(buf) => {
                let spec = *buf.spec();
                let bits = spec.channels.bits();
                mask = Some(if mask.is_none_or(|m| m == bits) { bits } else { 0 });
                let ch = spec.channels.count().max(1);
                sb.take(buf);
                out = Some((spec.rate, ch));
                Ok(())
            }
            Err(err) => Err(err),
        })
        .map_err(|msg| damaged(&codec, m, msg))?;
        match r {
            Ok(()) => {
                let (r, ch) = out.unwrap();
                let samples = sb.last();
                let n = if codec == "aac" { packet_len(s, r, ch, samples.len(), map.decoded) } else { samples.len() };
                map.push(r, ch, &samples[..n])?;
            }
            Err(err) => {
                errors += 1;
                if errors > 50 && errors * 2 > i {
                    bail!("{codec} audio of {} does not decode: {err}", m.path.display());
                }
            }
        }
    }
    if errors > 0 && map.decoded == 0 {
        bail!("{codec} audio of {} does not decode", m.path.display());
    }
    map.finish(rate, channels)?;
    Ok(Stream { channel_mask: mask.unwrap_or(0), rate: map.rate, channels: map.channels, codec: out_codec, offset_s })
}

fn pcm_value(kind: &str, c: &[u8], le: bool) -> f32 {
    let mut b = [0u8; 8];
    b[..c.len()].copy_from_slice(c);
    if le {
        b[..c.len()].reverse();
    }
    match (kind, c.len()) {
        ("pcm_u8", _) => (b[0] as f32 - 128.0) / 128.0,
        ("pcm_s8", _) => b[0] as i8 as f32 / 128.0,
        ("pcm_f32be" | "pcm_f32le", _) => f32::from_be_bytes(b[..4].try_into().unwrap()),
        ("pcm_f64be" | "pcm_f64le", _) => wide_to_f32(f64::from_be_bytes(b)),
        (_, 2) => i16::from_be_bytes([b[0], b[1]]) as f32 / 32768.0,
        (_, 3) => (i32::from_be_bytes([b[0], b[1], b[2], 0]) >> 8) as f32 / 8_388_608.0,
        _ => wide_to_f32(i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64 / 2_147_483_648.0),
    }
}

/// A sample wider than `f32` holds (32-bit integer, 64-bit float), rounded once to the 24-bit
/// grid the FLAC output uses (half away from zero, as [`super::flac::quantize`]): through `f32`
/// first it would be rounded twice. Values of 2 or more in magnitude (out of range anyway) are
/// only converted.
pub fn wide_to_f32(x: f64) -> f32 {
    if x.abs() < 2.0 {
        ((x * 8_388_608.0).round() / 8_388_608.0) as f32
    } else {
        x as f32
    }
}

/// Symphonia's decoded buffers as interleaved `f32`: 32-bit integer and 64-bit float buffers
/// through [`wide_to_f32`], every other format converted exactly.
#[derive(Default)]
struct Interleave {
    narrow: Option<SampleBuffer<f32>>,
    wide: Option<SampleBuffer<f64>>,
    out: Vec<f32>,
    was_wide: bool,
}

impl Interleave {
    /// The samples of the last buffer taken.
    fn last(&self) -> &[f32] {
        if self.was_wide {
            &self.out
        } else {
            self.narrow.as_ref().map_or(&[], |b| b.samples())
        }
    }

    fn take(&mut self, buf: symphonia::core::audio::AudioBufferRef) {
        use symphonia::core::audio::AudioBufferRef as A;
        let spec = *buf.spec();
        let ch = spec.channels.count().max(1);
        if matches!(buf, A::S32(_) | A::U32(_) | A::F64(_)) {
            if self.wide.as_ref().is_none_or(|b| b.capacity() < buf.capacity() * ch) {
                self.wide = Some(SampleBuffer::new(buf.capacity() as u64, spec));
            }
            let w = self.wide.as_mut().unwrap();
            w.copy_interleaved_ref(buf);
            self.out.clear();
            self.out.extend(w.samples().iter().map(|&x| wide_to_f32(x)));
            self.was_wide = true;
        } else {
            if self.narrow.as_ref().is_none_or(|b| b.capacity() < buf.capacity() * ch) {
                self.narrow = Some(SampleBuffer::new(buf.capacity() as u64, spec));
            }
            self.narrow.as_mut().unwrap().copy_interleaved_ref(buf);
            self.was_wide = false;
        }
    }
}

/// One step of the output: silence, or decoded frames `[a, b)` (frame indices counted from the
/// first decoded frame of the track).
#[derive(Clone, Copy, Debug)]
enum Item {
    Silence(u64),
    Range(u64, u64),
}

/// Lays decoded audio out as the plan says while it decodes, keeping only the frames a later
/// step still needs (none, for the usual plan in increasing order).
struct Mapper<'a> {
    sink: &'a mut dyn Sink,
    make: Box<dyn Fn(u32) -> Vec<Item> + 'a>,
    plan: Option<Vec<Item>>,
    /// For each step of the plan, the first frame any step from there on reads (`u64::MAX`
    /// when none does): what must stay in the buffer is known without rescanning the plan.
    reads_from: Vec<u64>,
    k: usize,
    done: u64,
    rate: u32,
    channels: usize,
    buf: Vec<f32>,
    buf_at: u64,
    decoded: u64,
    /// Frames of silence written so far.
    silence: u64,
    /// Frames of decoded audio written so far (a frame played twice counts twice).
    played: u64,
    zeros: Vec<f32>,
    /// Packets skipped before decoding started: (track ticks from the first packet, track
    /// timescale). The frame count starts there once the decoder's rate is known.
    skip: Option<(u64, u32)>,
    /// The file, for errors.
    source: String,
}

impl<'a> Mapper<'a> {
    fn new(sink: &'a mut dyn Sink, make: Box<dyn Fn(u32) -> Vec<Item> + 'a>) -> Self {
        Mapper {
            sink,
            make,
            plan: None,
            reads_from: vec![],
            k: 0,
            done: 0,
            rate: 0,
            channels: 1,
            buf: vec![],
            buf_at: 0,
            decoded: 0,
            silence: 0,
            played: 0,
            zeros: vec![],
            skip: None,
            source: String::new(),
        }
    }

    /// Every step of the plan is written.
    fn complete(&self) -> bool {
        self.plan.as_ref().is_some_and(|p| self.k >= p.len())
    }

    fn begin(&mut self, rate: u32, channels: usize) -> Result<()> {
        if self.plan.is_none() {
            // The decoder's rate wins over the sample entry's (HE-AAC doubles it).
            if !RATES.contains(&rate) {
                bail!("the audio has a sample rate of {rate} Hz (1000 to 768000 are supported): the file is damaged");
            }
            if !CHANNELS.contains(&channels) {
                bail!("the audio has {channels} channels (1 to 64 are supported): the file is damaged");
            }
            self.rate = rate;
            self.channels = channels;
            if let Some((ticks, ts)) = self.skip.take() {
                let frames = ((ticks as u128 * rate as u128 + ts as u128 / 2) / ts as u128) as u64;
                self.decoded = frames;
                self.buf_at = frames;
            }
            self.zeros = vec![0.0; 4096 * channels];
            let plan = (self.make)(self.rate);
            self.reads_from = vec![u64::MAX; plan.len() + 1];
            for i in (0..plan.len()).rev() {
                self.reads_from[i] = match plan[i] {
                    Item::Range(a, _) => a.min(self.reads_from[i + 1]),
                    Item::Silence(_) => self.reads_from[i + 1],
                };
            }
            self.plan = Some(plan);
            self.sink.start(self.rate, self.channels);
        }
        Ok(())
    }

    fn push(&mut self, rate: u32, channels: usize, block: &[f32]) -> Result<()> {
        self.begin(rate, channels)?;
        // A float sample that is not a number is damage (or a misdescribed byte order), from
        // any decoder: analysis and encoding would turn it into silence or full scale.
        if let Some(i) = block.iter().position(|x| !x.is_finite()) {
            bail!(
                "{}: the audio holds a sample that is not a number ({}) at frame {}: the file is damaged or its sample format is misdescribed",
                self.source,
                block[i],
                self.decoded + (i / channels.max(1)) as u64
            );
        }
        let src_ch = channels.max(1);
        let chunk_frames = 65_536usize.min((262_144 / src_ch.max(self.channels)).max(1));
        let step = chunk_frames * src_ch;
        for chunk in block.chunks(step) {
            if channels != self.channels {
                // A channel count that changes mid-stream: mixed to the first one's count.
                let mono: Vec<f32> = chunk.chunks_exact(src_ch).map(|f| f.iter().sum::<f32>() / f.len() as f32).collect();
                let fixed: Vec<f32> = mono.iter().flat_map(|&x| std::iter::repeat_n(x, self.channels)).collect();
                self.buf.extend_from_slice(&fixed);
                self.decoded += (fixed.len() / self.channels) as u64;
            } else {
                self.buf.extend_from_slice(chunk);
                self.decoded += (chunk.len() / self.channels) as u64;
            }
            self.drain(false)?;
        }
        Ok(())
    }

    fn finish(&mut self, rate: u32, channels: usize) -> Result<()> {
        self.begin(rate, channels)?;
        self.drain(true)
    }

    fn drain(&mut self, eof: bool) -> Result<()> {
        let c = self.channels;
        let plan = self.plan.as_ref().unwrap();
        while self.k < plan.len() {
            match plan[self.k] {
                Item::Silence(n) => {
                    let mut left = n - self.done;
                    // Silence in all stays within MAX_SILENCE_S of the audio decoded so far.
                    let allowed = (MAX_SILENCE_S * self.rate as u64).saturating_add(self.decoded).saturating_sub(self.silence);
                    if left > allowed {
                        bail!(
                            "the audio edit list asks for {:.0} s of silence, more than {MAX_SILENCE_S} s beyond the {:.1} s of audio the track holds: the file is damaged",
                            self.silence.saturating_add(left) as f64 / self.rate as f64,
                            self.decoded as f64 / self.rate as f64
                        );
                    }
                    self.silence += left;
                    while left > 0 {
                        let k = left.min(4096);
                        self.sink.push(&self.zeros[..k as usize * c])?;
                        left -= k;
                    }
                    self.k += 1;
                    self.done = 0;
                }
                Item::Range(a, b) => {
                    let from = a.saturating_add(self.done);
                    let to = b.min(self.decoded);
                    if from < to {
                        // Played audio stays within MAX_SILENCE_S of the audio decoded: an edit
                        // list that plays the same media again and again cannot make a short
                        // file last for days.
                        if self.played.saturating_add(to - from) > self.decoded.saturating_add(MAX_SILENCE_S * self.rate as u64) {
                            bail!(
                                "the audio edit list plays the same audio again, more than {MAX_SILENCE_S} s beyond the {:.1} s the track holds: the file is damaged",
                                self.decoded as f64 / self.rate as f64
                            );
                        }
                        let lo = ((from - self.buf_at) as usize) * c;
                        let hi = ((to - self.buf_at) as usize) * c;
                        self.sink.push(&self.buf[lo..hi])?;
                        self.done += to - from;
                        self.played += to - from;
                    }
                    if a.saturating_add(self.done) >= b || eof {
                        self.k += 1;
                        self.done = 0;
                    } else {
                        break;
                    }
                }
            }
        }
        // Frames before the earliest one a later step reads are not needed any more.
        let here = match plan.get(self.k) {
            Some(Item::Range(a, _)) => a.saturating_add(self.done),
            _ => u64::MAX,
        };
        let keep = here.min(self.reads_from[(self.k + 1).min(plan.len())]).min(self.decoded);
        if keep > self.buf_at {
            let drop = ((keep - self.buf_at) as usize * c).min(self.buf.len());
            self.buf.drain(..drop);
            self.buf_at = keep;
        }
        if (self.buf.len() / c) as u64 > MAX_HELD_S * self.rate as u64 || self.buf.len() > MAX_HELD_SAMPLES {
            bail!("the audio edit list plays its media out of order, more than {MAX_HELD_S} s apart: this is not supported");
        }
        Ok(())
    }
}

/// The statically linked libopus decoder (48 kHz, one or two output channels), with the
/// stream header's output gain applied (RFC 7845, section 5.1).
struct OpusDec {
    dec: *mut opusic_sys::OpusDecoder,
    channels: usize,
    buf: Vec<f32>,
    /// Linear factor for the header's output gain: 1 at 0 dB.
    gain: f32,
}

/// The linear factor for an Opus output gain of `q8 / 256` dB (RFC 7845, section 5.1).
fn opus_gain(q8: i16) -> f32 {
    if q8 == 0 {
        1.0
    } else {
        10f32.powf(q8 as f32 / 256.0 / 20.0)
    }
}

impl OpusDec {
    /// `gain_q8`: the header's output gain, in dB as a Q7.8 fixed-point number.
    fn new(channels: usize, gain_q8: i16) -> Result<OpusDec> {
        let mut err = 0;
        // SAFETY: plain constructor; the result is checked before use and freed in Drop.
        let dec = unsafe { opusic_sys::opus_decoder_create(48_000, channels as i32, &mut err) };
        if dec.is_null() || err != opusic_sys::OPUS_OK {
            bail!("Opus decoder: error {err}");
        }
        Ok(OpusDec { dec, channels, buf: vec![0.0; 5760 * channels], gain: opus_gain(gain_q8) })
    }

    /// Decode one packet and append the samples; false when the packet is damaged.
    fn decode(&mut self, pkt: &[u8], out: &mut Vec<f32>) -> bool {
        let Ok(len) = i32::try_from(pkt.len()) else { return false };
        // SAFETY: `buf` holds 5760 frames (120 ms at 48 kHz, the largest Opus packet) of
        // `channels` samples, as passed; `pkt` holds `len` bytes.
        let n = unsafe { opusic_sys::opus_decode_float(self.dec, pkt.as_ptr(), len, self.buf.as_mut_ptr(), 5760, 0) };
        if n < 0 {
            return false;
        }
        let pcm = &self.buf[..n as usize * self.channels];
        if self.gain == 1.0 {
            out.extend_from_slice(pcm);
        } else {
            out.extend(pcm.iter().map(|&x| x * self.gain));
        }
        true
    }
}

impl Drop for OpusDec {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create, destroyed once.
        unsafe { opusic_sys::opus_decoder_destroy(self.dec) }
    }
}

/// Matroska's Vorbis private data (three Xiph-laced header packets) as symphonia wants it:
/// the identification header followed by the setup header.
fn vorbis_headers(p: &[u8]) -> Option<Vec<u8>> {
    if *p.first()? != 2 {
        return None;
    }
    let mut i = 1;
    let mut sizes = [0usize; 2];
    for s in sizes.iter_mut() {
        loop {
            let b = *p.get(i)?;
            i += 1;
            *s += b as usize;
            if b != 255 {
                break;
            }
        }
    }
    let ident = p.get(i..i + sizes[0])?;
    let setup = p.get(i + sizes[0] + sizes[1]..)?;
    Some([ident, setup].concat())
}

/// Opens a WAV, MP3, FLAC or Ogg file with Symphonia: its header is read and checked.
pub fn open_sound(path: &Path) -> Result<Box<dyn symphonia::core::formats::FormatReader>> {
    use symphonia::core::errors::Error as SymErr;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::probe::Hint;
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    Ok(super::guard::catch(|| symphonia::default::get_probe().format(&hint, mss, &Default::default(), &Default::default()))
        .map_err(|m| damaged_sound(path, m))?
        .map_err(|e| {
            let detected = sniff_file(path);
            // A format Retina reads whose header ends early or does not parse is damage, not an
            // unsupported container.
            match e {
                SymErr::IoError(e) if super::mp4::is_sound(&detected) && e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    anyhow!("the audio of {} is damaged: the file ends inside its header", path.display())
                }
                e @ (SymErr::IoError(_) | SymErr::DecodeError(_)) if super::mp4::is_sound(&detected) => damaged_sound(path, e.to_string()),
                _ => Unsupported { what: "audio file", detected, path: path.to_path_buf() }.into(),
            }
        })?
        .format)
}

/// Symphonia's readers and decoders panic on some damaged files (a WAV with a sample rate of 0,
/// an index out of bounds): every call into them is contained, and reported as this.
fn damaged_sound(path: &Path, msg: String) -> anyhow::Error {
    anyhow!("the audio of {} is damaged: the decoder failed ({msg})", path.display())
}

fn decode_other(path: &Path, sink: &mut dyn Sink) -> Result<Stream> {
    use symphonia::core::errors::Error as SymErr;
    let damaged = |msg: String| damaged_sound(path, msg);
    let mut fmt = open_sound(path)?;
    let track = fmt.default_track().ok_or_else(|| anyhow!("{} has no audio track", path.display()))?.clone();
    let rate = track.codec_params.sample_rate.unwrap_or(48_000);
    let channels = track.codec_params.channels.map(|c| c.count()).unwrap_or(1);
    // The next packet of the track; `None` at the end. A demux error is damage, not the end
    // (the end of a truncated file is an unexpected EOF, which ends the stream).
    let tid = track.id;
    let mut next = || -> Result<Option<Packet>> {
        loop {
            match super::guard::catch(|| fmt.next_packet()).map_err(damaged)? {
                Ok(p) if p.track_id() != tid => continue,
                Ok(p) => return Ok(Some(p)),
                Err(SymErr::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(SymErr::ResetRequired) => return Ok(None),
                Err(e) => bail!("the audio of {} is damaged: {e}", path.display()),
            }
        }
    };
    if track.codec_params.codec == CODEC_TYPE_OPUS {
        let extra = track.codec_params.extra_data.as_deref().unwrap_or(&[]);
        // OpusHead (little endian): channels at 9, output gain (Q7.8 dB) at 16, mapping family at 18.
        let (ch, gain_q8, mapping) = if extra.len() >= 19 && extra.starts_with(b"OpusHead") {
            (extra[9] as usize, i16::from_le_bytes([extra[16], extra[17]]), extra[18])
        } else {
            (channels, 0, 0)
        };
        if ch > 2 || mapping != 0 {
            return Err(Unsupported {
                what: "audio",
                detected: format!("multichannel opus ({ch} channels, mapping family {mapping})"),
                path: path.to_path_buf(),
            }
            .into());
        }
        let channels = ch.max(1);
        // Ogg Opus pre-skip.
        let pre = track.codec_params.delay.unwrap_or(0) as u64;
        // The last page's granule position says where the sound ends: the encoder pads the
        // final packet to a whole frame, and that padding is not part of the stream.
        // Symphonia counts every decoded frame (pre-skip and padding included) when it could
        // read the last page, and reports the padding separately.
        let cp = &track.codec_params;
        let end = match (cp.n_frames, cp.padding) {
            (Some(n), Some(p)) if p > 0 && n > pre + p as u64 => n - p as u64,
            _ => u64::MAX,
        };
        let mut map = Mapper::new(sink, Box::new(move |_| vec![Item::Range(pre, end)]));
        map.source = path.display().to_string();
        let mut dec = OpusDec::new(channels, gain_q8)?;
        let mut block = vec![];
        while let Some(pkt) = next()? {
            block.clear();
            if dec.decode(&pkt.data, &mut block) {
                map.push(48_000, channels, &block)?;
            }
        }
        map.finish(48_000, channels)?;
        return Ok(Stream { channel_mask: 0, rate: 48_000, channels, codec: "opus".into(), offset_s: 0.0 });
    }
    let codec_name = symphonia::default::get_codecs().get_codec(track.codec_params.codec).map(|d| d.short_name.to_string()).unwrap_or_else(|| "unknown".into());
    let mut dec = super::guard::catch(|| symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()))
        .map_err(damaged)?
        .map_err(|_| Unsupported { what: "audio", detected: codec_name.clone(), path: path.to_path_buf() })?;
    // An MPEG audio file states its encoder delay and end padding in its Xing/Info (LAME) tag:
    // they are removed here, once, before anything measures or cuts the sound, as libavformat
    // does (its `skip_samples` at the start, and the padding window it discards before the
    // frame count the tag states; audio past that count, as in files joined end to end, is
    // kept). Without the tag every decoded sample is sound, as FFmpeg decodes it.
    let plan = match (track.codec_params.codec == CODEC_TYPE_MP3).then(|| mp3_gapless(path)).flatten() {
        Some(Mp3Gapless { skip, window: Some((first, last)) }) => vec![Item::Range(skip, first.max(skip)), Item::Range(last.max(skip), u64::MAX)],
        Some(Mp3Gapless { skip, window: None }) => vec![Item::Range(skip, u64::MAX)],
        None => vec![Item::Range(0, u64::MAX)],
    };
    let mut map = Mapper::new(sink, Box::new(move |_| plan.clone()));
    map.source = path.display().to_string();
    let mut mask = None;
    let mut sb = Interleave::default();
    while let Some(pkt) = next()? {
        let mut out: Option<(u32, usize)> = None;
        super::guard::catch(|| {
            if let Ok(buf) = dec.decode(&pkt) {
                let spec = *buf.spec();
                let bits = spec.channels.bits();
                mask = Some(if mask.is_none_or(|m| m == bits) { bits } else { 0 });
                let ch = spec.channels.count().max(1);
                sb.take(buf);
                out = Some((spec.rate, ch));
            }
        })
        .map_err(damaged)?;
        if let Some((r, ch)) = out {
            map.push(r, ch, sb.last())?;
        }
    }
    map.finish(rate, channels)?;
    Ok(Stream { channel_mask: mask.unwrap_or(0), rate: map.rate, channels: map.channels, codec: codec_name, offset_s: 0.0 })
}

/// What an MP3's Xing/Info tag says to drop: the first `skip` decoded samples, and the decoded
/// samples in `window` (`[first, last)`, counted from the first decoded sample).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mp3Gapless {
    pub skip: u64,
    pub window: Option<(u64, u64)>,
}

/// The gapless information of an MPEG audio file, read as libavformat reads it
/// (`mp3_parse_info_tag`): the first Layer III frame after any ID3v2 tag, its Xing or Info
/// header (at the offset its side information takes), and the encoder delays of a LAME, Lavf
/// or Lavc extension, whatever that extension's checksum says. The decoder adds 529 samples of
/// delay. `None`: no such tag (every decoded sample is sound).
pub fn mp3_gapless(path: &Path) -> Option<Mp3Gapless> {
    let f = std::fs::File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    // Every ID3v2 tag at the start, one after another (libavformat reads them all); the first
    // frame header must sit exactly where they end, or the file has no gapless information
    // libavformat would read.
    let mut at = 0u64;
    loop {
        let mut h = [0u8; 10];
        if super::read_exact_at(&f, &mut h, at).is_err() || &h[..3] != b"ID3" {
            break;
        }
        let len = h[6..10].iter().fold(0u64, |v, &b| v << 7 | (b & 0x7F) as u64);
        at += 10 + len + if h[5] & 0x10 != 0 { 10 } else { 0 };
    }
    let mut head = vec![0u8; (size.saturating_sub(at)).min(4096) as usize];
    super::read_exact_at(&f, &mut head, at).ok()?;
    let u32_at = |b: &[u8], p: usize| b.get(p..p + 4).map(|x| u32::from_be_bytes(x.try_into().unwrap()));
    // The frame header: sync, a version, Layer III, a valid bit rate and sample rate.
    let p = 0usize;
    let h = u32_at(&head, p)?;
    if !(h >> 21 == 0x7FF && (h >> 19) & 3 != 1 && (h >> 17) & 3 == 1 && !matches!((h >> 12) & 15, 0 | 15) && (h >> 10) & 3 != 3) {
        return None;
    }
    let lsf = (h >> 19) & 3 != 3;
    let mono = (h >> 6) & 3 == 3;
    let spf: u64 = if lsf { 576 } else { 1152 };
    let o = p + 4 + [[32, 17], [17, 9]][lsf as usize][mono as usize];
    if !matches!(head.get(o..o + 4), Some(b"Xing") | Some(b"Info")) {
        return None;
    }
    let flags = u32_at(&head, o + 4)?;
    let mut q = o + 8;
    let mut frames = 0u64;
    if flags & 1 != 0 {
        frames = u32_at(&head, q)? as u64;
        q += 4;
    }
    if flags & 2 != 0 {
        // A file much larger than the tag says (over 1/16 more) is several files joined end to
        // end: libavformat then ignores the frame count, so no padding window applies.
        // The bytes after the frame header, as libavformat counts them.
        let stated = u32_at(&head, q)? as u64;
        let size = size.saturating_sub(at + 4);
        if stated > 0 && size > stated && size - stated > stated.min(size) >> 4 {
            frames = 0;
        }
        q += 4;
    }
    q += if flags & 4 != 0 { 100 } else { 0 } + if flags & 8 != 0 { 4 } else { 0 };
    let version = head.get(q..q + 4)?;
    if !matches!(version, b"LAME" | b"Lavf" | b"Lavc") {
        return None;
    }
    // Version (9), revision and VBR method, low pass, peak (4), two gains (2 each), flags,
    // bit rate: then 12 bits of encoder delay and 12 of end padding.
    let d = head.get(q + 21..q + 24)?;
    let v = (d[0] as u64) << 16 | (d[1] as u64) << 8 | d[2] as u64;
    let (start_pad, end_pad) = (v >> 12, v & 0xFFF);
    let skip = start_pad + 529;
    let window = (frames > 0).then(|| ((frames * spf + 529).saturating_sub(end_pad), frames * spf)).filter(|(a, b)| a < b);
    Some(Mp3Gapless { skip, window })
}

fn sniff_file(path: &Path) -> String {
    let mut h = [0u8; 12];
    let n = std::fs::File::open(path).and_then(|mut f| std::io::Read::read(&mut f, &mut h)).unwrap_or(0);
    super::mp4::sniff(&h[..n]).to_string()
}

// ---- analysis ----

pub struct AudioOpts {
    /// Below this level (dBFS, 10 ms windows) the audio counts as silent.
    pub silence_db: f64,
    /// Shortest silence reported, seconds.
    pub min_silence_s: f64,
    /// How many peaks to report.
    pub peaks: usize,
}

impl Default for AudioOpts {
    fn default() -> Self {
        AudioOpts { silence_db: -50.0, min_silence_s: 0.3, peaks: 12 }
    }
}

/// Clipping threshold: -0.5 dBFS.
pub const CLIP_LEVEL: f32 = 0.944_061;

fn db(x: f64) -> f64 {
    if x <= 1e-10 {
        -200.0
    } else {
        20.0 * x.log10()
    }
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}
fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Running loudness statistics: 10 ms windows (RMS and peak), the overall RMS and peak, and
/// clipping runs per channel. Energy is the mean of the channels' squared samples, not the
/// square of their mix: two channels in opposite phase are loud, not silent. Memory grows
/// with the number of windows (100 a second, 16 bytes each: about 5.8 MB per hour of audio),
/// not with the samples. Silences are found in windows and their two ends are then placed to
/// the sample (how many quiet samples each window starts and ends with is kept), so a silence
/// of exactly the shortest length counts wherever it starts.
pub struct Analyzer {
    rate: u32,
    c: usize,
    win: usize,
    // The window being filled.
    w_sq: f64,
    w_pk: f32,
    w_n: usize,
    wins: Vec<f64>,
    wpeaks: Vec<f32>,
    /// The energy under which a frame (the mean of its channels' squares) is quiet.
    quiet_sq: f64,
    /// Quiet frames at the start of the window being filled (counted until a loud one
    /// comes, `w_loud`), and at its end so far.
    w_lead: u16,
    w_tail: u16,
    w_loud: bool,
    /// For every window: how many quiet frames it starts with and ends with.
    edges: Vec<[u16; 2]>,
    sum_sq: f64,
    /// Squared samples of each channel, and of the mono mix.
    ch_sq: Vec<f64>,
    mono_sq: f64,
    frames: u64,
    peak: f32,
    runs: Vec<u64>,
    /// Start frames of the first 20 clipping runs of each channel, and how many runs in all.
    clip_first: Vec<Vec<u64>>,
    clip_count: usize,
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl Analyzer {
    pub fn new() -> Analyzer {
        Analyzer::with(&AudioOpts::default())
    }

    /// An analyzer that places the ends of silences to the sample for the threshold of `o`
    /// (the one to pass to [`Analyzer::finish`]).
    pub fn with(o: &AudioOpts) -> Analyzer {
        let quiet = 10f64.powf(o.silence_db / 20.0);
        Analyzer {
            quiet_sq: quiet * quiet,
            w_lead: 0,
            w_tail: 0,
            w_loud: false,
            edges: vec![],
            rate: 48_000,
            c: 1,
            win: 480,
            w_sq: 0.0,
            w_pk: 0.0,
            w_n: 0,
            wins: vec![],
            wpeaks: vec![],
            sum_sq: 0.0,
            ch_sq: vec![0.0],
            mono_sq: 0.0,
            frames: 0,
            peak: 0.0,
            runs: vec![0],
            clip_first: vec![vec![]],
            clip_count: 0,
        }
    }

    fn close_window(&mut self) {
        if self.w_n > 0 {
            self.wins.push((self.w_sq / self.w_n as f64).sqrt());
            self.wpeaks.push(self.w_pk);
            self.edges.push([self.w_lead, self.w_tail]);
            (self.w_sq, self.w_pk, self.w_n) = (0.0, 0.0, 0);
            (self.w_lead, self.w_tail, self.w_loud) = (0, 0, false);
        }
    }

    fn end_run(&mut self, ch: usize, at: u64) {
        let run = self.runs[ch];
        if run >= 3 {
            self.clip_count += 1;
            if self.clip_first[ch].len() < 20 {
                self.clip_first[ch].push(at - run);
            }
        }
        self.runs[ch] = 0;
    }

    /// The `audio` section of `info`, `analyze` and `qa`.
    pub fn finish(mut self, codec: &str, o: &AudioOpts) -> Value {
        self.close_window();
        for ch in 0..self.c {
            let f = self.frames;
            self.end_run(ch, f);
        }
        let rate = self.rate.max(1);
        let dur = self.frames as f64 / rate as f64;
        let wins = &self.wins;
        let wdb: Vec<f64> = wins.iter().map(|&r| db(r)).collect();
        let rms = (self.sum_sq / self.frames.max(1) as f64).sqrt();
        let peak = self.peak as f64;
        let wt = self.win as f64 / rate as f64;

        // Silences: runs of quiet windows, each one extended to the sample by the quiet
        // frames that end the window before it and start the window after it, at least
        // `min_silence_s` long. The length is compared in samples: in seconds, 0.58 - 0.28 is
        // a hair under 0.3.
        let min_run = (o.min_silence_s * rate as f64 - 1e-6).ceil().max(0.0) as u64;
        let exact = (10f64.powf(o.silence_db / 20.0).powi(2) - self.quiet_sq).abs() <= self.quiet_sq * 1e-9;
        let edge = |k: usize, side: usize| if exact { self.edges.get(k).map_or(0, |e| e[side] as u64) } else { 0 };
        let mut silences: Vec<[f64; 2]> = vec![];
        let mut k = 0;
        while k < wdb.len() {
            let s = k;
            while k < wdb.len() && wdb[k] < o.silence_db {
                k += 1;
            }
            // Frames [a, b): the quiet windows s..k (none when k == s: then only the quiet
            // frames on both sides of the boundary between two loud windows).
            let a = (s * self.win) as u64 - if s > 0 { edge(s - 1, 1) } else { 0 };
            let b = ((k * self.win) as u64).min(self.frames) + if k < wdb.len() { edge(k, 0) } else { 0 };
            if b > a && b - a >= min_run && (k > s || s > 0) {
                silences.push([r3(a as f64 / rate as f64), r3((b as f64 / rate as f64).min(dur))]);
            }
            if k == s || k < wdb.len() {
                k += 1;
            }
        }
        let silent: f64 = silences.iter().map(|s| s[1] - s[0]).sum::<f64>() + 0.0;
        // Active segments: the gaps between silences.
        let mut active: Vec<[f64; 2]> = vec![];
        let mut t = 0.0;
        for s in &silences {
            if s[0] - t > 0.05 {
                active.push([r3(t), s[0]]);
            }
            t = s[1];
        }
        if dur - t > 0.05 {
            active.push([r3(t), r3(dur)]);
        }
        // Peaks: windows much louder than the half second before them (onsets, hits, beats),
        // ranked by loudness, at least 250 ms apart.
        let mut cands: Vec<(f64, usize, f64)> = vec![];
        let back = 50usize;
        for i in 1..wins.len() {
            if wdb[i] < o.silence_db + 10.0 {
                continue;
            }
            let lo = i.saturating_sub(back);
            let mut prev: Vec<f64> = wins[lo..i].to_vec();
            prev.sort_by(|a, b| a.total_cmp(b));
            let base = prev[prev.len() / 2];
            let rise = wdb[i] - db(base);
            let local_max = (i + 1 >= wins.len() || wins[i] >= wins[i + 1]) && wins[i] >= wins[i - 1];
            if rise >= 6.0 && local_max {
                cands.push((wdb[i], i, db(self.wpeaks[i] as f64)));
            }
        }
        cands.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut peaks: Vec<(usize, f64, f64)> = vec![];
        for (rms_db, i, pk) in cands {
            if peaks.iter().all(|p| (p.0 as f64 - i as f64).abs() * wt >= 0.25) {
                peaks.push((i, rms_db, pk));
                if peaks.len() >= o.peaks {
                    break;
                }
            }
        }
        peaks.sort_by_key(|p| p.0);
        // Clipping: runs of at least 3 consecutive samples at or above -0.5 dBFS, per channel.
        let mut clip_at: Vec<f64> = self.clip_first.iter().flatten().map(|&f| f as f64 / rate as f64).collect();
        clip_at.sort_by(|a, b| a.total_cmp(b));
        let is_muted = peak < 0.001; // below -60 dBFS everywhere
        let n = self.frames.max(1) as f64;
        let channel_rms: Vec<f64> = self.ch_sq.iter().map(|s| r1(db((s / n).sqrt()))).collect();
        let mono_rms = r1(db((self.mono_sq / n).sqrt()));
        let mut v = json!({
            "codec": codec,
            "sample_rate": rate,
            "channels": self.c,
            "duration_s": r3(dur),
            "rms_db": r1(db(rms)),
            "peak_db": r1(db(peak)),
            "silent_pct": r1(if dur > 0.0 { 100.0 * silent / dur } else { 0.0 }),
            "is_muted": is_muted,
            "clipping_count": self.clip_count,
            "clipping_at_s": clip_at.iter().take(20).map(|t| r3(*t)).collect::<Vec<_>>(),
            "silences": silences,
            "active_segments": active,
            "peaks": peaks.iter().map(|&(i, r, pk)| json!({"t_s": r3(i as f64 * wt), "db": r1(pk), "rms_db": r1(r)})).collect::<Vec<_>>(),
            "units": format!("dBFS; times in seconds from the first video frame. offset_s: where the audio track starts relative to that frame (positive: after it). rms_db: over all channels (the mean of their energies), so channels in opposite phase are not silence; channel_rms_db: each channel; mono_rms_db: their mix, far below rms_db when the channels cancel. silences: spans quieter than {} dBFS for at least {} s; active_segments: the rest; peaks: loudest onsets (t_s, sample peak db); clipping_count: runs of 3 or more consecutive samples of one channel at or above -0.5 dBFS (shorter runs are not counted).", o.silence_db, o.min_silence_s),
        });
        if self.c > 1 && self.c <= 8 {
            v["channel_rms_db"] = json!(channel_rms);
            v["mono_rms_db"] = json!(mono_rms);
        }
        v
    }
}

impl Sink for Analyzer {
    fn start(&mut self, rate: u32, channels: usize) {
        self.rate = rate.max(1);
        self.c = channels.max(1);
        self.win = (self.rate as usize / 100).max(1); // 10 ms
        self.runs = vec![0; self.c];
        self.ch_sq = vec![0.0; self.c];
        self.clip_first = vec![vec![]; self.c];
    }

    fn push(&mut self, samples: &[f32]) -> Result<()> {
        let c = self.c;
        for f in samples.chunks_exact(c) {
            let m = f.iter().sum::<f32>() / c as f32;
            self.mono_sq += (m as f64) * (m as f64);
            let mut sq = 0.0;
            for (ch, x) in f.iter().enumerate() {
                let a = x.abs();
                let x2 = (*x as f64) * (*x as f64);
                sq += x2;
                self.ch_sq[ch] += x2;
                self.w_pk = self.w_pk.max(a);
                self.peak = self.peak.max(a);
                if a >= CLIP_LEVEL {
                    self.runs[ch] += 1;
                } else if self.runs[ch] > 0 {
                    let at = self.frames;
                    self.end_run(ch, at);
                }
            }
            let sq = sq / c as f64;
            if sq < self.quiet_sq {
                self.w_tail = self.w_tail.saturating_add(1);
                if !self.w_loud {
                    self.w_lead = self.w_lead.saturating_add(1);
                }
            } else {
                self.w_loud = true;
                self.w_tail = 0;
            }
            self.sum_sq += sq;
            self.w_sq += sq;
            self.w_n += 1;
            self.frames += 1;
            if self.w_n == self.win {
                self.close_window();
            }
        }
        Ok(())
    }
}

/// The `audio` section of `info`, `analyze` and `qa` for audio in memory.
pub fn analyze(p: &Pcm, o: &AudioOpts) -> Value {
    let mut a = Analyzer::with(o);
    a.start(p.rate, p.channels);
    let _ = a.push(&p.samples[..p.samples.len() / p.channels.max(1) * p.channels.max(1)]);
    a.finish(&p.codec, o)
}

// ---- conversion and output ----

/// Windowed-sinc resampling of interleaved audio. Both rates must be in [`RATES`], and the
/// output within [`MAX_PCM_SAMPLES`].
pub fn resample(p: &Pcm, rate: u32) -> Result<Pcm> {
    if !RATES.contains(&p.rate) || !RATES.contains(&rate) {
        bail!("cannot resample {} Hz to {rate} Hz: rates from 1000 to 768000 Hz are supported", p.rate);
    }
    if rate == p.rate || p.samples.is_empty() {
        return Ok(Pcm { rate, ..p.clone() });
    }
    if p.channels > 8 {
        return resample(&remix(p, 2), rate);
    }
    let c = p.channels.max(1);
    let ratio = rate as f64 / p.rate as f64;
    let n_in = p.frames();
    let n_out = ((n_in as f64) * ratio).round() as usize;
    if n_out.saturating_mul(c) > MAX_PCM_SAMPLES {
        bail!("the audio is too long to resample in memory ({:.1} h at {rate} Hz): cut it first", n_out as f64 / rate as f64 / 3600.0);
    }
    let cutoff = ratio.min(1.0) * 0.95;
    let support = 16.0 / cutoff;
    // Kernel table: Hann-windowed sinc sampled every 1/256 input sample.
    const RES: f64 = 256.0;
    let tlen = (support * RES).ceil() as usize + 2;
    let table: Vec<f64> = (0..tlen)
        .map(|k| {
            let d = k as f64 / RES;
            if d >= support {
                return 0.0;
            }
            let x = d * cutoff;
            let sinc = if x < 1e-9 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
            sinc * 0.5 * (1.0 + (std::f64::consts::PI * d / support).cos())
        })
        .collect();
    let reach = support.ceil() as i64;
    let mut out = vec![0f32; n_out * c];
    for j in 0..n_out {
        let t = j as f64 / ratio;
        let center = t.floor() as i64;
        let lo = (center - reach).max(0);
        let hi = (center + reach + 1).min(n_in as i64);
        let mut acc = [0f64; 8];
        let mut wsum = 0.0;
        for i in lo..hi {
            let k = ((i as f64 - t).abs() * RES) as usize;
            let w = if k < tlen { table[k] } else { 0.0 };
            if w == 0.0 {
                continue;
            }
            wsum += w;
            let base = i as usize * c;
            for ch in 0..c {
                acc[ch] += w * p.samples[base + ch] as f64;
            }
        }
        for ch in 0..c {
            out[j * c + ch] = if wsum.abs() > 1e-9 { (acc[ch] / wsum) as f32 } else { 0.0 };
        }
    }
    Ok(Pcm { channel_mask: p.channel_mask, rate, channels: c, samples: out, codec: p.codec.clone() })
}

/// A mask identifies both the speakers and their order in interleaved PCM.
/// Never infer an LFE from the channel count (6.0 and 5.1 both have six).
fn layout(p: &Pcm) -> Option<&'static str> {
    if p.channel_mask.count_ones() as usize != p.channels {
        return None;
    }
    Some(match p.channel_mask {
        0xb => "2.1",
        0xf => "3.1",
        0x103 => "3.0(back)",
        0xff => "7.1(wide)",
        0x737 => "octagonal",
        0x7 => "3.0",
        0x33 | 0x603 => "quad",
        0x107 => "4.0",
        0x10f => "4.1",
        0x37 | 0x607 => "5.0",
        0x3f | 0x60f => "5.1",
        0x137 | 0x707 => "6.0",
        0x13f | 0x70f => "6.1",
        0x637 => "7.0",
        0x63f => "7.1",
        _ => return None,
    })
}

fn stereo_matrix(p: &Pcm) -> Vec<[f32; 2]> {
    let c = std::f32::consts::FRAC_1_SQRT_2;
    let mut m = vec![[1., 0.], [0., 1.]];
    if layout(p).is_some() {
        for bit in 2..=10 {
            if p.channel_mask & (1 << bit) == 0 {
                continue;
            }
            m.push(match bit {
                2 => [c, c],   // front centre
                3 => [0., 0.], // LFE
                4 | 6 | 9 => [c, 0.],
                5 | 7 | 10 => [0., c],
                8 => [0.5, 0.5], // back centre
                _ => unreachable!(),
            });
        }
    } else {
        // Preserve a possible front pair (even in opposite phase). Give all
        // other channels a shared contribution on both sides.
        m.resize(p.channels, [c / 2.; 2]);
    }
    let top = (0..2).map(|o| m.iter().map(|g| g[o]).sum::<f32>()).fold(1.0f32, f32::max);
    m.into_iter().map(|g| [g[0] / top, g[1] / top]).collect()
}

pub fn downmix_note(p: &Pcm, mono: bool) -> Option<String> {
    if p.channels <= 2 {
        return None;
    }
    let target = if mono { "mono via stereo" } else { "stereo" };
    Some(match layout(p) {
        Some(name) => format!("the {name} sound was mixed down to {target} using speaker positions, omitting any LFE"),
        None => format!(
            "unknown layout for {} channels, mixed down to {target} assuming the first two are left and right and including all others on both sides",
            p.channels
        ),
    })
}

/// Mix to mono or stereo, preserving front separation and averaging the
/// resulting stereo pair for mono.
pub fn remix(p: &Pcm, channels: usize) -> Pcm {
    if channels == p.channels {
        return p.clone();
    }
    let dup = |mono: Vec<f32>| -> Vec<f32> { mono.iter().flat_map(|&m| std::iter::repeat_n(m, channels)).collect() };
    if p.channels <= 2 || !(1..=2).contains(&channels) {
        let samples = if channels == 1 { p.mono() } else { dup(p.mono()) };
        return Pcm { channel_mask: 0, channels, samples, rate: p.rate, codec: p.codec.clone() };
    }
    let m = stereo_matrix(p);
    let stereo = p.samples.chunks_exact(p.channels).flat_map(|f| {
        let (mut l, mut r) = (0., 0.);
        for (x, g) in f.iter().zip(&m) {
            l += x * g[0];
            r += x * g[1];
        }
        [l, r]
    });
    let samples: Vec<f32> = if channels == 2 { stereo.collect() } else { stereo.collect::<Vec<f32>>().chunks_exact(2).map(|f| (f[0] + f[1]) / 2.0).collect() };
    Pcm { channel_mask: 0, channels, samples, rate: p.rate, codec: p.codec.clone() }
}

/// One packet of silence in a track's own codec, and how long it plays (track timescale).
pub struct Silence {
    pub packet: Vec<u8>,
    pub duration: u32,
}

/// An isolated silent packet. Decoder overlap can still produce sound at a cut.
/// This helper only supplies coded data for the codecs
/// where one can be written without an encoder of that codec: AAC-LC, mono or stereo (a raw
/// data block with no spectral data), and mono or stereo Opus (zeros through libopus).
/// `None` for anything else: silence in such a track has to be decoded and encoded with it.
pub fn silence_for(t: &Track) -> Option<Silence> {
    let e = t.entry();
    // The length the track's packets have (the last one is often shorter).
    let mut counts: std::collections::HashMap<u32, usize> = Default::default();
    for s in &t.samples {
        *counts.entry(s.duration).or_default() += 1;
    }
    let duration = counts.into_iter().max_by_key(|&(d, n)| (n, d)).map(|(d, _)| d).filter(|d| *d > 0)?;
    match t.codec() {
        "aac" => {
            // AudioSpecificConfig: object type (5 bits), frequency index (4, then 24 bits of
            // frequency when it is 15), channel configuration (4), frame length flag (1).
            let c = &e.config;
            let bit = |i: usize| c.get(i / 8).map(|b| (b >> (7 - i % 8)) & 1);
            let bits = |i: usize, n: usize| (i..i + n).try_fold(0u32, |v, k| bit(k).map(|b| v << 1 | b as u32));
            let at = if bits(5, 4)? == 15 { 33 } else { 9 };
            let (object, config, short) = (bits(0, 5)?, bits(at, 4)?, bits(at + 4, 1)?);
            if object != 2 || short != 0 {
                return None;
            }
            // Bits of a raw data block: a single channel element (ID 0) or a channel pair
            // (ID 1, common window), long window, no scale factor band coded (max_sfb 0), no
            // pulse, TNS or gain control data, then the end element (ID 7).
            let zeros = match config {
                1 => 3 + 4 + 8 + 11 + 3,
                2 => 3 + 4 + 1 + 11 + 2 + 2 * (8 + 3),
                _ => return None,
            };
            let mut w = vec![0u8; (zeros + 3_usize).div_ceil(8)];
            let mut set = |i: usize| w[i / 8] |= 0x80 >> (i % 8);
            if config == 2 {
                set(2); // ID_CPE
                set(7); // common_window
            }
            (zeros..zeros + 3).for_each(&mut set); // ID_END
            Some(Silence { packet: w, duration })
        }
        "opus" => {
            use opusic_sys::*;
            let c = &e.config;
            let ch = if c.len() >= 2 { c[1] as usize } else { e.channels as usize };
            if !(1..=2).contains(&ch) || c.get(10).is_some_and(|m| *m != 0) || t.timescale != 48_000 || duration != 960 {
                return None;
            }
            let mut err = 0;
            // SAFETY: plain libopus calls on an encoder that lives for this block; the input
            // holds one 20 ms frame for `ch` channels and the output buffer its stated size.
            unsafe {
                let enc = opus_encoder_create(48_000, ch as i32, OPUS_APPLICATION_AUDIO, &mut err);
                if enc.is_null() || err != OPUS_OK {
                    return None;
                }
                let zeros = vec![0f32; 960 * ch];
                let mut out = vec![0u8; 4000];
                let mut n = -1;
                // The third packet: the encoder has settled on silence by then.
                for _ in 0..3 {
                    n = opus_encode_float(enc, zeros.as_ptr(), 960, out.as_mut_ptr(), out.len() as i32);
                }
                opus_encoder_destroy(enc);
                (n > 0).then(|| Silence { packet: out[..n as usize].to_vec(), duration })
            }
        }
        _ => None,
    }
}

/// Write 16-bit PCM WAV, through a new temporary file renamed into place (a failed write leaves
/// no partial file and never replaces `path` half way; see [`super::TempFile`]). A WAV cannot
/// hold more than 4 GiB of samples: longer audio is refused.
pub fn write_wav(p: &Pcm, path: &Path) -> Result<()> {
    use std::io::Write;
    let c = p.channels.max(1) as u16;
    let data_len = p.samples.len() as u64 * 2;
    if data_len + 36 > u32::MAX as u64 {
        bail!(
            "the audio is too long for a WAV file ({:.1} h at {} Hz, {} channels is over 4 GiB): pass --rate 16000 --mono or cut it first",
            p.duration_s() / 3600.0,
            p.rate,
            c
        );
    }
    let mut b = Vec::with_capacity(44);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&c.to_le_bytes());
    b.extend_from_slice(&p.rate.to_le_bytes());
    b.extend_from_slice(&(p.rate * c as u32 * 2).to_le_bytes());
    b.extend_from_slice(&(c * 2).to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(data_len as u32).to_le_bytes());
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d)?;
    }
    let res = (|| -> Result<()> {
        let mut tmp = super::TempFile::new(path)?;
        let mut w = std::io::BufWriter::with_capacity(1 << 20, tmp.file());
        w.write_all(&b)?;
        for x in &p.samples {
            // The scale FLAC and 16-bit sources use: 16-bit audio comes back exactly.
            w.write_all(&((*x as f64 * 32768.0).round().clamp(-32768.0, 32767.0) as i16).to_le_bytes())?;
        }
        w.flush()?;
        drop(w);
        tmp.persist(path)?;
        Ok(())
    })();
    res.with_context(|| format!("write {}", path.display()))
}

/// Opus bitrates accepted, bits per second (libopus's own range).
pub const OPUS_BITRATES: std::ops::RangeInclusive<i32> = 6_000..=510_000;

/// Encode to Opus (48 kHz, mono or stereo, 20 ms frames) as an MP4 track. Its priming is
/// stated the way the Opus-in-ISOBMFF mapping asks: `PreSkip` in `dOps` and the same number
/// of samples as the media time of the edit.
pub fn opus_track(p: &Pcm, bitrate: i32) -> Result<OutTrack> {
    opus_track_with(p, bitrate, &OpusOpts::default())
}

/// FFmpeg's libopus options; `None`: the encoder's own default.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpusOpts {
    /// `OPUS_APPLICATION_*`.
    pub application: Option<i32>,
    /// Variable bit rate, and whether it is constrained.
    pub vbr: Option<(bool, bool)>,
    /// 0 to 10.
    pub complexity: Option<i32>,
}

impl OpusOpts {
    pub fn application(name: &str) -> Option<i32> {
        use opusic_sys::*;
        Some(match name {
            "audio" | "2049" => OPUS_APPLICATION_AUDIO,
            "voip" | "2048" => OPUS_APPLICATION_VOIP,
            "lowdelay" | "2051" => OPUS_APPLICATION_RESTRICTED_LOWDELAY,
            _ => return None,
        })
    }
}

/// [`opus_track`] with encoder settings.
pub fn opus_track_with(p: &Pcm, bitrate: i32, o: &OpusOpts) -> Result<OutTrack> {
    let src = remix(&resample(p, 48_000)?, p.channels.clamp(1, 2));
    encode_opus(src, p.rate, bitrate, true, o)
}

/// A 48 kHz mono or stereo timeline encoded to Opus and presented for `len` movie ticks from
/// its first sample. Chromium 159 and Firefox 162 discard the edit's media time *and*
/// `PreSkip` when they play Opus in MP4, while libavformat 62/63 and Retina discard the edit's
/// media time only: a 1 ms click at the start was lost in both browsers. `PreSkip` is
/// therefore 0 and the edit alone skips the encoder delay; every one of these readers then
/// starts on the first sample (a reader that ignores edit lists plays 6.5 ms of priming).
pub fn opus_exact(p: Pcm, bitrate: i32, len: u64) -> Result<OutTrack> {
    debug_assert_eq!(p.rate, 48000);
    let mut t = encode_opus(p, 48000, bitrate, false, &OpusOpts::default())?;
    if let Some(e) = t.edits.first_mut() {
        e.0 = e.0.min(len);
    }
    Ok(t)
}

const OPUS_LONG: usize = 960; // 20 ms

/// `state_preskip`: write the encoder delay in `dOps` as well as in the edit.
fn encode_opus(src: Pcm, input_rate: u32, bitrate: i32, state_preskip: bool, o: &OpusOpts) -> Result<OutTrack> {
    use opusic_sys::*;
    if !OPUS_BITRATES.contains(&bitrate) {
        bail!("Opus bitrate {bitrate} b/s is out of range (6000 to 510000)");
    }
    let c = src.channels;
    let mut err = 0;
    // SAFETY: plain constructor; the result is checked before use and destroyed by Guard.
    let enc = unsafe { opus_encoder_create(48_000, c as i32, o.application.unwrap_or(OPUS_APPLICATION_AUDIO), &mut err) };
    if enc.is_null() || err != OPUS_OK {
        bail!("Opus encoder: error {err}");
    }
    struct Guard(*mut OpusEncoder);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { opus_encoder_destroy(self.0) }
        }
    }
    let _g = Guard(enc);
    let mut lookahead: i32 = 0;
    // SAFETY: `enc` is a live encoder; the requests take an i32 and an *mut i32.
    let (set, get) =
        unsafe { (opus_encoder_ctl(enc, OPUS_SET_BITRATE_REQUEST, bitrate), opus_encoder_ctl(enc, OPUS_GET_LOOKAHEAD_REQUEST, &mut lookahead as *mut i32)) };
    if set != OPUS_OK || get != OPUS_OK {
        bail!("Opus encoder: cannot set the bitrate to {bitrate} b/s (error {set}, {get})");
    }
    let settings = [
        (OPUS_SET_VBR_REQUEST, o.vbr.map(|v| v.0 as i32)),
        (OPUS_SET_VBR_CONSTRAINT_REQUEST, o.vbr.map(|v| v.1 as i32)),
        (OPUS_SET_COMPLEXITY_REQUEST, o.complexity),
    ];
    for (request, v) in settings {
        // SAFETY: `enc` is a live encoder; these requests take an i32.
        if let Some(r) = v.map(|v| unsafe { opus_encoder_ctl(enc, request, v) }).filter(|&r| r != OPUS_OK) {
            bail!("Opus encoder: setting {request} refused (error {r})");
        }
    }
    let total = src.frames();
    let preskip = lookahead.max(0) as usize;
    let end = total + preskip;
    let mut pcm = src.samples;
    pcm.try_reserve_exact((preskip + OPUS_LONG) * c).context("not enough memory for Opus padding")?;
    pcm.resize((end + OPUS_LONG) * c, 0.);
    let mut out = vec![0u8; 4000];
    let mut samples = vec![];
    let mut pos = 0;
    while pos < end {
        let f = &pcm[pos * c..(pos + OPUS_LONG) * c];
        pos += OPUS_LONG;
        // SAFETY: `f` holds OPUS_LONG frames of `c` channels; `out` holds out.len() bytes.
        let n = unsafe { opus_encode_float(enc, f.as_ptr(), OPUS_LONG as i32, out.as_mut_ptr(), out.len() as i32) };
        if n < 0 {
            bail!("Opus encode: error {n}");
        }
        samples.push(OutSample { src: Src::Mem(out[..n as usize].to_vec()), size: n as u32, duration: OPUS_LONG as u32, cto: 0, sync: true });
    }
    // 15 movie ticks a sample: the edit is the sound to the sample.
    let dur = total as u64 * (mux::MOVIE_TIMESCALE / 48_000) as u64;
    Ok(OutTrack {
        kind: Kind::Audio,
        timescale: 48_000,
        entry: mux::opus_entry(c as u16, input_rate, if state_preskip { preskip as u16 } else { 0 }),
        samples,
        edits: vec![(dur, preskip as i64)],
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    })
}
