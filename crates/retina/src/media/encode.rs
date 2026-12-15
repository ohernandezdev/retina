//! H.264 encoding with the statically linked OpenH264 (Constrained Baseline, constant QP),
//! written to MP4 by [`super::mux`].

use super::frame::{self, Yuv};
use super::mp4::{Kind, Mp4};
use super::mux::{self, OutSample, OutTrack, Src};
use crate::util::Rgb;
use anyhow::{anyhow, bail, Result};
use openh264::encoder::{Encoder, EncoderConfig, FrameRate, IntraFramePeriod, QpRange, RateControlMode, UsageType, VuiConfig};
use openh264::formats::YUVSource;
use std::path::Path;

struct Src420<'a>(&'a Yuv);

impl YUVSource for Src420<'_> {
    fn dimensions(&self) -> (usize, usize) {
        (self.0.w, self.0.h)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.0.w, self.0.w.div_ceil(2), self.0.w.div_ceil(2))
    }
    fn y(&self) -> &[u8] {
        &self.0.y
    }
    fn u(&self) -> &[u8] {
        &self.0.u
    }
    fn v(&self) -> &[u8] {
        &self.0.v
    }
}

pub struct EncodeOpts {
    /// Constant quantiser, 0-51; lower is better. 18 is visually lossless for UI content.
    pub qp: u8,
    /// Key frame every this many frames (0: only the first).
    pub keyint: u32,
    /// Tune for screen content (sharp text, flat areas).
    pub screen: bool,
    /// Signal BT.709 colour (the source's matrix) instead of BT.601.
    pub bt709: bool,
}

impl Default for EncodeOpts {
    fn default() -> Self {
        EncodeOpts { qp: 20, keyint: 0, screen: false, bt709: false }
    }
}

/// Maximum encoded H.264 bitstream bytes buffered in memory before muxing (512 MiB).
/// Prevents long or high-bitrate `convert`/`burn` runs from exhausting RAM while accumulating
/// `Src::Mem` packets.
pub const MAX_ENCODED_BYTES: u64 = 512 << 20;

enum Enc {
    Crate(Encoder),
    Raw(super::h264raw::RawEnc),
}

pub struct H264Writer {
    enc: Enc,
    pub width: usize,
    pub height: usize,
    timescale: u32,
    fps: f64,
    frames: u64,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    samples: Vec<OutSample>,
    /// Presentation time of every frame pushed, seconds.
    pts: Vec<f64>,
    encoded_bytes: u64,
    max_encoded_bytes: u64,
    /// Sample aspect ratio to signal (SPS VUI, `pasp`, track size).
    sar: (u32, u32),
    /// `level_idc` to state instead of the encoder's (FFmpeg's `-level`).
    level: Option<u8>,
}

/// Strip an Annex B start code.
fn strip(n: &[u8]) -> &[u8] {
    if n.starts_with(&[0, 0, 0, 1]) {
        &n[4..]
    } else if n.starts_with(&[0, 0, 1]) {
        &n[3..]
    } else {
        n
    }
}

impl H264Writer {
    /// `width` and `height` must be even.
    pub fn new(width: usize, height: usize, fps: f64, o: &EncodeOpts) -> Result<H264Writer> {
        Self::with_color(width, height, fps, o, if o.bt709 { 1 } else { 6 }, false)
    }

    /// [`H264Writer::new`] for pictures in another colour space: `matrix` as ISO/IEC 23091-2
    /// (1 BT.709, 9 BT.2020, else BT.601) and full range or not, signalled in the VUI as given
    /// (the pictures are encoded as they are).
    pub fn with_color(width: usize, height: usize, fps: f64, o: &EncodeOpts, matrix: u32, full_range: bool) -> Result<H264Writer> {
        if width % 2 != 0 || height % 2 != 0 || width < 16 || height < 16 {
            bail!("H.264 output needs an even size of at least 16x16, got {width}x{height}");
        }
        if width.max(height) > 3840 || width.min(height) > 2160 {
            bail!("H.264 output is limited to 3840x2160, got {width}x{height}");
        }
        if o.qp > 51 {
            bail!("the H.264 quantiser must be between 0 and 51, got {}", o.qp);
        }
        let fps = if fps.is_finite() && fps > 0.0 { fps } else { 30.0 };
        let keyint = if o.keyint == 0 { 0 } else { o.keyint };
        let cfg = EncoderConfig::new()
            .skip_frames(false)
            .rate_control_mode(RateControlMode::Bufferbased)
            .qp(QpRange::new(o.qp, o.qp))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .intra_frame_period(IntraFramePeriod::from_num_frames(keyint))
            .scene_change_detect(false)
            .background_detection(false)
            .adaptive_quantization(false)
            .usage_type(if o.screen { UsageType::ScreenContentRealTime } else { UsageType::CameraVideoRealTime })
            .vui(
                match matrix {
                    1 => VuiConfig::bt709(),
                    9 | 10 => VuiConfig::bt2020(),
                    _ => VuiConfig::bt601(),
                }
                .full_range(full_range),
            );
        let enc = Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg).map_err(|e| anyhow!("OpenH264 encoder: {e}"))?;
        // Integer rates from 1 to 1000 fps get an exact timescale; others 90 kHz (a rate under
        // 1 fps would round to a timescale of 0, which no reader accepts).
        let timescale = if (1.0..=1000.0).contains(&fps) && (fps - fps.round()).abs() < 1e-6 { (fps.round() as u32) * 1000 } else { 90_000 };
        Ok(H264Writer {
            enc: Enc::Crate(enc),
            width,
            height,
            timescale,
            fps,
            frames: 0,
            sps: None,
            pps: None,
            samples: vec![],
            pts: vec![],
            encoded_bytes: 0,
            max_encoded_bytes: MAX_ENCODED_BYTES,
            sar: (1, 1),
            level: None,
        })
    }

    /// An encoder with every OpenH264 setting chosen ([`super::h264raw::Params`]): CABAC,
    /// threads, rate control. The colour is signalled from `p.color`.
    pub fn with_params(p: &super::h264raw::Params) -> Result<H264Writer> {
        let enc = super::h264raw::RawEnc::new(p)?;
        let fps = if p.fps.is_finite() && p.fps > 0.0 { p.fps } else { 30.0 };
        let timescale = if (1.0..=1000.0).contains(&fps) && (fps - fps.round()).abs() < 1e-6 { (fps.round() as u32) * 1000 } else { 90_000 };
        Ok(H264Writer {
            enc: Enc::Raw(enc),
            width: p.width,
            height: p.height,
            timescale,
            fps,
            frames: 0,
            sps: None,
            pps: None,
            samples: vec![],
            pts: vec![],
            encoded_bytes: 0,
            max_encoded_bytes: MAX_ENCODED_BYTES,
            sar: (1, 1),
            level: None,
        })
    }

    /// Override the in-memory encoded bitstream ceiling (defaults to [`MAX_ENCODED_BYTES`]).
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_encoded_bytes = max_bytes;
        self
    }

    /// Signal the pictures' sample aspect ratio (non-square pixels, e.g. 64:45 for 16:9 PAL):
    /// in the SPS, in a `pasp` box and in the track's presentation size.
    pub fn set_sar(&mut self, sar: (u32, u32)) {
        self.sar = if sar.0 > 0 && sar.1 > 0 { sar } else { (1, 1) };
    }

    /// State this `level_idc` (40: level 4) in the parameter sets.
    pub fn set_level(&mut self, idc: u8) {
        self.level = Some(idc);
    }

    /// Make the next picture a key frame (IDR).
    pub fn force_key(&mut self) -> Result<()> {
        match &mut self.enc {
            Enc::Raw(e) => e.force_key(),
            Enc::Crate(e) => {
                e.force_intra_frame();
                Ok(())
            }
        }
    }

    pub fn push_rgb(&mut self, img: &Rgb) -> Result<()> {
        self.push(&frame::from_rgb(img))
    }

    /// Encode one frame; its display time is `frames / fps`.
    pub fn push(&mut self, yuv: &Yuv) -> Result<()> {
        let t = self.frames as f64 / self.fps;
        self.push_at(yuv, t)
    }

    /// Encode one frame shown at `t` seconds (increasing): variable frame rate.
    pub fn push_at(&mut self, yuv: &Yuv, t: f64) -> Result<()> {
        if yuv.w != self.width || yuv.h != self.height {
            bail!("frame is {}x{}, the stream is {}x{}", yuv.w, yuv.h, self.width, self.height);
        }
        // `Yuv`'s planes are public: check that each one holds the whole picture before the
        // native encoder reads `w x h` luma and `ceil(w/2) x ceil(h/2)` chroma samples from it.
        let luma = yuv.w.checked_mul(yuv.h);
        let chroma = yuv.w.div_ceil(2).checked_mul(yuv.h.div_ceil(2));
        let (Some(luma), Some(chroma)) = (luma, chroma) else { bail!("frame size {}x{} overflows", yuv.w, yuv.h) };
        if yuv.y.len() < luma || yuv.u.len() < chroma || yuv.v.len() < chroma {
            bail!(
                "frame planes are too small for {}x{}: Y {} (needs {luma}), U {} and V {} (need {chroma})",
                yuv.w,
                yuv.h,
                yuv.y.len(),
                yuv.u.len(),
                yuv.v.len()
            );
        }
        if self.pts.last().is_some_and(|&l| t <= l) {
            bail!("frame times must increase ({t} after {})", self.pts.last().unwrap());
        }
        let ms = (t * 1000.0) as u64;
        let mut nals: Vec<Vec<u8>> = vec![];
        match &mut self.enc {
            Enc::Crate(enc) => {
                let bs = enc.encode_at(&Src420(yuv), openh264::Timestamp::from_millis(ms)).map_err(|e| anyhow!("OpenH264 encode: {e}"))?;
                for l in 0..bs.num_layers() {
                    let layer = bs.layer(l).unwrap();
                    for n in 0..layer.nal_count() {
                        nals.push(strip(layer.nal_unit(n).unwrap()).to_vec());
                    }
                }
            }
            Enc::Raw(enc) => nals = enc.encode(yuv, ms as i64)?.0,
        }
        let mut data = vec![];
        let mut sync = false;
        {
            for nal in nals.iter().map(|n| n.as_slice()) {
                if nal.is_empty() {
                    continue;
                }
                match nal[0] & 31 {
                    7 => {
                        self.sps.get_or_insert_with(|| nal.to_vec());
                    }
                    8 => {
                        self.pps.get_or_insert_with(|| nal.to_vec());
                    }
                    t => {
                        if t == 5 {
                            sync = true;
                        }
                        data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                        data.extend_from_slice(nal);
                    }
                }
            }
        }
        if data.is_empty() {
            bail!("the encoder produced no picture for frame {}", self.frames);
        }
        let next_bytes = self.encoded_bytes.saturating_add(data.len() as u64);
        if next_bytes > self.max_encoded_bytes {
            bail!(
                "the encoded H.264 stream exceeded {} MiB in memory ({} frames so far): raise --qp, lower the resolution or --fps, or cut the input first",
                (self.max_encoded_bytes >> 20).max(1),
                self.frames
            );
        }
        self.encoded_bytes = next_bytes;
        self.frames += 1;
        self.pts.push(t);
        self.samples.push(OutSample { size: data.len() as u32, src: Src::Mem(data), duration: 0, cto: 0, sync });
        Ok(())
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Keep the longest run of pictures from the start whose bytes fit in `budget` (at least
    /// one picture, as a size limit never leaves an empty file): `-fs`. The pictures are in
    /// decode order with no reordering, so a prefix decodes on its own. Returns how many
    /// pictures were dropped.
    pub fn keep_within(&mut self, budget: u64) -> u64 {
        let mut total = 0u64;
        let mut keep = 0usize;
        for (i, s) in self.samples.iter().enumerate() {
            if i > 0 && total + s.size as u64 > budget {
                break;
            }
            total += s.size as u64;
            keep = i + 1;
        }
        let dropped = (self.samples.len() - keep) as u64;
        self.samples.truncate(keep);
        self.pts.truncate(keep);
        self.frames = keep as u64;
        self.encoded_bytes = total;
        dropped
    }

    /// Bytes of encoded pictures so far.
    pub fn encoded_bytes(&self) -> u64 {
        self.encoded_bytes
    }

    /// The encoded pictures with their parameter sets (SPS with the sample aspect ratio, PPS),
    /// without timing: for a caller that times and muxes them itself.
    pub fn into_parts(mut self) -> Result<(Vec<u8>, Vec<u8>, Vec<OutSample>)> {
        let (Some(mut sps), Some(pps)) = (self.sps.take(), self.pps.take()) else { bail!("no frame was encoded") };
        if let (Some(l), Some(b)) = (self.level, sps.get_mut(3)) {
            // nal_unit_type, profile_idc, constraint flags, level_idc.
            *b = l;
        }
        if self.sar.0 != self.sar.1 {
            sps = super::h264::sps_with_sar(&sps, self.sar).ok_or_else(|| anyhow!("cannot signal the aspect ratio in the H.264 parameters"))?;
        }
        Ok((sps, pps, self.samples))
    }

    /// The video track, ready to be written with other tracks.
    pub fn into_track(mut self) -> Result<OutTrack> {
        let (Some(mut sps), Some(pps)) = (self.sps.take(), self.pps.take()) else { bail!("no frame was encoded") };
        if let (Some(l), Some(b)) = (self.level, sps.get_mut(3)) {
            // nal_unit_type, profile_idc, constraint flags, level_idc.
            *b = l;
        }
        let mut display = self.width as u32;
        if self.sar.0 != self.sar.1 {
            sps = super::h264::sps_with_sar(&sps, self.sar).ok_or_else(|| anyhow!("cannot signal the aspect ratio in the H.264 parameters"))?;
            display = ((self.width as u64 * self.sar.0 as u64 + self.sar.1 as u64 / 2) / self.sar.1 as u64).max(1) as u32;
        }
        // Durations from the presentation times; the last frame lasts one frame period.
        let ts = self.timescale as f64;
        let tick = |t: f64| (t * ts).round() as i64;
        let n = self.pts.len();
        let first = self.pts[0];
        let mut edits = vec![];
        for i in 0..n {
            let end = if i + 1 < n { tick(self.pts[i + 1] - first) } else { tick(self.pts[i] - first + 1.0 / self.fps) };
            self.samples[i].duration = (end - tick(self.pts[i] - first)).max(1) as u32;
        }
        // A late first picture: an empty edit first, in whole milliseconds rounded down, as
        // FFmpeg's MP4 muxer writes it (its movie time scale is 1/1000): a first picture at
        // 0.016683 s (one tick at 19001/317 fps) starts the track at 0.016 s.
        let delay_ms = (first * 1000.0 + 1e-6).floor();
        if delay_ms >= 1.0 {
            edits.push((mux::ticks(delay_ms / 1000.0), -1));
            edits.push((mux::ticks(self.pts[n - 1] - first + 1.0 / self.fps), 0));
        }
        Ok(OutTrack {
            kind: Kind::Video,
            timescale: self.timescale,
            entry: mux::avc1_entry(self.width as u32, self.height as u32, &sps, &pps, self.sar),
            samples: self.samples,
            edits,
            width: display,
            height: self.height as u32,
            rotation: 0,
            mirror: false,
            language: *b"und",
        })
    }

    /// Write the MP4 with the video and any `extra` tracks (sample bytes may refer to `inputs`).
    pub fn finish(self, path: &Path, extra: Vec<OutTrack>, inputs: &[&Mp4]) -> Result<u64> {
        let mut tracks = vec![self.into_track()?];
        tracks.extend(extra);
        mux::write(path, &tracks, inputs)
    }
}
