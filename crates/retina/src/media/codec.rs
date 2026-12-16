//! Video codecs behind one interface: H.264 (statically linked OpenH264), HEVC (`rust_h265`),
//! VP8 (`vp8-decoder`), VP9 (`rusty_vp9`) and AV1 (`rav1d`): Rust crates, except OpenH264 (C++).
//! Every decoder hands out 8-bit 4:2:0 pictures tagged with the sample they came from;
//! high bit depths and 4:2:2 / 4:4:4 / 4:0:0 are converted on the way out.

use super::frame::Yuv;
use super::h264::{self, parse_avcc, Picture, H264};
use super::hevc;
use super::mp4::{Mp4, Track, Unsupported};
use anyhow::{anyhow, bail, Context, Result};
use oxideav_ffv1 as ffv1;
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Vp8,
    Vp9,
    Av1,
    Ffv1,
}

impl Codec {
    pub fn of(name: &str) -> Option<Codec> {
        Some(match name {
            "h264" => Codec::H264,
            "hevc" => Codec::Hevc,
            "vp8" => Codec::Vp8,
            "vp9" => Codec::Vp9,
            "av1" => Codec::Av1,
            "ffv1" => Codec::Ffv1,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Vp8 => "vp8",
            Codec::Vp9 => "vp9",
            Codec::Av1 => "av1",
            Codec::Ffv1 => "ffv1",
        }
    }
}

/// What the bitstream says about the pictures.
#[derive(Clone, Debug, Default)]
pub struct StreamInfo {
    pub profile: String,
    pub bit_depth: u32,
    /// 0 = 4:0:0, 1 = 4:2:0, 2 = 4:2:2, 3 = 4:4:4.
    pub chroma: u32,
    pub full_range: bool,
    /// ISO/IEC 23091-2 matrix coefficients (1 = BT.709, 9 = BT.2020, otherwise BT.601).
    pub matrix: u32,
    /// Coded size after cropping, before rotation.
    pub width: u32,
    pub height: u32,
    /// H.264 / HEVC: NAL length size of the samples.
    pub nal_len: usize,
}

impl StreamInfo {
    pub fn pix_fmt(&self) -> String {
        let c = match self.chroma {
            0 => "gray",
            2 => "yuv422p",
            3 => "yuv444p",
            _ => "yuv420p",
        };
        let mut s = c.to_string();
        if self.bit_depth > 8 {
            s += &format!("{}le", self.bit_depth);
        } else if self.full_range && self.chroma == 1 {
            s = "yuvj420p".into();
        }
        s
    }
}

fn unsupported(detected: String, path: &Path) -> anyhow::Error {
    Unsupported { what: "video", detected, path: path.to_path_buf() }.into()
}

/// The first `max` bytes of the first key frame (or of the first sample).
fn first_key(m: &Mp4, t: &Track, max: usize) -> Vec<u8> {
    let s = t.samples.iter().find(|s| s.sync && s.offset + s.size as u64 <= m.size).or(t.samples.first());
    s.and_then(|s| m.read(s.offset, (s.size as usize).min(max)).ok()).unwrap_or_default()
}

/// Read the stream facts of a video track. Errors are [`Unsupported`] for streams no
/// decoder here handles.
pub fn probe(m: &Mp4, t: &Track, codec: Codec) -> Result<StreamInfo> {
    let e = t.entry();
    let path = &m.path;
    let mut i = StreamInfo { bit_depth: 8, chroma: 1, matrix: 2, width: e.width as u32, height: e.height as u32, nal_len: 4, ..Default::default() };
    match codec {
        Codec::H264 => {
            let cfg = parse_avcc(&e.config).map_err(|err| anyhow!("{}: bad avcC: {err}", path.display()))?;
            let sps = match cfg.sps.first() {
                Some(s) => h264::parse_sps(s)?,
                None => bail!("{}: avc3 streams with in-band parameter sets only are not supported", path.display()),
            };
            if let Some(what) = sps.supported() {
                return Err(unsupported(what, path));
            }
            i.profile = sps.profile_name().into();
            (i.bit_depth, i.chroma, i.full_range, i.matrix, i.width, i.height, i.nal_len) =
                (sps.bit_depth, sps.chroma_format_idc, sps.full_range, sps.matrix, sps.width, sps.height, cfg.nal_len);
        }
        Codec::Hevc => {
            let cfg = hevc::parse_hvcc(&e.config).map_err(|err| anyhow!("{}: bad hvcC: {err}", path.display()))?;
            let sps_nal = cfg.nals.iter().find(|n| hevc::nal_type(n) == 33).cloned().or_else(|| {
                // hev1: parameter sets in the stream.
                let d = first_key(m, t, 1 << 20);
                nals(&d, cfg.nal_len).into_iter().find(|n| hevc::nal_type(n) == 33).map(|n| n.to_vec())
            });
            let Some(sps_nal) = sps_nal else { bail!("{}: no HEVC sequence parameter set", path.display()) };
            let sps = hevc::parse_sps(&sps_nal)?;
            if !matches!(sps.chroma_format_idc, 1 | 3) || sps.bit_depth > 12 {
                return Err(unsupported(format!("hevc {} ({}-bit, chroma format {})", sps.profile_name(), sps.bit_depth, sps.chroma_format_idc), path));
            }
            i.profile = sps.profile_name().into();
            (i.bit_depth, i.chroma, i.full_range, i.matrix, i.width, i.height, i.nal_len) =
                (sps.bit_depth, sps.chroma_format_idc, sps.full_range, sps.matrix, sps.width, sps.height, cfg.nal_len);
        }
        Codec::Vp9 => {
            let d = first_key(m, t, 64);
            let h = vp9_header(&d).ok_or_else(|| anyhow!("{}: the first VP9 key frame has no readable header", path.display()))?;
            i.profile = format!("Profile {}", h.profile);
            (i.bit_depth, i.full_range, i.width, i.height) = (h.bit_depth, h.full_range, h.width, h.height);
            i.chroma = match (h.ss_x, h.ss_y) {
                (true, true) => 1,
                (true, false) => 2,
                _ => 3,
            };
            i.matrix = match h.color_space {
                2 => 1,
                5 => 9,
                1 | 3 => 6,
                4 => 7,
                7 => 0,
                _ => 2,
            };
        }
        Codec::Vp8 => {
            let d = first_key(m, t, 16);
            if d.len() >= 10 && d[0] & 1 == 0 && d[3..6] == [0x9d, 0x01, 0x2a] {
                i.width = (u16::from_le_bytes([d[6], d[7]]) & 0x3FFF) as u32;
                i.height = (u16::from_le_bytes([d[8], d[9]]) & 0x3FFF) as u32;
            }
            i.profile = format!("Profile {}", d.first().map(|b| (b >> 1) & 7).unwrap_or(0));
            i.matrix = 6;
        }
        Codec::Av1 => {
            let sh = e.config.get(4..).filter(|c| !c.is_empty()).and_then(av1_sequence).or_else(|| av1_sequence(&first_key(m, t, 1 << 16)));
            let Some(sh) = sh else { bail!("{}: no AV1 sequence header", path.display()) };
            i.profile = ["Main", "High", "Professional"].get(sh.profile as usize).unwrap_or(&"unknown").to_string();
            (i.bit_depth, i.chroma, i.full_range, i.matrix) = (sh.bit_depth, sh.chroma, sh.full_range, sh.matrix);
            if i.width == 0 || i.height == 0 {
                (i.width, i.height) = (sh.width, sh.height);
            }
        }
        Codec::Ffv1 => {
            if m.container == "mp4" {
                return Err(unsupported("FFV1 outside Matroska".into(), path));
            }
            if (i.width as u64) * (i.height as u64) > 8192 * 4320 {
                return Err(unsupported("FFV1 picture larger than 8K".into(), path));
            }
            let record = if e.config.is_empty() {
                let first = m.read_sample(&t.samples[0])?;
                oxideav_ffv1::parse_v0v1_frame_prologue(&first)?.record
            } else {
                oxideav_ffv1::parse_quantization_table_sets(&e.config)?.record
            };
            let (depth, chroma) = ffv1_layout(&record).ok_or_else(|| unsupported("FFV1 pixel layout".into(), path))?;
            (i.bit_depth, i.chroma) = (depth, chroma);
            i.profile = format!("Version {}", record.version.as_u32());
        }
    }
    if i.width == 0 || i.height == 0 || i.width > 16384 || i.height > 16384 {
        bail!("{}: implausible picture size {}x{}", path.display(), i.width, i.height);
    }
    Ok(i)
}

/// Can decoding start at sample `s` with a fresh decoder?
pub fn is_entry(m: &Mp4, t: &Track, codec: Codec, nal_len: usize, s: usize) -> bool {
    let x = &t.samples[s];
    if s == 0 {
        return true;
    }
    if !x.sync {
        return false;
    }
    match codec {
        Codec::H264 => super::decode::idr_at(m, x, nal_len),
        Codec::Hevc => {
            let Some(ty) = first_vcl_type(m, x, nal_len) else { return false };
            match ty {
                16..=20 => true,
                // A CRA picture is an entry point only when no RASL picture depends on what
                // came before it.
                21 => t.samples.get(s + 1).and_then(|n| first_vcl_type(m, n, nal_len)).is_none_or(|n| !matches!(n, 8 | 9)),
                _ => false,
            }
        }
        Codec::Vp8 => m.read(x.offset, 1).map(|b| b[0] & 1 == 0).unwrap_or(false),
        // The container's sync flag is not enough (an MP4 without `stss`, a fragment without
        // sample flags, marks every sample): the frame header must say key frame.
        Codec::Vp9 => m.read(x.offset, (x.size as usize).min(64)).ok().and_then(|b| vp9_header(&b)).is_some(),
        Codec::Av1 => {
            let Ok(b) = m.read(x.offset, (x.size as usize).min(4096)) else { return false };
            let config_seq = t.entry().config.get(4..).and_then(av1_sequence).map(|s| s.reduced_still);
            av1_is_key(&b, config_seq)
        }
        Codec::Ffv1 => true, // Matroska's Block keyframe flag / reference blocks.
    }
}

/// Whether sample `s` of an HEVC track is a CRA picture (a sync sample that [`is_entry`] may
/// refuse because RASL pictures follow it). Decoding can still start there: the decoders skip
/// those RASL pictures, and every picture shown from the CRA on decodes from it (the CRA's
/// leading pictures are shown before it and come from the previous entry point).
pub fn hevc_cra(m: &Mp4, t: &Track, nal_len: usize, s: usize) -> bool {
    t.samples.get(s).is_some_and(|x| x.sync && first_vcl_type(m, x, nal_len) == Some(21))
}

/// The end of the leading pictures (RADL, RASL) that follow the IRAP picture at sample `s` in
/// decoding order: HEVC puts all of them before its first trailing picture.
pub fn hevc_leading_end(m: &Mp4, t: &Track, nal_len: usize, s: usize) -> usize {
    (s + 1..t.samples.len()).find(|&j| !matches!(first_vcl_type(m, &t.samples[j], nal_len), Some(6..=9))).unwrap_or(t.samples.len())
}

/// The OBUs of an AV1 temporal unit (low-overhead format) as (type, OBU start, payload start,
/// end); an OBU cut short by the end of `d` ends there.
pub fn av1_obus(d: &[u8]) -> Vec<(u8, usize, usize, usize)> {
    let mut out = vec![];
    let mut p = 0usize;
    while p < d.len() {
        let start = p;
        let h = d[p];
        if h & 0x80 != 0 {
            break; // forbidden bit
        }
        let ty = (h >> 3) & 15;
        p += 1 + ((h >> 2) & 1) as usize;
        let size = if h & 2 != 0 {
            let mut v = 0u64;
            let mut ok = false;
            for i in 0..8 {
                let Some(&b) = d.get(p) else { break };
                p += 1;
                v |= ((b & 0x7F) as u64) << (7 * i);
                if b & 0x80 == 0 {
                    ok = true;
                    break;
                }
            }
            if !ok {
                break;
            }
            v as usize
        } else {
            d.len().saturating_sub(p)
        };
        if p > d.len() {
            break;
        }
        let end = p.saturating_add(size).min(d.len());
        out.push((ty, start, p, end));
        p = p.saturating_add(size);
    }
    out
}

/// Can a fresh AV1 decoder start on this temporal unit? It must hold a key frame header and a
/// sequence header (its own, or `config_seq`: the one in the track's `av1C`, which the decoder
/// is given first; the value is its reduced-still-picture flag).
pub fn av1_is_key(d: &[u8], config_seq: Option<bool>) -> bool {
    let mut reduced = config_seq;
    for (ty, start, ps, end) in av1_obus(d) {
        let payload = &d[ps..end];
        match ty {
            1 => reduced = av1_sequence(&d[start..]).map(|s| s.reduced_still).or(reduced),
            // OBU_FRAME_HEADER or OBU_FRAME: show_existing_frame (1 bit), frame_type (2 bits).
            3 | 6 => {
                let Some(reduced) = reduced else { return false };
                if reduced {
                    return true;
                }
                let Some(&b) = payload.first() else { return false };
                return b & 0x80 == 0 && (b >> 5) & 3 == 0;
            }
            _ => {}
        }
    }
    false
}

/// Walk the length-prefixed NAL units at the start of sample `s` without reading all of it:
/// `f` gets the first `hdr` bytes of each unit (after its length) and returns `Some` once it
/// has its answer. Bounded whatever the file says: at most [`MAX_HEADER_NALS`] units are
/// looked at, a few kilobytes are read at a time, and a unit of length 0 (invalid in MP4 and
/// Matroska) ends the walk, so a crafted sample cannot turn into millions of reads.
pub(crate) fn scan_nals<R>(m: &Mp4, s: &super::mp4::Sample, nal_len: usize, hdr: usize, mut f: impl FnMut(&[u8]) -> Option<R>) -> Option<R> {
    const WINDOW: u64 = 4096;
    let size = s.size as u64;
    let need = (nal_len + hdr) as u64;
    let (mut buf, mut at) = (Vec::new(), 0u64);
    let mut p = 0u64;
    for _ in 0..MAX_HEADER_NALS {
        if p.checked_add(need).is_none_or(|e| e > size) {
            return None;
        }
        if p < at || p + need > at + buf.len() as u64 {
            buf = m.read(s.offset.checked_add(p)?, (size - p).min(WINDOW).max(need) as usize).ok()?;
            at = p;
        }
        let h = &buf[(p - at) as usize..(p - at + need) as usize];
        let n = h[..nal_len].iter().fold(0u64, |a, &b| (a << 8) | b as u64);
        if n == 0 {
            return None;
        }
        if let Some(r) = f(&h[nal_len..]) {
            return Some(r);
        }
        p = p.saturating_add(nal_len as u64 + n);
    }
    None
}

/// NAL units looked at before a sample's first slice (parameter sets, SEI, access unit
/// delimiters: a real stream has a handful).
pub(crate) const MAX_HEADER_NALS: usize = 64;

fn first_vcl_type(m: &Mp4, s: &super::mp4::Sample, nal_len: usize) -> Option<u8> {
    scan_nals(m, s, nal_len, 2, |h| {
        let ty = (h[0] >> 1) & 0x3F;
        (ty < 32).then_some(ty)
    })
}

/// Length-prefixed NAL units of a sample.
fn nals(d: &[u8], nal_len: usize) -> Vec<&[u8]> {
    let mut out = vec![];
    let mut p = 0;
    while p + nal_len <= d.len() {
        let n = d[p..p + nal_len].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
        p += nal_len;
        let e = (p + n).min(d.len());
        if e > p {
            out.push(&d[p..e]);
        }
        p = e;
    }
    out
}

/// What an AV1 frame header needs from its sequence header to reach `refresh_frame_flags`.
#[derive(Clone, Debug)]
pub struct Av1HdrInfo {
    reduced: bool,
    decoder_model: bool,
    equal_interval: bool,
    presentation_len: u32,
    frame_ids: bool,
    frame_id_len: u32,
    screen_content: u32,
    integer_mv: u32,
    order_hint: bool,
    order_hint_len: u32,
    removal_len: u32,
    /// Per operating point: decoder model parameters present, and its idc.
    ops: Vec<(bool, u32)>,
}

/// [`Av1HdrInfo`] from a sequence header OBU (header included).
pub fn av1_hdr_info(obu: &[u8]) -> Option<Av1HdrInfo> {
    use rav1d::include::dav1d::headers::Dav1dSequenceHeader;
    use std::ptr::NonNull;
    if obu.is_empty() {
        return None;
    }
    // SAFETY: `sh` is plain old data written by the parser; `obu` outlives the call.
    let sh = unsafe {
        let mut sh: Dav1dSequenceHeader = std::mem::zeroed();
        if rav1d::src::lib::dav1d_parse_sequence_header(NonNull::new(&mut sh), NonNull::new(obu.as_ptr() as *mut u8), obu.len()).0 != 0 {
            return None;
        }
        sh
    };
    Some(Av1HdrInfo {
        reduced: sh.reduced_still_picture_header != 0,
        decoder_model: sh.decoder_model_info_present != 0,
        equal_interval: sh.equal_picture_interval != 0,
        presentation_len: sh.frame_presentation_delay_length as u32,
        frame_ids: sh.frame_id_numbers_present != 0,
        frame_id_len: sh.frame_id_n_bits as u32,
        screen_content: sh.screen_content_tools,
        integer_mv: sh.force_integer_mv,
        order_hint: sh.order_hint != 0,
        order_hint_len: sh.order_hint_n_bits as u32,
        removal_len: sh.buffer_removal_delay_length as u32,
        ops: sh.operating_points[..(sh.num_operating_points as usize).min(sh.operating_points.len())]
            .iter()
            .map(|o| (o.decoder_model_param_present != 0, o.idc as u32))
            .collect(),
    })
}

/// Does this AV1 temporal unit refresh a reference slot (so later frames need it)? Reads each
/// frame header up to `refresh_frame_flags`, as rav1d's parser does; anything it cannot read
/// (a sequence header in the unit, `show_existing_frame`, a header cut short) counts as a
/// reference. About half the frames of a YouTube AV1 stream refresh nothing.
pub fn av1_is_reference(d: &[u8], info: &Av1HdrInfo) -> bool {
    struct Bits<'a> {
        d: &'a [u8],
        p: usize,
    }
    impl Bits<'_> {
        fn bit(&mut self) -> Option<bool> {
            let b = self.d.get(self.p / 8)?;
            let v = (b >> (7 - self.p % 8)) & 1 == 1;
            self.p += 1;
            Some(v)
        }
        fn bits(&mut self, n: u32) -> Option<u32> {
            let mut v = 0u32;
            for _ in 0..n {
                v = (v << 1) | self.bit()? as u32;
            }
            Some(v)
        }
    }
    let refresh = |payload: &[u8], tid: u32, sid: u32| -> Option<u32> {
        let mut b = Bits { d: payload, p: 0 };
        if !info.reduced && b.bit()? {
            return None; // show_existing_frame
        }
        let frame_type = if info.reduced { 0 } else { b.bits(2)? };
        let show = info.reduced || b.bit()?;
        if show {
            if info.decoder_model && !info.equal_interval {
                b.bits(info.presentation_len)?;
            }
        } else {
            b.bit()?; // showable_frame
        }
        let error_resilient = (frame_type == 0 && show) || frame_type == 3 || info.reduced || b.bit()?;
        b.bit()?; // disable_cdf_update
        let screen = match info.screen_content {
            2 => b.bit()?,
            1 => true,
            _ => false,
        };
        if screen && info.integer_mv == 2 {
            b.bit()?;
        }
        if info.frame_ids {
            b.bits(info.frame_id_len)?;
        }
        if !info.reduced && frame_type != 3 {
            b.bit()?; // frame_size_override_flag
        }
        if info.order_hint {
            b.bits(info.order_hint_len)?;
        }
        if !error_resilient && (frame_type == 1 || frame_type == 3) {
            b.bits(3)?; // primary_ref_frame
        }
        if info.decoder_model && b.bit()? {
            for &(present, idc) in &info.ops {
                if present && (idc == 0 || ((idc >> tid) & 1 == 1 && (idc >> (sid + 8)) & 1 == 1)) {
                    b.bits(info.removal_len)?;
                }
            }
        }
        if (frame_type == 0 && show) || frame_type == 3 {
            return Some(0xff);
        }
        b.bits(8)
    };
    let mut frames = 0;
    for (ty, start, ps, end) in av1_obus(d) {
        match ty {
            1 => return true,
            3 | 6 => {
                let h = d[start];
                let (tid, sid) = if h & 4 != 0 { d.get(start + 1).map(|&e| ((e >> 5) as u32, ((e >> 3) & 3) as u32)).unwrap_or((0, 0)) } else { (0, 0) };
                match refresh(&d[ps..end], tid, sid) {
                    Some(0) => frames += 1,
                    _ => return true,
                }
            }
            _ => {}
        }
    }
    frames == 0
}

/// Must this sample be decoded even when its picture is not wanted (others refer to it)?
pub fn is_reference(codec: Codec, d: &[u8], nal_len: usize) -> bool {
    match codec {
        Codec::H264 => super::decode::is_reference(d, nal_len),
        // Sub-layer non-reference pictures: even NAL types up to 14.
        Codec::Hevc => nals(d, nal_len).iter().map(|n| hevc::nal_type(n)).find(|&t| t < 32).is_none_or(|t| t > 14 || t % 2 == 1),
        _ => true,
    }
}

// ---- bitstream headers ----

pub struct Vp9Header {
    pub profile: u32,
    pub bit_depth: u32,
    pub color_space: u32,
    pub full_range: bool,
    pub ss_x: bool,
    pub ss_y: bool,
    pub width: u32,
    pub height: u32,
}

/// The uncompressed header of a VP9 key frame (the first frame of a superframe).
pub fn vp9_header(d: &[u8]) -> Option<Vp9Header> {
    let mut r = h264::Bits { b: d, p: 0 };
    let mut f = |n| r.bits(n).ok();
    if f(2)? != 2 {
        return None;
    }
    let lo = f(1)?;
    let hi = f(1)?;
    let profile = (hi << 1) | lo;
    if profile == 3 {
        f(1)?;
    }
    if f(1)? == 1 || f(1)? != 0 {
        // show_existing_frame, or not a key frame.
        return None;
    }
    f(1)?;
    f(1)?;
    if f(24)? != 0x498342 {
        return None;
    }
    let bit_depth = if profile >= 2 {
        if f(1)? == 1 {
            12
        } else {
            10
        }
    } else {
        8
    };
    let color_space = f(3)?;
    let (mut full_range, mut ss_x, mut ss_y) = (true, false, false);
    if color_space != 7 {
        full_range = f(1)? == 1;
        if profile == 1 || profile == 3 {
            ss_x = f(1)? == 1;
            ss_y = f(1)? == 1;
            f(1)?;
        } else {
            (ss_x, ss_y) = (true, true);
        }
    } else if profile == 1 || profile == 3 {
        f(1)?;
    }
    let width = f(16)? + 1;
    let height = f(16)? + 1;
    Some(Vp9Header { profile, bit_depth, color_space, full_range, ss_x, ss_y, width, height })
}

/// A `vpcC` body (version 1, without version and flags) for a VP8 or VP9 stream whose first
/// key frame starts with `first`.
pub fn vpcc(codec: &str, first: &[u8], matrix: Option<u64>, range: Option<u64>) -> Vec<u8> {
    let (profile, depth, chroma, full, cs) = match (codec, vp9_header(first)) {
        ("vp9", Some(h)) => (
            h.profile as u8,
            h.bit_depth as u8,
            if h.ss_x && h.ss_y {
                1u8
            } else if h.ss_x {
                2
            } else {
                3
            },
            h.full_range,
            h.color_space,
        ),
        _ => (0, 8, 1, range == Some(2), 0),
    };
    let m = match cs {
        2 => 1,
        5 => 9,
        1 | 3 => 6,
        _ => matrix.unwrap_or(2) as u8,
    };
    vec![profile, 0, (depth << 4) | (chroma << 1) | full as u8, 2, 2, m, 0, 0]
}

pub struct Av1Sequence {
    pub profile: u32,
    pub bit_depth: u32,
    pub chroma: u32,
    pub full_range: bool,
    pub matrix: u32,
    pub width: u32,
    pub height: u32,
    /// reduced_still_picture_header: frame headers carry no frame type (every frame is a key
    /// frame).
    pub reduced_still: bool,
}

/// The AV1 sequence header among the OBUs of `d` (rav1d's parser).
pub fn av1_sequence(d: &[u8]) -> Option<Av1Sequence> {
    use rav1d::include::dav1d::headers::Dav1dSequenceHeader;
    use std::ptr::NonNull;
    if d.is_empty() {
        return None;
    }
    // SAFETY: `sh` is plain old data written by the parser; `d` outlives the call.
    unsafe {
        let mut sh: Dav1dSequenceHeader = std::mem::zeroed();
        let r = rav1d::src::lib::dav1d_parse_sequence_header(NonNull::new(&mut sh), NonNull::new(d.as_ptr() as *mut u8), d.len());
        if r.0 != 0 {
            return None;
        }
        Some(Av1Sequence {
            profile: sh.profile as u32,
            bit_depth: match sh.hbd {
                0 => 8,
                1 => 10,
                _ => 12,
            },
            chroma: match sh.layout {
                0 => 0,
                1 => 1,
                2 => 2,
                _ => 3,
            },
            full_range: sh.color_range != 0,
            matrix: sh.mtrx,
            width: sh.max_width as u32,
            height: sh.max_height as u32,
            reduced_still: sh.reduced_still_picture_header != 0,
        })
    }
}

// ---- decoders ----

/// One decoder instance. `decode` takes one sample; pictures come out through `out` with the
/// tag of the sample they belong to (possibly during a later call, or `flush`). `order` is the
/// sample's presentation time in any unit (decoders that output in presentation order without
/// passing tags through use it to name their pictures).
pub trait Decoder {
    fn decode(&mut self, sample: &[u8], tag: u64, order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()>;
    /// The picture of the next `decode` (tagged `tag`) will be thrown away: a decoder may skip
    /// work on it (the AV1 worker does not convert or send it).
    fn will_discard(&mut self, _tag: u64) {}
    fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()>;
    /// Only the pictures of these tags will be used (`None`: all of them). A decoder that has
    /// to copy pictures out of another memory (a GPU) may skip the rest.
    fn only(&mut self, _tags: Option<std::collections::HashSet<u64>>) {}
    /// After `flush`, may this decoder start another range (its next `decode` has `first`
    /// set) instead of a new one? It must then decode exactly as a new decoder would.
    fn reusable(&self) -> bool {
        false
    }
    /// Hand pictures to `sink` from the decoder's own threads, in any order and concurrently,
    /// instead of to the `out` of `decode`/`flush` (which still receives any picture the
    /// decoder cannot send there). Returns false when the decoder cannot. `None` (between
    /// ranges, after `flush`) goes back to `out`; the sink must stay valid until then or until
    /// the decoder is dropped.
    fn parallel(&mut self, _sink: Option<&(dyn Fn(Picture<'_>) + Sync)>) -> bool {
        false
    }
    /// What the consumer reads of the pictures (luma, chroma); the planes it does not read
    /// may hold anything. Between ranges only.
    fn reads(&mut self, _luma: bool, _chroma: bool) {}
    /// Hand high bit depth pictures on as `depth`-bit samples ([`Picture::hi`]) instead of
    /// rounded to 8 bits. The CPU decoders always do; a hardware decoder, which copies its
    /// pictures out of video memory, does when asked (the scene score reads the samples).
    /// Between ranges only.
    fn high(&mut self, _on: bool) {}
}

/// Will an H.264 stream with this avcC decode with frame threads (libavc in lockstep, see
/// `third_party/retina_avc_mt.c`) when given more than one thread? Progressive streams only.
pub fn avc_frame_threads(config: &[u8]) -> bool {
    #[cfg(retina_ittiam)]
    {
        std::env::var_os("RETINA_OPENH264").is_none()
            && std::env::var("RETINA_AVC_MT").map(|v| v != "0").unwrap_or(true)
            && parse_avcc(config).ok().and_then(|c| c.sps.first().and_then(|s| h264::parse_sps(s).ok())).is_some_and(|s| s.frame_mbs_only)
    }
    #[cfg(not(retina_ittiam))]
    {
        let _ = config;
        false
    }
}

/// Will an HEVC stream with this hvcC decode with libhevc, which scales inside one decoder
/// (row workers, and from 6 threads two instances in lockstep: `third_party/retina_hevc.c`)?
pub fn hevc_frame_threads(config: &[u8]) -> bool {
    #[cfg(retina_ittiam)]
    {
        std::env::var_os("RETINA_RUST_H265").is_none() && ittiam::hevc_supported(config)
    }
    #[cfg(not(retina_ittiam))]
    {
        let _ = config;
        false
    }
}

/// A new decoder. `threads` is how many threads it may use itself (1 when the caller already
/// runs one decoder per core).
pub fn open(codec: Codec, config: &[u8], nal_len: usize, threads: usize) -> Result<Box<dyn Decoder>> {
    Ok(match codec {
        // libavc and libhevc (Android's decoders, x86-64 Linux and macOS builds): bit-exact with
        // FFmpeg, several times faster than OpenH264 and rust_h265, and threaded.
        #[cfg(retina_ittiam)]
        Codec::H264 if std::env::var_os("RETINA_OPENH264").is_none() => Box::new(ittiam::Avc::new(config, threads)?),
        #[cfg(retina_ittiam)]
        Codec::Hevc if std::env::var_os("RETINA_RUST_H265").is_none() && ittiam::hevc_supported(config) => {
            Box::new(ittiam::Hevc::new(config, nal_len, threads)?)
        }
        Codec::H264 => Box::new(AvcDec(H264::new(config)?)),
        Codec::Hevc => {
            let cfg = hevc::parse_hvcc(config).unwrap_or(hevc::HvcConfig { nal_len, nals: vec![] });
            Box::new(HevcDec {
                dec: rust_h265::Decoder::new().with_display_order().with_threads(threads.max(1)),
                nal_len: cfg.nal_len,
                params: cfg.nals,
                fed: BTreeSet::new(),
                skip_rasl: true,
                conv: Conv::default(),
            })
        }
        // Several threads: frames in parallel (third_party/vp8ft); libvpx alone threads only
        // across token partitions, and most streams have one.
        #[cfg(retina_libvpx)]
        Codec::Vp8 if threads > 1 && vp8_frame_threads() => Box::new(vpx::Vp8Ft::new(threads)?),
        #[cfg(retina_libvpx)]
        Codec::Vp8 => Box::new(vpx::VpxDec::new_vp8(threads)?),
        #[cfg(not(retina_libvpx))]
        Codec::Vp8 => Box::new(Vp8Dec { dec: vp8_decoder::Decoder::new() }),
        // With threads to spare (few key frames for the cores), vp9-mt decodes tile columns in
        // parallel: on a 4K stream one GOP decodes 2.4x faster on 8 threads. On one thread it
        // is slower than rusty_vp9 0.3, which decodes each GOP when there are enough of them.
        // libvpx (Linux and macOS builds): the reference decoder, 2-3x faster than the Rust ones.
        #[cfg(retina_libvpx)]
        Codec::Vp9 => Box::new(vpx::VpxDec::new(threads)?),
        #[cfg(not(retina_libvpx))]
        Codec::Vp9 if threads >= 2 => Box::new(Vp9MtDec { dec: vp9_mt::Vp9Decoder::with_threads(threads), conv: Conv::default() }),
        #[cfg(not(retina_libvpx))]
        Codec::Vp9 => Box::new(Vp9Dec { dec: rusty_vp9::Vp9Decoder::new(), conv: Conv::default() }),
        Codec::Av1 => {
            let obus = config.get(4..).unwrap_or(&[]);
            let seq = av1_obus(obus).iter().find(|o| o.0 == 1).map(|&(_, start, _, end)| obus[start..end].to_vec()).unwrap_or_default();
            Box::new(Av1Dec::spawn(seq, threads)?)
        }
        Codec::Ffv1 => bail!("FFV1 decoding requires the coded dimensions"),
    })
}

/// Frame threads for VP8 (third_party/vp8ft): on unless `RETINA_VP8_FT=0` (developer A/B
/// checks), where libvpx is built.
pub fn vp8_frame_threads() -> bool {
    cfg!(retina_libvpx) && std::env::var("RETINA_VP8_FT").map(|v| v != "0").unwrap_or(true)
}

struct AvcDec(H264);

impl Decoder for AvcDec {
    fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        self.0.decode(sample, tag, first, out)
    }
    fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        self.0.flush(out)
    }
}

fn ffv1_layout(record: &ffv1::Ffv1ConfigurationRecord) -> Option<(u32, u32)> {
    if record.colorspace_type != ffv1::ColorspaceType::YCbCr || record.extra_plane || !(8..=16).contains(&record.bits_per_raw_sample) {
        return None;
    }
    let chroma = if record.chroma_planes {
        match (record.log2_h_chroma_subsample, record.log2_v_chroma_subsample) {
            (1, 1) => 1,
            (1, 0) => 2,
            (0, 0) => 3,
            _ => return None,
        }
    } else {
        0
    };
    Some((record.bits_per_raw_sample, chroma))
}

enum Ffv1State {
    Configured(Box<ffv1::Ffv1DecodeSession>),
    Inline { parameters: Option<Box<(ffv1::Ffv1ConfigurationRecord, ffv1::QuantizationTableSet)>>, carry: Option<ffv1::Ffv1FrameCarry> },
}

struct Ffv1Decoder {
    state: Ffv1State,
    dims: ffv1::FramePixelDimensions,
    depth: u32,
    chroma: u32,
    conv: Conv,
}

pub(super) fn open_ffv1(info: &StreamInfo, config: &[u8]) -> Result<Box<dyn Decoder>> {
    let dims = ffv1::FramePixelDimensions::new(info.width, info.height)?;
    let state = if config.is_empty() {
        Ffv1State::Inline { parameters: None, carry: None }
    } else {
        let p = ffv1::parse_quantization_table_sets(config)?;
        let crc = p.record.ec == Some(1);
        Ffv1State::Configured(Box::new(ffv1::Ffv1DecodeSession::new(p.record, p.quant_table_sets, dims, crc)))
    };
    Ok(Box::new(Ffv1Decoder { state, dims, depth: info.bit_depth, chroma: info.chroma, conv: Conv::default() }))
}

impl Decoder for Ffv1Decoder {
    fn decode(&mut self, data: &[u8], tag: u64, _order: i64, _first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let picture = match &mut self.state {
            Ffv1State::Configured(session) => session.decode_next_frame(data)?,
            Ffv1State::Inline { parameters, carry } => {
                if let Some((record, tables)) = parameters.as_deref() {
                    match ffv1::decode_frame_v0v1_inter_with_carry(data, record, tables, self.dims, carry) {
                        Ok(picture) => return self.emit(picture, tag, out),
                        Err(ffv1::Error::UnexpectedKeyframeInInterDecode) => {}
                        Err(e) => return Err(e.into()),
                    }
                }
                let p = ffv1::parse_v0v1_frame_prologue(data)?;
                if ffv1_layout(&p.record) != Some((self.depth, self.chroma)) {
                    bail!("FFV1 changed its pixel layout");
                }
                *parameters = Some(Box::new((p.record, p.quant_table_set)));
                ffv1::decode_frame_v0v1_with_carry(data, self.dims, carry)?
            }
        };
        self.emit(picture, tag, out)
    }

    fn flush(&mut self, _out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        Ok(())
    }
}

impl Ffv1Decoder {
    fn emit(&mut self, picture: ffv1::DecodedFrame, tag: u64, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let (w, h) = (self.dims.width as usize, self.dims.height as usize);
        let subsampling = (matches!(self.chroma, 1 | 2), self.chroma == 1);
        let (cw, ch) = (if subsampling.0 { w.div_ceil(2) } else { w }, if subsampling.1 { h.div_ceil(2) } else { h });
        let sizes = if self.chroma == 0 { &[(w, h)][..] } else { &[(w, h), (cw, ch), (cw, ch)][..] };
        if picture.planes.len() != sizes.len()
            || picture
                .planes
                .iter()
                .zip(sizes)
                .any(|(plane, &(pw, ph))| (plane.width as usize, plane.height as usize) != (pw, ph) || plane.samples.len() != pw * ph)
        {
            bail!("invalid FFV1 frame planes");
        }
        let samples: Vec<Vec<u16>> = picture.planes.into_iter().map(|p| p.samples.into_iter().map(|s| s as u16).collect()).collect();
        let mut planes = [Pl::None; 3];
        for ((p, data), &(width, _)) in planes.iter_mut().zip(&samples).zip(sizes) {
            *p = Pl::U16(data, width);
        }
        self.conv.emit(w, h, self.depth, subsampling, planes, tag, out);
        Ok(())
    }
}

/// A plane of samples: 8-bit, or 16-bit little endian in bytes, or `u16`.
#[derive(Clone, Copy)]
enum Pl<'a> {
    U8(&'a [u8], usize),
    Le16(&'a [u8], usize),
    U16(&'a [u16], usize),
    None,
}

impl Pl<'_> {
    #[inline]
    fn at(&self, x: usize, y: usize) -> u32 {
        match *self {
            Pl::U8(b, s) => b[y * s + x] as u32,
            Pl::Le16(b, s) => u16::from_le_bytes([b[y * s + 2 * x], b[y * s + 2 * x + 1]]) as u32,
            Pl::U16(b, s) => b[y * s + x] as u32,
            Pl::None => 0,
        }
    }
}

/// Converts any picture to 8-bit 4:2:0 in a buffer it keeps.
#[derive(Default)]
struct Conv {
    yuv: Option<Yuv>,
}

impl Conv {
    /// `ss` is the chroma subsampling (x, y); `planes[1]` / `[2]` are `Pl::None` for 4:0:0.
    fn emit(&mut self, w: usize, h: usize, depth: u32, ss: (bool, bool), planes: [Pl; 3], tag: u64, out: &mut dyn FnMut(Picture<'_>)) {
        if w == 0 || h == 0 {
            return;
        }
        if let (8, (true, true), [Pl::U8(y, sy), Pl::U8(u, su), Pl::U8(v, _)]) = (depth, ss, planes) {
            out(Picture { w, h, y, u, v, sy, suv: su, tag, hi: None });
            return;
        }
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        // High bit depth 4:2:0 goes on as it is (`Picture::hi`), as the AV1 decoder hands it:
        // the first filter (scale) reads the deep samples as FFmpeg's scale does (a conversion
        // to 8 bits first rounds every sample, and the scaled bytes then differ from FFmpeg's),
        // and `Video::decode` converts it for consumers that want 8 bits (the same rounding
        // as below). It also saves converting a whole picture that is then downscaled.
        if ss == (true, true) && (9..=16).contains(&depth) {
            let mut keep: [Vec<u16>; 3] = Default::default();
            let [k0, k1, k2] = &mut keep;
            let deep = match planes {
                [Pl::U16(y, sy), Pl::U16(u, su), Pl::U16(v, sv)] if su == sv => Some((y, u, v, sy, su)),
                [Pl::Le16(y, sy), Pl::Le16(u, su), Pl::Le16(v, sv)] if su == sv && sy % 2 == 0 && su % 2 == 0 => {
                    Some((le16(y, k0), le16(u, k1), le16(v, k2), sy / 2, su / 2))
                }
                _ => None,
            };
            if let Some((y, u, v, sy, suv)) = deep {
                let need = [sy * (h - 1) + w, suv * (ch - 1) + cw, suv * (ch - 1) + cw];
                if sy >= w && suv >= cw && [y.len(), u.len(), v.len()].iter().zip(need).all(|(&l, n)| l >= n) {
                    out(Picture { w, h, y: &[], u: &[], v: &[], sy: 0, suv: 0, tag, hi: Some(super::frame::Hi { y, u, v, sy, suv, depth }) });
                }
                return;
            }
        }
        let yuv = self.yuv.get_or_insert_with(|| Yuv::new(w, h));
        if yuv.w != w || yuv.h != h {
            *yuv = Yuv::new(w, h);
        }
        let shift = depth.saturating_sub(8);
        let round = if shift > 0 { 1u32 << (shift - 1) } else { 0 };
        // High bit depth 4:2:0 (10-bit AV1 and HEVC): row by row, a loop the compiler vectorises.
        if let ((true, true), [Pl::U16(y, sy), Pl::U16(u, su), Pl::U16(v, sv)], 9..=16) = (ss, planes, depth) {
            let to8 = |src: &[u16], dst: &mut [u8]| super::frame::to8_row(src, dst, shift, round);
            // Bands of rows on rayon's threads: a 4K picture costs ~4 ms on one core, which the
            // thread feeding the decoder would otherwise spend while the decoder waits.
            let band = |plane: &mut [u8], pw: usize, src: &[u16], ss: usize| {
                use rayon::prelude::*;
                if pw == 0 {
                    return;
                }
                let rows = if w * h >= 1 << 20 { 32 } else { usize::MAX / pw.max(1) / 2 };
                plane.par_chunks_mut(pw * rows).enumerate().for_each(|(i, chunk)| {
                    for (k, dst) in chunk.chunks_exact_mut(pw).enumerate() {
                        let r = i * rows + k;
                        to8(&src[r * ss..r * ss + pw], dst);
                    }
                });
            };
            band(&mut yuv.y, w, y, sy);
            band(&mut yuv.u, cw, u, su);
            band(&mut yuv.v, cw, v, sv);
            out(Picture { w, h, y: &yuv.y, u: &yuv.u, v: &yuv.v, sy: w, suv: cw, tag, hi: None });
            return;
        }
        let to8 = |v: u32| ((v + round) >> shift).min(255) as u8;
        for r in 0..h {
            for x in 0..w {
                yuv.y[r * w + x] = to8(planes[0].at(x, r));
            }
        }
        let (csw, csh) = (if ss.0 { cw } else { w }, if ss.1 { ch } else { h });
        for (k, dst) in [&mut yuv.u, &mut yuv.v].into_iter().enumerate() {
            let p = planes[1 + k];
            if matches!(p, Pl::None) {
                dst.iter_mut().for_each(|v| *v = 128);
                continue;
            }
            for cy in 0..ch {
                let ys: [usize; 2] = if ss.1 { [cy, cy] } else { [(2 * cy).min(csh - 1), (2 * cy + 1).min(csh - 1)] };
                for cx in 0..cw {
                    let xs: [usize; 2] = if ss.0 { [cx, cx] } else { [(2 * cx).min(csw - 1), (2 * cx + 1).min(csw - 1)] };
                    let s = p.at(xs[0], ys[0]) + p.at(xs[1], ys[0]) + p.at(xs[0], ys[1]) + p.at(xs[1], ys[1]);
                    dst[cy * cw + cx] = to8((s + 2) / 4);
                }
            }
        }
        out(Picture { w, h, y: &yuv.y, u: &yuv.u, v: &yuv.v, sy: w, suv: cw, tag, hi: None });
    }
}

struct HevcDec {
    dec: rust_h265::Decoder,
    nal_len: usize,
    params: Vec<Vec<u8>>,
    /// (presentation time, tag) of the pictures fed and not yet output. The decoder outputs in
    /// presentation order (its frames carry no tag), so each output is the earliest one fed.
    fed: BTreeSet<(i64, u64)>,
    /// Skip the RASL pictures of the IRAP decoding started at (they need earlier pictures).
    skip_rasl: bool,
    conv: Conv,
}

impl HevcDec {
    fn emit(conv: &mut Conv, f: rust_h265::Frame, tag: u64, out: &mut dyn FnMut(Picture<'_>)) {
        let (w, h) = (f.width as usize, f.height as usize);
        let ss = match f.chroma_format_idc {
            1 => (true, true),
            2 => (true, false),
            _ => (false, false),
        };
        let cw = if ss.0 { w.div_ceil(2) } else { w };
        fn pl(p: &rust_h265::PixelData, s: usize) -> Pl<'_> {
            match p {
                rust_h265::PixelData::U8(v) => Pl::U8(v, s),
                rust_h265::PixelData::U16(v) => Pl::U16(v, s),
            }
        }
        // 4:0:0 has no chroma planes, whatever the stream said before (an in-band SPS can
        // change the format mid-stream).
        let planes = if f.chroma_format_idc == 0 { [pl(&f.y, w), Pl::None, Pl::None] } else { [pl(&f.y, w), pl(&f.u, cw), pl(&f.v, cw)] };
        conv.emit(w, h, f.bit_depth as u32, ss, planes, tag, out);
    }
}

impl HevcDec {
    fn next_tag(&mut self) -> u64 {
        self.fed.pop_first().map(|x| x.1).unwrap_or(u64::MAX)
    }
}

impl Decoder for HevcDec {
    fn decode(&mut self, sample: &[u8], tag: u64, order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let units = nals(sample, self.nal_len);
        let Some(&vcl) = units.iter().find(|n| hevc::nal_type(n) < 32) else { return Ok(()) };
        let ty = hevc::nal_type(vcl);
        if first {
            self.skip_rasl = true;
            // The sample's own parameter sets (hev1) come after these and replace them.
            for p in &self.params {
                if let Some(n) = rust_h265::parse_nal(p) {
                    let _ = self.dec.decode_nal(&n);
                }
            }
        } else if matches!(ty, 8 | 9) && self.skip_rasl {
            return Ok(());
        } else if ty <= 5 || (16..=23).contains(&ty) {
            self.skip_rasl = false;
        }
        if units.iter().any(|n| hevc::nal_type(n) < 32 && n.get(2).is_some_and(|b| b & 0x80 != 0)) {
            self.fed.insert((order, tag));
        }
        for n in units {
            let Some(nal) = rust_h265::parse_nal(n) else { continue };
            let _ = self.dec.decode_nal(&nal);
            while let Some(f) = self.dec.next_output() {
                let t = self.next_tag();
                Self::emit(&mut self.conv, f, t, out);
            }
        }
        Ok(())
    }
    fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        while let Some(f) = self.dec.flush() {
            let t = self.next_tag();
            Self::emit(&mut self.conv, f, t, out);
        }
        Ok(())
    }
}

/// libavc (H.264) and libhevc (HEVC) through Retina's C wrappers (`third_party/retina_*.c`).
#[cfg(retina_ittiam)]
mod ittiam {
    use super::{hevc, Conv, Decoder, Picture, Pl};
    use anyhow::{anyhow, bail, Result};
    use std::ffi::c_void;

    #[repr(C)]
    struct RtPic {
        y: *const u8,
        u: *const u8,
        v: *const u8,
        w: u32,
        h: u32,
        sy: u32,
        suv: u32,
        ts: u32,
        depth: u32,
    }

    type Cb = extern "C" fn(*mut c_void, *const RtPic);

    // Each C entry point twice: the generic build and the x86-64-v3 one (`v3_` names,
    // build.rs), chosen once per process by the CPU's features.
    mod ffi {
        use super::{c_void, Cb};
        extern "C" {
            pub fn rt_avc_open(cores: i32, arch: i32) -> *mut c_void;
            pub fn rt_avc_decode(d: *mut c_void, data: *const u8, len: usize, ts: u32, cb: Cb, ctx: *mut c_void) -> i32;
            pub fn rt_avc_flush(d: *mut c_void, cb: Cb, ctx: *mut c_void);
            pub fn rt_avc_close(d: *mut c_void);
            pub fn rt_avc_avx2(d: *mut c_void, mask: u32);
            pub fn rt_avc_mt_open(k: i32, arch: i32) -> *mut c_void;
            pub fn rt_avc_mt_decode(d: *mut c_void, data: *const u8, len: usize, ts: u32, cb: Cb, ctx: *mut c_void) -> i32;
            pub fn rt_avc_mt_flush(d: *mut c_void, cb: Cb, ctx: *mut c_void);
            pub fn rt_avc_mt_close(d: *mut c_void);
            pub fn rt_avc_mt_set_sink(d: *mut c_void, cb: Option<Cb>, ctx: *mut c_void);
            pub fn rt_avc_mt_set_reads(d: *mut c_void, reads: i32);
            pub fn rt_hevc_set_reads(d: *mut c_void, reads: i32);
            pub fn rt_hevc_open(cores: i32, arch: i32) -> *mut c_void;
            pub fn rt_hevc_decode(d: *mut c_void, data: *const u8, len: usize, ts: u32, cb: Cb, ctx: *mut c_void) -> i32;
            pub fn rt_hevc_flush(d: *mut c_void, cb: Cb, ctx: *mut c_void);
            pub fn rt_hevc_close(d: *mut c_void);
            pub fn rt_hevc_release(d: *mut c_void, y: *const u8);
            pub fn rt_hevc_set_async(d: *mut c_void, nsets: i32, on: i32);
        }
        #[cfg(retina_ittiam_v3)]
        extern "C" {
            pub fn v3_rt_avc_open(cores: i32, arch: i32) -> *mut c_void;
            pub fn v3_rt_avc_decode(d: *mut c_void, data: *const u8, len: usize, ts: u32, cb: Cb, ctx: *mut c_void) -> i32;
            pub fn v3_rt_avc_flush(d: *mut c_void, cb: Cb, ctx: *mut c_void);
            pub fn v3_rt_avc_close(d: *mut c_void);
            pub fn v3_rt_avc_avx2(d: *mut c_void, mask: u32);
            pub fn v3_rt_avc_mt_open(k: i32, arch: i32) -> *mut c_void;
            pub fn v3_rt_avc_mt_decode(d: *mut c_void, data: *const u8, len: usize, ts: u32, cb: Cb, ctx: *mut c_void) -> i32;
            pub fn v3_rt_avc_mt_flush(d: *mut c_void, cb: Cb, ctx: *mut c_void);
            pub fn v3_rt_avc_mt_close(d: *mut c_void);
            pub fn v3_rt_avc_mt_set_sink(d: *mut c_void, cb: Option<Cb>, ctx: *mut c_void);
            pub fn v3_rt_avc_mt_set_reads(d: *mut c_void, reads: i32);
            pub fn v3_rt_hevc_set_reads(d: *mut c_void, reads: i32);
            pub fn v3_rt_hevc_open(cores: i32, arch: i32) -> *mut c_void;
            pub fn v3_rt_hevc_decode(d: *mut c_void, data: *const u8, len: usize, ts: u32, cb: Cb, ctx: *mut c_void) -> i32;
            pub fn v3_rt_hevc_flush(d: *mut c_void, cb: Cb, ctx: *mut c_void);
            pub fn v3_rt_hevc_close(d: *mut c_void);
            pub fn v3_rt_hevc_release(d: *mut c_void, y: *const u8);
            pub fn v3_rt_hevc_set_async(d: *mut c_void, nsets: i32, on: i32);
        }
    }

    /// The x86-64-v3 build of the decoders: on when the CPU has every feature it was compiled
    /// for, unless `RETINA_ITTIAM_V3=0`.
    #[cfg_attr(not(retina_ittiam_v3), allow(dead_code))]
    fn v3() -> bool {
        #[cfg(retina_ittiam_v3)]
        {
            static V3: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *V3.get_or_init(|| {
                std::env::var("RETINA_ITTIAM_V3").map(|v| v != "0").unwrap_or(true)
                    && ["avx", "avx2", "bmi1", "bmi2", "fma", "lzcnt", "movbe", "f16c", "popcnt"].iter().all(|f| match *f {
                        "avx" => std::arch::is_x86_feature_detected!("avx"),
                        "avx2" => std::arch::is_x86_feature_detected!("avx2"),
                        "bmi1" => std::arch::is_x86_feature_detected!("bmi1"),
                        "bmi2" => std::arch::is_x86_feature_detected!("bmi2"),
                        "fma" => std::arch::is_x86_feature_detected!("fma"),
                        "lzcnt" => std::arch::is_x86_feature_detected!("lzcnt"),
                        "movbe" => std::arch::is_x86_feature_detected!("movbe"),
                        "f16c" => std::arch::is_x86_feature_detected!("f16c"),
                        _ => std::arch::is_x86_feature_detected!("popcnt"),
                    })
            })
        }
        #[cfg(not(retina_ittiam_v3))]
        {
            false
        }
    }

    unsafe fn rt_avc_open(cores: i32, arch: i32) -> *mut c_void {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_open(cores, arch);
        }
        ffi::rt_avc_open(cores, arch)
    }
    unsafe fn rt_avc_decode(d: *mut c_void, data: *const u8, len: usize, ts: u32, cb: Cb, ctx: *mut c_void) -> i32 {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_decode(d, data, len, ts, cb, ctx);
        }
        ffi::rt_avc_decode(d, data, len, ts, cb, ctx)
    }
    unsafe fn rt_avc_flush(d: *mut c_void, cb: Cb, ctx: *mut c_void) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_flush(d, cb, ctx);
        }
        ffi::rt_avc_flush(d, cb, ctx)
    }
    unsafe fn rt_avc_close(d: *mut c_void) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_close(d);
        }
        ffi::rt_avc_close(d)
    }
    unsafe fn rt_avc_avx2(d: *mut c_void, mask: u32) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_avx2(d, mask);
        }
        ffi::rt_avc_avx2(d, mask)
    }
    unsafe fn rt_avc_mt_open(k: i32, arch: i32) -> *mut c_void {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_mt_open(k, arch);
        }
        ffi::rt_avc_mt_open(k, arch)
    }
    unsafe fn rt_avc_mt_decode(d: *mut c_void, data: *const u8, len: usize, ts: u32, cb: Cb, ctx: *mut c_void) -> i32 {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_mt_decode(d, data, len, ts, cb, ctx);
        }
        ffi::rt_avc_mt_decode(d, data, len, ts, cb, ctx)
    }
    unsafe fn rt_avc_mt_flush(d: *mut c_void, cb: Cb, ctx: *mut c_void) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_mt_flush(d, cb, ctx);
        }
        ffi::rt_avc_mt_flush(d, cb, ctx)
    }
    unsafe fn rt_avc_mt_close(d: *mut c_void) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_mt_close(d);
        }
        ffi::rt_avc_mt_close(d)
    }
    unsafe fn rt_avc_mt_set_sink(d: *mut c_void, cb: Option<Cb>, ctx: *mut c_void) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_mt_set_sink(d, cb, ctx);
        }
        ffi::rt_avc_mt_set_sink(d, cb, ctx)
    }
    unsafe fn rt_avc_mt_set_reads(d: *mut c_void, reads: i32) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_avc_mt_set_reads(d, reads);
        }
        ffi::rt_avc_mt_set_reads(d, reads)
    }
    unsafe fn rt_hevc_set_reads(d: *mut c_void, reads: i32) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_hevc_set_reads(d, reads);
        }
        ffi::rt_hevc_set_reads(d, reads)
    }
    unsafe fn rt_hevc_open(cores: i32, arch: i32) -> *mut c_void {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_hevc_open(cores, arch);
        }
        ffi::rt_hevc_open(cores, arch)
    }
    unsafe fn rt_hevc_decode(d: *mut c_void, data: *const u8, len: usize, ts: u32, cb: Cb, ctx: *mut c_void) -> i32 {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_hevc_decode(d, data, len, ts, cb, ctx);
        }
        ffi::rt_hevc_decode(d, data, len, ts, cb, ctx)
    }
    unsafe fn rt_hevc_flush(d: *mut c_void, cb: Cb, ctx: *mut c_void) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_hevc_flush(d, cb, ctx);
        }
        ffi::rt_hevc_flush(d, cb, ctx)
    }
    unsafe fn rt_hevc_close(d: *mut c_void) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_hevc_close(d);
        }
        ffi::rt_hevc_close(d)
    }
    unsafe fn rt_hevc_release(d: *mut c_void, y: *const u8) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_hevc_release(d, y);
        }
        ffi::rt_hevc_release(d, y)
    }
    unsafe fn rt_hevc_set_async(d: *mut c_void, nsets: i32, on: i32) {
        #[cfg(retina_ittiam_v3)]
        if v3() {
            return ffi::v3_rt_hevc_set_async(d, nsets, on);
        }
        ffi::rt_hevc_set_async(d, nsets, on)
    }

    /// The SIMD level for the decoders' function tables (`RT_ARCH_*`).
    fn arch() -> i32 {
        if let Some(a) = std::env::var("RETINA_ITTIAM_ARCH").ok().and_then(|v| v.parse().ok()) {
            return a;
        }
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
                3
            } else if std::arch::is_x86_feature_detected!("sse4.2") {
                2
            } else {
                0
            }
        }
        // AArch64: NEON is always there.
        #[cfg(not(target_arch = "x86_64"))]
        4
    }

    /// What the C callback needs: the caller's sink, and a panic of it to carry past C.
    struct Ctx<'a> {
        out: &'a mut dyn FnMut(Picture<'_>),
        conv: &'a mut Conv,
        panic: Option<Box<dyn std::any::Any + Send>>,
    }

    extern "C" fn on_pic(ctx: *mut c_void, p: *const RtPic) {
        // SAFETY: `ctx` is the `Ctx` that `call` passes for the duration of the C call, and `p`
        // points to a picture the wrapper fills for this callback only.
        let (ctx, p) = unsafe { (&mut *(ctx as *mut Ctx), &*p) };
        if ctx.panic.is_some() {
            return;
        }
        if let Err(e) = deliver(p, ctx.conv, ctx.out) {
            ctx.panic = Some(e);
        }
    }

    /// One picture of a wrapper to `out`, at 8 bits; `Err` is a panic of `out`.
    fn deliver(p: &RtPic, conv: &mut Conv, out: &mut dyn FnMut(Picture<'_>)) -> std::thread::Result<()> {
        let (w, h, sy, suv) = (p.w as usize, p.h as usize, p.sy as usize, p.suv as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        if w == 0 || h == 0 || sy < w || suv < cw || p.y.is_null() || p.u.is_null() || p.v.is_null() {
            return Ok(());
        }
        let tag = p.ts as u64;
        let r = if p.depth > 8 {
            if !(p.y as usize).is_multiple_of(2) || !(p.u as usize).is_multiple_of(2) || !(p.v as usize).is_multiple_of(2) {
                return Ok(());
            }
            // SAFETY: as below, with two bytes per sample (buffers are 64-byte aligned).
            let (y, u, v) = unsafe {
                (
                    std::slice::from_raw_parts(p.y as *const u16, sy * (h - 1) + w),
                    std::slice::from_raw_parts(p.u as *const u16, suv * (ch - 1) + cw),
                    std::slice::from_raw_parts(p.v as *const u16, suv * (ch - 1) + cw),
                )
            };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                conv.emit(w, h, p.depth, (true, true), [Pl::U16(y, sy), Pl::U16(u, suv), Pl::U16(v, suv)], tag, out)
            }))
        } else {
            // SAFETY: the wrapper's output buffers hold `stride * rows` samples per plane
            // (allocated for the coded size, which is at least the picture size).
            let (y, u, v) = unsafe {
                (
                    std::slice::from_raw_parts(p.y, sy * (h - 1) + w),
                    std::slice::from_raw_parts(p.u, suv * (ch - 1) + cw),
                    std::slice::from_raw_parts(p.v, suv * (ch - 1) + cw),
                )
            };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| out(Picture { w, h, y, u, v, sy, suv, tag, hi: None })))
        };
        r
    }

    /// Run one C call with `out` as the picture sink; a panic in `out` resumes here.
    fn call(out: &mut dyn FnMut(Picture<'_>), conv: &mut Conv, f: impl FnOnce(Cb, *mut c_void)) {
        let mut ctx = Ctx { out, conv, panic: None };
        f(on_pic, &mut ctx as *mut Ctx as *mut c_void);
        if let Some(p) = ctx.panic {
            std::panic::resume_unwind(p);
        }
    }

    /// Length-prefixed NAL units to Annex B, after `head` (parameter sets) when given.
    fn annexb(buf: &mut Vec<u8>, sample: &[u8], nal_len: usize, head: Option<&[u8]>) -> Result<()> {
        buf.clear();
        if let Some(h) = head {
            buf.extend_from_slice(h);
        }
        super::h264::to_annexb(sample, nal_len, buf);
        if buf.len() > u32::MAX as usize {
            bail!("a sample of {} bytes is too large to decode", buf.len());
        }
        Ok(())
    }

    fn start_codes(nals: &[Vec<u8>]) -> Vec<u8> {
        let mut v = vec![];
        for n in nals {
            v.extend_from_slice(&[0, 0, 0, 1]);
            v.extend_from_slice(n);
        }
        v
    }

    /// libavc AVX2 functions switched on over its SSE4.2 set (one bit per group, see
    /// `rt_avc_avx2`). Five groups decode bit-exactly (mask 242: chroma horizontal deblocking,
    /// Hadamard, chroma inter prediction, luma copy, 4x4 inverse transform) but save nothing
    /// measurable (300 4K frames: 8.97 s against 8.66 s of CPU); the hot ones (luma qpel
    /// prediction, luma deblocking, bi-prediction) are not exact. So none by default;
    /// RETINA_AVC_AVX2 sets the mask for developer checks.
    fn avc_avx2_mask() -> u32 {
        std::env::var("RETINA_AVC_AVX2").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
    }

    /// A parallel sink (`Decoder::parallel`), called from the decoder's threads.
    struct ParSink {
        f: *const (dyn Fn(Picture<'_>) + Sync),
        panic: std::sync::Mutex<Option<Box<dyn std::any::Any + Send>>>,
    }

    extern "C" fn on_pic_par(ctx: *mut c_void, p: *const RtPic) {
        // SAFETY: `ctx` is the boxed `ParSink` the decoder holds while the sink is set; `p`
        // points to a picture valid for this call.
        let (sink, p) = unsafe { (&*(ctx as *const ParSink), &*p) };
        if sink.panic.lock().map(|g| g.is_some()).unwrap_or(true) {
            return;
        }
        let (w, h, sy, suv) = (p.w as usize, p.h as usize, p.sy as usize, p.suv as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        if p.depth != 8 || w == 0 || h == 0 || sy < w || suv < cw || p.y.is_null() || p.u.is_null() || p.v.is_null() {
            return;
        }
        // SAFETY: as in `on_pic`: the planes hold `stride * rows` samples.
        let (y, u, v) = unsafe {
            (
                std::slice::from_raw_parts(p.y, sy * (h - 1) + w),
                std::slice::from_raw_parts(p.u, suv * (ch - 1) + cw),
                std::slice::from_raw_parts(p.v, suv * (ch - 1) + cw),
            )
        };
        // SAFETY: the sink outlives the decoder's use of it (`Decoder::parallel`).
        let f = unsafe { &*sink.f };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(Picture { w, h, y, u, v, sy, suv, tag: p.ts as u64, hi: None })));
        if let Err(e) = r {
            if let Ok(mut g) = sink.panic.lock() {
                *g = Some(e);
            }
        }
    }

    pub struct Avc {
        d: *mut c_void,
        par: Option<Box<ParSink>>,
        /// Frame threads (`retina_avc_mt.c`): several libavc contexts in lockstep.
        mt: bool,
        threads: usize,
        /// Something was decoded since the decoder opened.
        used: bool,
        nal_len: usize,
        headers: Vec<u8>,
        buf: Vec<u8>,
        conv: Conv,
        /// What the consumer reads ([`Decoder::reads`]), bit 0 luma, bit 1 chroma.
        reads: i32,
    }

    /// Frame threads for H.264: on unless `RETINA_AVC_MT=0` (developer A/B checks).
    fn avc_mt_enabled() -> bool {
        std::env::var("RETINA_AVC_MT").map(|v| v != "0").unwrap_or(true)
    }

    impl Avc {
        pub fn new(avcc: &[u8], threads: usize) -> Result<Avc> {
            let cfg = super::parse_avcc(avcc)?;
            let headers = start_codes(&cfg.sps.iter().chain(&cfg.pps).cloned().collect::<Vec<_>>());
            // Frame threads need progressive pictures (no field or MBAFF coding); the C side
            // also falls back to one decoder when an interlaced SPS shows up in the stream.
            let progressive = cfg.sps.first().and_then(|s| super::h264::parse_sps(s).ok()).is_some_and(|s| s.frame_mbs_only);
            let mt = threads > 1 && progressive && avc_mt_enabled();
            // SAFETY: plain C constructors; null on failure.
            // libavc's AVX2 functions are not bit-exact (luma differs by up to 7 on an I frame
            // of a High profile clip); its SSE4.2 ones, upstream's default, are.
            let d = if mt {
                unsafe { rt_avc_mt_open(threads.min(32) as i32, arch().min(2)) }
            } else {
                unsafe { rt_avc_open(threads.clamp(1, 4) as i32, arch().min(2)) }
            };
            if d.is_null() {
                return Err(anyhow!("H.264 decoder (libavc): cannot open"));
            }
            let mask = avc_avx2_mask();
            if mask != 0 && arch() == 3 && !mt {
                // SAFETY: `d` is open; the mask names functions the CPU can run (AVX2 and FMA).
                unsafe { rt_avc_avx2(d, mask) };
            }
            Ok(Avc { d, par: None, mt, threads, used: false, nal_len: cfg.nal_len, headers, buf: Vec::with_capacity(1 << 20), conv: Conv::default(), reads: 3 })
        }
    }

    /// Does the sample start with an IDR picture (NAL type 5 before any other slice)?
    fn starts_with_idr(sample: &[u8], nal_len: usize) -> bool {
        super::nals(sample, nal_len).iter().find_map(|n| n.first().map(|b| b & 0x1f).filter(|t| (1..=5).contains(t))) == Some(5)
    }

    impl Decoder for Avc {
        fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
            if first && self.used && self.mt && !starts_with_idr(sample, self.nal_len) {
                // A range that does not start with an IDR picture could see the references the
                // last range left: start from a new decoder, as a new decoder would.
                // SAFETY: `d` is open; it is replaced at once.
                unsafe { rt_avc_mt_close(self.d) };
                // SAFETY: plain C constructor; null on failure.
                self.d = unsafe { rt_avc_mt_open(self.threads.min(32) as i32, arch().min(2)) };
                if self.d.is_null() {
                    return Err(anyhow!("H.264 decoder (libavc): cannot open"));
                }
                if let Some(p) = &self.par {
                    // SAFETY: `d` is open and idle; the sink box lives as long as `self.par`.
                    unsafe { rt_avc_mt_set_sink(self.d, Some(on_pic_par), &**p as *const ParSink as *mut c_void) };
                }
                if self.reads != 3 {
                    // SAFETY: `d` is open and idle.
                    unsafe { rt_avc_mt_set_reads(self.d, self.reads) };
                }
            }
            self.used = true;
            annexb(&mut self.buf, sample, self.nal_len, first.then_some(&self.headers[..]))?;
            let (d, buf, mt) = (self.d, &self.buf, self.mt);
            // SAFETY: `d` is open; `buf` stays alive and unchanged during the call (the
            // frame-threaded decoder copies it).
            call(out, &mut self.conv, |cb, ctx| unsafe {
                if mt {
                    rt_avc_mt_decode(d, buf.as_ptr(), buf.len(), tag as u32, cb, ctx);
                } else {
                    rt_avc_decode(d, buf.as_ptr(), buf.len(), tag as u32, cb, ctx);
                }
            });
            self.sink_panic();
            Ok(())
        }
        fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
            let (d, mt) = (self.d, self.mt);
            // SAFETY: `d` is open.
            call(out, &mut self.conv, |cb, ctx| unsafe {
                if mt {
                    rt_avc_mt_flush(d, cb, ctx)
                } else {
                    rt_avc_flush(d, cb, ctx)
                }
            });
            self.sink_panic();
            Ok(())
        }
        fn reusable(&self) -> bool {
            // The frame-threaded decoder costs threads and memory to set up; one per run.
            self.mt && !self.d.is_null()
        }
        fn parallel(&mut self, sink: Option<&(dyn Fn(Picture<'_>) + Sync)>) -> bool {
            if !self.mt {
                return false;
            }
            match sink {
                Some(f) => {
                    // SAFETY: only the lifetime is erased; the caller keeps the sink alive
                    // until `parallel(None)` or the drop (both wait for the decoder's threads).
                    let f: *const (dyn Fn(Picture<'_>) + Sync) = unsafe { std::mem::transmute(f as *const (dyn Fn(Picture<'_>) + Sync + '_)) };
                    let p = Box::new(ParSink { f, panic: std::sync::Mutex::new(None) });
                    // SAFETY: `d` is open; the box lives in `self.par` until the sink is unset.
                    unsafe { rt_avc_mt_set_sink(self.d, Some(on_pic_par), &*p as *const ParSink as *mut c_void) };
                    self.par = Some(p);
                }
                None => {
                    // SAFETY: `d` is open; the call drains the decoder before it returns.
                    unsafe { rt_avc_mt_set_sink(self.d, None, std::ptr::null_mut()) };
                    self.par = None;
                }
            }
            true
        }
        fn reads(&mut self, luma: bool, chroma: bool) {
            self.reads = luma as i32 | (chroma as i32) << 1;
            if self.mt {
                // SAFETY: `d` is open (between ranges: nothing is decoding).
                unsafe { rt_avc_mt_set_reads(self.d, self.reads) };
            }
        }
    }

    impl Avc {
        /// A panic of the parallel sink, resumed on the caller's thread.
        fn sink_panic(&mut self) {
            let p = self.par.as_ref().and_then(|s| s.panic.lock().ok().and_then(|mut g| g.take()));
            if let Some(p) = p {
                std::panic::resume_unwind(p);
            }
        }
    }

    impl Drop for Avc {
        fn drop(&mut self) {
            // SAFETY: closed once, here.
            unsafe {
                if self.mt {
                    rt_avc_mt_close(self.d)
                } else {
                    rt_avc_close(self.d)
                }
            }
        }
    }

    /// libhevc here decodes 4:2:0 at 8 or 10 bits (Main, Main 10); other streams stay with
    /// rust_h265.
    pub fn hevc_supported(hvcc: &[u8]) -> bool {
        hvcc.len() >= 23 && hvcc[16] & 3 == 1 && hvcc[17] & 7 <= 2 && hvcc[17] & 7 == hvcc[18] & 7
    }

    pub struct Hevc {
        d: *mut c_void,
        nal_len: usize,
        headers: Vec<u8>,
        buf: Vec<u8>,
        conv: Conv,
        /// Skip the RASL pictures of the IRAP decoding started at (they need earlier pictures).
        skip_rasl: bool,
        /// With `Decoder::parallel`: threads that map pictures from the wrapper's output sets
        /// while it decodes the next ones into the other sets.
        par: Option<Box<HevcPar>>,
        ring: std::sync::Arc<super::RingDone>,
        map_threads: usize,
    }

    struct HevcPar {
        pool: super::MapPool,
        ring: std::sync::Arc<super::RingDone>,
        d: SendPtr,
    }

    #[derive(Clone, Copy)]
    struct SendPtr(*mut c_void);
    // SAFETY: the wrapper's release is thread-safe, and the decoder is closed only after every
    // mapping job is done (`Hevc::drop` waits).
    unsafe impl Send for SendPtr {}

    /// A picture of the wrapper, moved to a mapping thread (its set stays out of the decoder's
    /// hands until released).
    struct SendPic(RtPic);
    // SAFETY: the planes stay valid and unwritten until `rt_hevc_release`.
    unsafe impl Send for SendPic {}

    extern "C" fn on_pic_hevc_par(ctx: *mut c_void, p: *const RtPic) {
        // SAFETY: `ctx` is the boxed `HevcPar` that `Hevc` keeps while the call runs; `p` is
        // valid for this callback, and its planes until released.
        let (par, p) = unsafe { (&*(ctx as *const HevcPar), &*p) };
        let pic = SendPic(RtPic { ..*p });
        let (ring, sink, d) = (par.ring.clone(), par.pool.sink, par.d);
        ring.st.lock().unwrap_or_else(|e| e.into_inner()).in_flight += 1;
        let job: super::MapJob = Box::new(move || {
            let (pic, sink, d) = (pic, sink, d);
            thread_local! {
                static CONV: std::cell::RefCell<Conv> = std::cell::RefCell::new(Conv::default());
            }
            let r = CONV.with(|c| {
                // SAFETY: see `super::SinkPtr`.
                let mut out = |q: Picture<'_>| unsafe { (*sink.0)(q) };
                deliver(&pic.0, &mut c.borrow_mut(), &mut out)
            });
            // SAFETY: the set was handed out by `d`, which is still open (see `SendPtr`).
            unsafe { rt_hevc_release(d.0, pic.0.y) };
            let mut g = ring.st.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = r {
                g.panic.get_or_insert(e);
            }
            g.in_flight -= 1;
            ring.cv.notify_all();
        });
        if let Some(Err(e)) = par.pool.tx.as_ref().map(|t| t.send(job)) {
            (e.0)();
        }
    }

    impl Hevc {
        /// Until every picture handed to the mapping threads is mapped; a sink panic resumes here.
        fn par_wait(&mut self) {
            if let Some(p) = self.ring.wait() {
                std::panic::resume_unwind(p);
            }
        }
    }

    impl Hevc {
        pub fn new(hvcc: &[u8], nal_len: usize, threads: usize) -> Result<Hevc> {
            let cfg = hevc::parse_hvcc(hvcc).unwrap_or(hevc::HvcConfig { nal_len, nals: vec![] });
            // SAFETY: plain C constructor; null on failure.
            // Up to 16: six lockstep instances of 3 workers (`retina_hevc.c`).
            let d = unsafe { rt_hevc_open(threads.clamp(1, 16) as i32, arch()) };
            if d.is_null() {
                return Err(anyhow!("HEVC decoder (libhevc): cannot open"));
            }
            Ok(Hevc {
                d,
                nal_len: cfg.nal_len,
                headers: start_codes(&cfg.nals),
                buf: Vec::with_capacity(1 << 20),
                conv: Conv::default(),
                skip_rasl: true,
                par: None,
                ring: Default::default(),
                map_threads: threads.div_ceil(2).clamp(1, 4),
            })
        }
    }

    impl Decoder for Hevc {
        fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
            let units = super::nals(sample, self.nal_len);
            let Some(&vcl) = units.iter().find(|n| hevc::nal_type(n) < 32) else { return Ok(()) };
            let ty = hevc::nal_type(vcl);
            if first {
                self.skip_rasl = true;
            } else if matches!(ty, 8 | 9) && self.skip_rasl {
                return Ok(());
            } else if ty <= 5 || (16..=23).contains(&ty) {
                self.skip_rasl = false;
            }
            // A range starts with the configuration's parameter sets, unless its first sample
            // carries its own (hev1): after a mid-stream change of size those are the right
            // ones, and libhevc keeps the first SPS it sees before a picture.
            let own_sps = first && units.iter().any(|n| hevc::nal_type(n) == 33);
            annexb(&mut self.buf, sample, self.nal_len, (first && !own_sps).then_some(&self.headers[..]))?;
            let (d, buf) = (self.d, &self.buf);
            if let Some(par) = self.par.as_ref() {
                // SAFETY: `d` is open; `buf` stays alive and unchanged during the call; the
                // context is the boxed `HevcPar`, alive until `parallel(None)` or the drop.
                unsafe { rt_hevc_decode(d, buf.as_ptr(), buf.len(), tag as u32, on_pic_hevc_par, &**par as *const HevcPar as *mut c_void) };
                if let Some(p) = self.ring.st.lock().unwrap_or_else(|e| e.into_inner()).panic.take() {
                    std::panic::resume_unwind(p);
                }
                return Ok(());
            }
            // SAFETY: `d` is open; `buf` stays alive and unchanged during the call.
            call(out, &mut self.conv, |cb, ctx| unsafe {
                rt_hevc_decode(d, buf.as_ptr(), buf.len(), tag as u32, cb, ctx);
            });
            Ok(())
        }
        fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
            let d = self.d;
            if let Some(par) = self.par.as_ref() {
                // SAFETY: as in `decode`.
                unsafe { rt_hevc_flush(d, on_pic_hevc_par, &**par as *const HevcPar as *mut c_void) };
                self.par_wait();
                return Ok(());
            }
            // SAFETY: `d` is open.
            call(out, &mut self.conv, |cb, ctx| unsafe { rt_hevc_flush(d, cb, ctx) });
            Ok(())
        }
        fn parallel(&mut self, sink: Option<&(dyn Fn(Picture<'_>) + Sync)>) -> bool {
            static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if *OFF.get_or_init(|| std::env::var_os("RETINA_HEVC_PAR").is_some_and(|v| v == "0")) {
                return false;
            }
            self.par_wait();
            self.par = None;
            match sink {
                Some(f) => {
                    // SAFETY: only the lifetime is erased; the caller keeps the sink alive
                    // until `parallel(None)` or the drop, which both wait for the mapping jobs.
                    let f: *const (dyn Fn(Picture<'_>) + Sync) = unsafe { std::mem::transmute(f as *const (dyn Fn(Picture<'_>) + Sync + '_)) };
                    let pool = super::MapPool::start(self.map_threads, super::SinkPtr(f));
                    self.par = Some(Box::new(HevcPar { pool, ring: self.ring.clone(), d: SendPtr(self.d) }));
                    // SAFETY: `d` is open and idle. Two sets more than mapping threads: one being
                    // decoded into, one waiting for a thread.
                    unsafe { rt_hevc_set_async(self.d, self.map_threads as i32 + 2, 1) };
                }
                // SAFETY: `d` is open and idle (every set released above).
                None => unsafe { rt_hevc_set_async(self.d, 1, 0) },
            }
            true
        }
        fn reads(&mut self, luma: bool, chroma: bool) {
            // SAFETY: `d` is open (between ranges: nothing is decoding).
            unsafe { rt_hevc_set_reads(self.d, luma as i32 | (chroma as i32) << 1) };
        }
    }

    impl Drop for Hevc {
        fn drop(&mut self) {
            // No mapping job may still read a set or call the sink.
            let _ = self.ring.wait();
            self.par = None;
            // SAFETY: closed once, here.
            unsafe { rt_hevc_close(self.d) }
        }
    }
}

#[cfg_attr(retina_libvpx, allow(dead_code))]
struct Vp8Dec {
    dec: vp8_decoder::Decoder,
}

impl Decoder for Vp8Dec {
    fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, _first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        if let Ok(Some(p)) = self.dec.decode(sample) {
            out(Picture { w: p.width as usize, h: p.height as usize, y: p.y, u: p.u, v: p.v, sy: p.y_stride, suv: p.uv_stride, tag, hi: None });
        }
        Ok(())
    }
    fn flush(&mut self, _out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        Ok(())
    }
}

#[cfg_attr(retina_libvpx, allow(dead_code))]
struct Vp9Dec {
    dec: rusty_vp9::Vp9Decoder,
    conv: Conv,
}

#[cfg_attr(retina_libvpx, allow(dead_code))]
struct Vp9MtDec {
    dec: vp9_mt::Vp9Decoder,
    conv: Conv,
}

#[cfg_attr(retina_libvpx, allow(dead_code))]
impl Vp9MtDec {
    fn drain(&mut self, out: &mut dyn FnMut(Picture<'_>)) {
        while let Ok(f) = self.dec.next_frame() {
            let (w, h) = (f.width as usize, f.height as usize);
            let ss = (f.subsampling_x == 1, f.subsampling_y == 1);
            let tag = f.pts.map(|p| p as u64).unwrap_or(u64::MAX);
            let pl = |i: usize| match (f.planes.get(i), f.bit_depth > 8) {
                (Some(p), false) => Pl::U8(p, f.strides[i]),
                (Some(p), true) => Pl::Le16(p, f.strides[i]),
                (None, _) => Pl::None,
            };
            self.conv.emit(w, h, f.bit_depth, ss, [pl(0), pl(1), pl(2)], tag, out);
        }
    }
}

impl Decoder for Vp9MtDec {
    fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, _first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let _ = self.dec.push(sample, Some(tag as i64));
        self.drain(out);
        Ok(())
    }
    fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        self.dec.flush();
        self.drain(out);
        Ok(())
    }
}

#[cfg_attr(retina_libvpx, allow(dead_code))]
impl Vp9Dec {
    fn drain(&mut self, out: &mut dyn FnMut(Picture<'_>)) {
        while let Ok(f) = self.dec.next_frame() {
            let (w, h) = (f.width as usize, f.height as usize);
            let ss = (f.subsampling_x == 1, f.subsampling_y == 1);
            let tag = f.pts.map(|p| p as u64).unwrap_or(u64::MAX);
            let pl = |i: usize| match (f.planes.get(i), f.bit_depth > 8) {
                (Some(p), false) => Pl::U8(p, f.strides[i]),
                (Some(p), true) => Pl::Le16(p, f.strides[i]),
                (None, _) => Pl::None,
            };
            self.conv.emit(w, h, f.bit_depth, ss, [pl(0), pl(1), pl(2)], tag, out);
        }
    }
}

impl Decoder for Vp9Dec {
    fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, _first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let _ = self.dec.push(sample, Some(tag as i64));
        self.drain(out);
        Ok(())
    }
    fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        self.dec.flush();
        self.drain(out);
        Ok(())
    }
}

/// libvpx's VP9 decoder, statically linked (see build.rs).
#[cfg(retina_libvpx)]
mod vpx {
    use super::{Conv, Decoder, Picture, Pl};
    use anyhow::{bail, Result};
    use std::os::raw::{c_char, c_int, c_long, c_uint, c_void};

    #[repr(C)]
    struct CodecCtx {
        name: *const c_char,
        iface: *const c_void,
        err: c_int,
        err_detail: *const c_char,
        init_flags: c_long,
        config: *const c_void,
        priv_: *mut c_void,
    }

    #[repr(C)]
    struct DecCfg {
        threads: c_uint,
        w: c_uint,
        h: c_uint,
    }

    #[repr(C)]
    struct Image {
        fmt: c_int,
        cs: c_int,
        range: c_int,
        w: c_uint,
        h: c_uint,
        bit_depth: c_uint,
        d_w: c_uint,
        d_h: c_uint,
        r_w: c_uint,
        r_h: c_uint,
        x_chroma_shift: c_uint,
        y_chroma_shift: c_uint,
        planes: [*mut u8; 4],
        stride: [c_int; 4],
        bps: c_int,
        user_priv: *mut c_void,
    }

    extern "C" {
        fn vpx_codec_vp9_dx() -> *const c_void;
        fn vpx_codec_vp8_dx() -> *const c_void;
        fn vpx_codec_dec_init_ver(ctx: *mut CodecCtx, iface: *const c_void, cfg: *const DecCfg, flags: c_long, ver: c_int) -> c_int;
        fn vpx_codec_decode(ctx: *mut CodecCtx, data: *const u8, size: c_uint, user_priv: *mut c_void, deadline: c_long) -> c_int;
        fn vpx_codec_get_frame(ctx: *mut CodecCtx, iter: *mut *const c_void) -> *const Image;
        fn vpx_codec_destroy(ctx: *mut CodecCtx) -> c_int;
        fn vpx_codec_control_(ctx: *mut CodecCtx, ctrl_id: c_int, ...) -> c_int;
    }

    /// VPX_DECODER_ABI_VERSION of libvpx 1.15 (3 + codec 4 + image 5).
    const ABI: c_int = 12;
    const VP9D_SET_ROW_MT: c_int = 268;
    const FMT_HIGHBITDEPTH: c_int = 0x800;

    pub struct VpxDec {
        ctx: Box<CodecCtx>,
        conv: Conv,
    }

    // SAFETY: the context is owned by this value and only used through `&mut self`.
    unsafe impl Send for VpxDec {}

    impl VpxDec {
        pub fn new(threads: usize) -> Result<VpxDec> {
            // SAFETY: returns a static interface pointer.
            Self::open(unsafe { vpx_codec_vp9_dx() }, threads, true)
        }

        pub fn new_vp8(threads: usize) -> Result<VpxDec> {
            // SAFETY: returns a static interface pointer.
            Self::open(unsafe { vpx_codec_vp8_dx() }, threads, false)
        }

        fn open(iface: *const c_void, threads: usize, vp9: bool) -> Result<VpxDec> {
            let mut ctx = Box::new(CodecCtx {
                name: std::ptr::null(),
                iface: std::ptr::null(),
                err: 0,
                err_detail: std::ptr::null(),
                init_flags: 0,
                config: std::ptr::null(),
                priv_: std::ptr::null_mut(),
            });
            let cfg = DecCfg { threads: threads.clamp(1, 16) as c_uint, w: 0, h: 0 };
            // SAFETY: `ctx` and `cfg` are valid for the call; libvpx copies the configuration.
            let r = unsafe { vpx_codec_dec_init_ver(&mut *ctx, iface, &cfg, 0, ABI) };
            if r != 0 {
                bail!("libvpx: cannot open the decoder (error {r})");
            }
            if threads > 1 && vp9 {
                // SAFETY: a live decoder; the control takes one int.
                unsafe { vpx_codec_control_(&mut *ctx, VP9D_SET_ROW_MT, 1 as c_int) };
            }
            Ok(VpxDec { ctx, conv: Conv::default() })
        }

        fn drain(&mut self, out: &mut dyn FnMut(Picture<'_>)) {
            let mut iter: *const c_void = std::ptr::null();
            loop {
                // SAFETY: a live decoder; the image stays valid until the next decode call.
                let img = unsafe { vpx_codec_get_frame(&mut *self.ctx, &mut iter) };
                if img.is_null() {
                    return;
                }
                // SAFETY: libvpx returned a valid image; its planes hold d_w x d_h samples
                // (chroma subsampled by the shifts) at the given strides.
                unsafe {
                    let im = &*img;
                    let (w, h) = (im.d_w as usize, im.d_h as usize);
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let ss = (im.x_chroma_shift == 1, im.y_chroma_shift == 1);
                    let (cw, ch) = (if ss.0 { w.div_ceil(2) } else { w }, if ss.1 { h.div_ceil(2) } else { h });
                    let high = im.fmt & FMT_HIGHBITDEPTH != 0;
                    let depth = if high { im.bit_depth.max(8) } else { 8 };
                    let tag = im.user_priv as u64;
                    let plane = |i: usize, pw: usize, ph: usize| -> Pl {
                        let st = im.stride[i].max(0) as usize;
                        if im.planes[i].is_null() || st == 0 {
                            return Pl::None;
                        }
                        if high {
                            Pl::Le16(std::slice::from_raw_parts(im.planes[i], st * (ph - 1) + pw * 2), st)
                        } else {
                            Pl::U8(std::slice::from_raw_parts(im.planes[i], st * (ph - 1) + pw), st)
                        }
                    };
                    let planes = [plane(0, w, h), plane(1, cw, ch), plane(2, cw, ch)];
                    self.conv.emit(w, h, depth, ss, planes, tag, out);
                }
            }
        }
    }

    impl Decoder for VpxDec {
        fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, _first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
            // SAFETY: `sample` is valid for its length during the call; libvpx copies what it keeps.
            let r = unsafe { vpx_codec_decode(&mut *self.ctx, sample.as_ptr(), sample.len() as c_uint, tag as usize as *mut c_void, 0) };
            if r == 0 {
                self.drain(out);
            }
            // A damaged frame is skipped, as the Rust decoders do.
            Ok(())
        }
        fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
            // SAFETY: a null buffer flushes the decoder.
            unsafe { vpx_codec_decode(&mut *self.ctx, std::ptr::null(), 0, std::ptr::null_mut(), 0) };
            self.drain(out);
            Ok(())
        }
    }

    #[repr(C)]
    struct FtPic {
        y: *const u8,
        u: *const u8,
        v: *const u8,
        w: c_uint,
        h: c_uint,
        sy: c_uint,
        suv: c_uint,
        tag: u64,
    }

    type FtCb = extern "C" fn(*mut c_void, *const FtPic);

    extern "C" {
        fn rt_vp8ft_open(threads: c_int) -> *mut c_void;
        fn rt_vp8ft_decode(d: *mut c_void, data: *const u8, len: usize, tag: u64, cb: FtCb, ctx: *mut c_void) -> c_int;
        fn rt_vp8ft_flush(d: *mut c_void, cb: FtCb, ctx: *mut c_void);
        fn rt_vp8ft_set_sink(d: *mut c_void, cb: Option<FtCb>, ctx: *mut c_void);
        fn rt_vp8ft_close(d: *mut c_void);
        fn rt_vp8ft_restart(d: *mut c_void);
    }

    /// The planes of a picture from the frame-threaded decoder (valid during the callback).
    fn ft_picture(p: &FtPic) -> Option<Picture<'_>> {
        let (w, h, sy, suv) = (p.w as usize, p.h as usize, p.sy as usize, p.suv as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        if w == 0 || h == 0 || sy < w || suv < cw || p.y.is_null() || p.u.is_null() || p.v.is_null() {
            return None;
        }
        // SAFETY: the decoder's buffers hold at least `stride * rows` samples per plane for
        // the coded size (a multiple of 16, at least the picture size), plus borders.
        unsafe {
            Some(Picture {
                w,
                h,
                y: std::slice::from_raw_parts(p.y, sy * (h - 1) + w),
                u: std::slice::from_raw_parts(p.u, suv * (ch - 1) + cw),
                v: std::slice::from_raw_parts(p.v, suv * (ch - 1) + cw),
                sy,
                suv,
                tag: p.tag,
                hi: None,
            })
        }
    }

    /// The caller's `out` for one C call, and a panic of it to carry past C.
    struct FtCtx<'a> {
        out: &'a mut dyn FnMut(Picture<'_>),
        panic: Option<Box<dyn std::any::Any + Send>>,
    }

    extern "C" fn ft_on_pic(ctx: *mut c_void, p: *const FtPic) {
        // SAFETY: `ctx` is the `FtCtx` of the running call; `p` is valid for this callback.
        let (ctx, p) = unsafe { (&mut *(ctx as *mut FtCtx), &*p) };
        if ctx.panic.is_some() {
            return;
        }
        if let Some(pic) = ft_picture(p) {
            if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (ctx.out)(pic))) {
                ctx.panic = Some(e);
            }
        }
    }

    /// A parallel sink (`Decoder::parallel`), called from the decoder's worker threads.
    struct FtSink {
        f: *const (dyn Fn(Picture<'_>) + Sync),
        panic: std::sync::Mutex<Option<Box<dyn std::any::Any + Send>>>,
    }

    extern "C" fn ft_on_pic_par(ctx: *mut c_void, p: *const FtPic) {
        // SAFETY: `ctx` is the boxed `FtSink` the decoder holds while the sink is set; `p` is
        // valid for this call.
        let (sink, p) = unsafe { (&*(ctx as *const FtSink), &*p) };
        if sink.panic.lock().map(|g| g.is_some()).unwrap_or(true) {
            return;
        }
        let Some(pic) = ft_picture(p) else { return };
        // SAFETY: the sink outlives the decoder's use of it (`Decoder::parallel`).
        let f = unsafe { &*sink.f };
        if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(pic))) {
            if let Ok(mut g) = sink.panic.lock() {
                *g = Some(e);
            }
        }
    }

    /// VP8 with frame threads (`third_party/vp8ft/rt_vp8ft.c`): the same pictures as libvpx.
    pub struct Vp8Ft {
        d: *mut c_void,
        par: Option<Box<FtSink>>,
        /// Something was decoded since the decoder opened.
        used: bool,
    }

    // SAFETY: the decoder is owned by this value and only driven through `&mut self`; its
    // worker threads are internal.
    unsafe impl Send for Vp8Ft {}

    impl Vp8Ft {
        pub fn new(threads: usize) -> Result<Vp8Ft> {
            // SAFETY: a plain constructor; null on failure.
            let d = unsafe { rt_vp8ft_open(threads.clamp(1, 16) as c_int) };
            if d.is_null() {
                bail!("libvpx: cannot open the frame-threaded VP8 decoder");
            }
            Ok(Vp8Ft { d, par: None, used: false })
        }

        fn call(&mut self, out: &mut dyn FnMut(Picture<'_>), f: impl FnOnce(*mut c_void, FtCb, *mut c_void)) {
            let mut ctx = FtCtx { out, panic: None };
            f(self.d, ft_on_pic, &mut ctx as *mut FtCtx as *mut c_void);
            if let Some(p) = ctx.panic {
                std::panic::resume_unwind(p);
            }
            self.sink_panic();
        }

        /// A panic of the parallel sink resumes on the caller's thread.
        fn sink_panic(&mut self) {
            if let Some(p) = self.par.as_ref().and_then(|s| s.panic.lock().ok().and_then(|mut g| g.take())) {
                std::panic::resume_unwind(p);
            }
        }
    }

    impl Decoder for Vp8Ft {
        fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
            if first && self.used {
                // SAFETY: a live decoder (a new range: see `reusable`).
                unsafe { rt_vp8ft_restart(self.d) };
            }
            self.used = true;
            // SAFETY: `sample` is valid for the call (the decoder copies it); the callback
            // context lives until the call returns.
            self.call(out, |d, cb, ctx| unsafe {
                // A damaged frame is skipped, as with libvpx alone.
                let _ = rt_vp8ft_decode(d, sample.as_ptr(), sample.len(), tag, cb, ctx);
            });
            Ok(())
        }
        fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
            // SAFETY: as in `decode`.
            self.call(out, |d, cb, ctx| unsafe { rt_vp8ft_flush(d, cb, ctx) });
            Ok(())
        }
        /// A range starts at a key frame, which resets everything VP8 carries over, so the
        /// decoder (its threads and buffers) serves the next range as a new one would.
        fn reusable(&self) -> bool {
            true
        }
        fn parallel(&mut self, sink: Option<&(dyn Fn(Picture<'_>) + Sync)>) -> bool {
            // RETINA_VP8_PAR=0: pictures go to `out` in decoding order (developer A/B checks).
            static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if *OFF.get_or_init(|| std::env::var_os("RETINA_VP8_PAR").is_some_and(|v| v == "0")) {
                return false;
            }
            match sink {
                Some(f) => {
                    // SAFETY: only the lifetime is erased; the caller keeps the sink alive until
                    // `parallel(None)` or the drop, which both stop the decoder's use of it.
                    let f: *const (dyn Fn(Picture<'_>) + Sync) = unsafe { std::mem::transmute(f as *const (dyn Fn(Picture<'_>) + Sync + '_)) };
                    let s = Box::new(FtSink { f, panic: Default::default() });
                    // SAFETY: the box stays at this address while it is set.
                    unsafe { rt_vp8ft_set_sink(self.d, Some(ft_on_pic_par), &*s as *const FtSink as *mut c_void) };
                    self.par = Some(s);
                }
                None => {
                    // SAFETY: a live decoder; frames still in flight finish first.
                    unsafe {
                        rt_vp8ft_flush(self.d, ft_on_pic_drop, std::ptr::null_mut());
                        rt_vp8ft_set_sink(self.d, None, std::ptr::null_mut());
                    }
                    self.sink_panic();
                    self.par = None;
                }
            }
            true
        }
    }

    extern "C" fn ft_on_pic_drop(_ctx: *mut c_void, _p: *const FtPic) {}

    impl Drop for Vp8Ft {
        fn drop(&mut self) {
            // SAFETY: closed once; it finishes the frames in flight (which may still call the
            // sink, alive until the decoder is dropped) and joins its threads.
            unsafe { rt_vp8ft_close(self.d) };
        }
    }

    impl Drop for VpxDec {
        fn drop(&mut self) {
            // SAFETY: the context was initialised in `new` and is destroyed once.
            unsafe { vpx_codec_destroy(&mut *self.ctx) };
        }
    }
}

/// The AV1 decoder library behind [`Av1Core`]: dav1d (C, as FFmpeg uses it) where Retina
/// builds it, rav1d (its Rust port) elsewhere or with `RETINA_AV1_RAV1D=1`.
enum Av1Lib {
    Rav1d(Option<rav1d::include::dav1d::dav1d::Dav1dContext>),
    #[cfg(retina_dav1d)]
    Dav1d(*mut std::ffi::c_void),
}

/// A picture as either library gives it: planes, strides (bytes), size, bit depth, chroma
/// layout (0 = 4:0:0 .. 3 = 4:4:4), tag, its allocator record (pool slot) and the handle.
struct Av1Out {
    data: [*const u8; 3],
    stride: [isize; 2],
    w: usize,
    h: usize,
    bpc: u32,
    layout: u32,
    tag: u64,
    alloc_priv: *const std::ffi::c_void,
    held: Av1Held,
}

struct Av1Core {
    lib: Av1Lib,
    /// The shared picture pool the decoder allocates from (worker process, Unix), if any.
    #[cfg(unix)]
    pool: Option<std::sync::Arc<Av1Pool>>,
    conv: Conv,
    /// Tags whose pictures nobody wants: released without conversion.
    discard: std::collections::HashSet<u64>,
    /// The sequence header OBU of the track's `av1C`, given before the first temporal unit
    /// when that unit has none of its own.
    seq: Vec<u8>,
}

/// rav1d reports "try again" as `-EAGAIN`, whose value depends on the platform (11 on Linux
/// and Windows, 35 on macOS and the BSDs). A hard-coded -11 made every backpressure signal
/// look like a damaged unit on macOS, and the unit was dropped.
const EAGAIN: i32 = -libc::EAGAIN;

/// Use dav1d for AV1 (where it is built), unless `RETINA_AV1_RAV1D=1`.
#[cfg_attr(not(retina_dav1d), allow(dead_code))]
fn av1_use_dav1d() -> bool {
    cfg!(retina_dav1d) && std::env::var_os("RETINA_AV1_RAV1D").is_none_or(|v| v == "0")
}

impl Av1Core {
    /// `pool`: the decoder allocates its pictures there when they fit (see [`Av1Pool`]).
    #[cfg_attr(not(unix), allow(unused_variables))]
    fn with_pool(threads: usize, pool: Option<std::sync::Arc<Av1Pool>>) -> Result<Av1Core> {
        // Threads inside one decoder when `Video::decode` has fewer GOPs than cores: n_threads
        // as FFmpeg's libdav1d sets it, and a frame delay of the thread count (at most 8)
        // where FFmpeg leaves dav1d's choice (min(8, ceil(sqrt(threads))): 3 at 8 threads).
        // More frames in flight keep the threads busy on 4K: a 21 s 4K60 10-bit decode at
        // 8 threads, interleaved at load 33, 0.986 of FFmpeg's time against 1.009 with 3 frames
        // (scdet 0.913 against 0.937, blackdetect 0.935 against 1.015), with half the context
        // switches. `RETINA_AV1_DELAY` overrides it. Frame threads can wait forever on damaged
        // data; the worker process is killed by the parent's watchdog then, like after a panic.
        let delay = std::env::var("RETINA_AV1_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(if threads > 1 { threads.min(8) as i32 } else { 1 });
        #[cfg(retina_dav1d)]
        if av1_use_dav1d() {
            let (cookie, alloc, release): (*mut std::ffi::c_void, Option<dav1d_ffi::AllocCb>, Option<dav1d_ffi::ReleaseCb>) = {
                #[cfg(unix)]
                {
                    match &pool {
                        Some(p) => (
                            std::sync::Arc::as_ptr(p) as *mut std::ffi::c_void,
                            Some(dav1d_pool_alloc as dav1d_ffi::AllocCb),
                            Some(dav1d_pool_release as dav1d_ffi::ReleaseCb),
                        ),
                        None => (std::ptr::null_mut(), None, None),
                    }
                }
                #[cfg(not(unix))]
                {
                    (std::ptr::null_mut(), None, None)
                }
            };
            // SAFETY: plain C constructor; the pool (cookie) outlives the context: Av1Core
            // closes the context before dropping the pool.
            let d = unsafe { dav1d_ffi::rtd_open(threads as i32, delay, MAX_AV1_PIXELS as u32, cookie, alloc, release) };
            if d.is_null() {
                bail!("AV1 decoder: cannot open dav1d");
            }
            return Ok(Av1Core {
                lib: Av1Lib::Dav1d(d),
                #[cfg(unix)]
                pool,
                conv: Conv::default(),
                discard: Default::default(),
                seq: vec![],
            });
        }
        use rav1d::include::dav1d::dav1d::Dav1dSettings;
        use rav1d::src::lib::*;
        use std::ptr::NonNull;
        // SAFETY: the settings are initialised by dav1d_default_settings before use, and the
        // context pointer is written by dav1d_open.
        unsafe {
            let mut s: Dav1dSettings = std::mem::zeroed();
            dav1d_default_settings(NonNull::new(&mut s).unwrap());
            s.n_threads = threads as i32;
            s.max_frame_delay = delay;
            // Refuse frames above 8192 x 8192 pixels (8K UHD is 7680 x 4320) before allocating.
            s.frame_size_limit = MAX_AV1_PIXELS as u32;
            #[cfg(unix)]
            if let Some(p) = &pool {
                use rav1d::src::send_sync_non_null::SendSyncNonNull;
                // The pool outlives the context: Av1Core drops the context first.
                let cookie = SendSyncNonNull::<std::ffi::c_void>::new_unchecked(NonNull::from(&**p).cast());
                s.allocator.cookie = Some(cookie);
                s.allocator.alloc_picture_callback = Some(av1_pool_alloc);
                s.allocator.release_picture_callback = Some(av1_pool_release);
            }
            let mut c = None;
            let r = dav1d_open(NonNull::new(&mut c), NonNull::new(&mut s));
            if r.0 != 0 || c.is_none() {
                bail!("AV1 decoder: cannot open ({})", r.0);
            }
            Ok(Av1Core {
                lib: Av1Lib::Rav1d(c),
                #[cfg(unix)]
                pool,
                conv: Conv::default(),
                discard: Default::default(),
                seq: vec![],
            })
        }
    }

    /// The next picture the library has ready.
    fn get(&mut self) -> Option<Av1Out> {
        match &mut self.lib {
            Av1Lib::Rav1d(c) => {
                use rav1d::include::dav1d::picture::Dav1dPicture;
                use rav1d::src::lib::*;
                use std::ptr::NonNull;
                let mut pic: Dav1dPicture = Default::default();
                // SAFETY: `pic` is written by dav1d_get_picture.
                if unsafe { dav1d_get_picture(*c, NonNull::new(&mut pic)) }.0 != 0 {
                    return None;
                }
                let d = |k: usize| pic.data[k].map(|p| p.as_ptr() as *const u8).unwrap_or(std::ptr::null());
                Some(Av1Out {
                    data: [d(0), d(1), d(2)],
                    stride: pic.stride,
                    w: pic.p.w.max(0) as usize,
                    h: pic.p.h.max(0) as usize,
                    bpc: pic.p.bpc as u32,
                    layout: pic.p.layout,
                    tag: pic.m.timestamp as u64,
                    alloc_priv: pic.allocator_data.map(|a| a.as_ptr().as_ptr() as *const std::ffi::c_void).unwrap_or(std::ptr::null()),
                    held: Av1Held::Rav1d(pic),
                })
            }
            #[cfg(retina_dav1d)]
            Av1Lib::Dav1d(d) => {
                // SAFETY: `p` is plain data `rtd_get` fills.
                let mut p: dav1d_ffi::RtdPic = unsafe { std::mem::zeroed() };
                // SAFETY: a live decoder.
                if unsafe { dav1d_ffi::rtd_get(*d, &mut p) } != 0 {
                    return None;
                }
                Some(Av1Out {
                    data: p.data,
                    stride: p.stride,
                    w: p.w.max(0) as usize,
                    h: p.h.max(0) as usize,
                    bpc: p.bpc.max(0) as u32,
                    layout: p.layout.max(0) as u32,
                    tag: p.tag as u64,
                    alloc_priv: p.alloc_priv,
                    held: Av1Held::Dav1d(p.handle),
                })
            }
        }
    }

    /// Take up to `limit` pictures (returns false when none was ready); a picture in a slot of
    /// the shared pool goes to `zc` first: when `zc` takes it (it told the parent), the picture
    /// is lent until the parent gives it back.
    ///
    /// While decoding, `limit` is 1: the library's second `get_picture` without a
    /// `send_data` in between drains (with frame threads it waits for the oldest frame in
    /// flight to finish), so asking again after every picture kept about one frame in flight
    /// instead of the library's frame delay (4K 10-bit, 8 threads: its workers switched 86 k
    /// times against FFmpeg's 51 k for the same CPU, and the run took 1.35x the wall).
    fn pull_zc(&mut self, limit: usize, out: &mut dyn FnMut(Picture<'_>), zc: &mut dyn FnMut(&Av1ZcPic) -> bool) -> bool {
        #[cfg(not(unix))]
        let _ = &zc;
        let mut any = false;
        let mut taken = 0usize;
        while taken < limit {
            let Some(pic) = self.get() else { break };
            taken += 1;
            any = true;
            if self.discard.remove(&pic.tag) {
                pic.held.unref();
                continue;
            }
            let (w, h, bpc) = (pic.w, pic.h, pic.bpc);
            let ss = match pic.layout {
                1 => (true, true),
                2 => (true, false),
                _ => (false, false),
            };
            let (cw, ch) = (if ss.0 { w.div_ceil(2) } else { w }, if ss.1 { h.div_ceil(2) } else { h });
            // Negative (bottom-up) strides are allowed by the libraries; this reader walks
            // planes top-down, so only positive strides that hold a whole row are read.
            let px = if bpc > 8 { 2 } else { 1 };
            let chroma = pic.layout != 0;
            let rows_fit = pic.stride[0] > 0
                && pic.stride[0] as usize >= w * px
                && !pic.data[0].is_null()
                && (!chroma || (pic.stride[1] > 0 && pic.stride[1] as usize >= cw * px && !pic.data[1].is_null() && !pic.data[2].is_null()));
            if !rows_fit || w == 0 || h == 0 {
                pic.held.unref();
                continue;
            }
            let (sy, sc) = (pic.stride[0] as usize, pic.stride[1].max(0) as usize);
            #[cfg(unix)]
            if let Some(pool) = self.pool.as_ref() {
                if let (Some(i), 1) = (Av1Pool::slot_of(pic.alloc_priv), pic.layout) {
                    let base = pool.base(i) as usize;
                    let off = [pic.data[0] as usize - base, pic.data[1] as usize - base, pic.data[2] as usize - base];
                    let z = Av1ZcPic { slot: i, w, h, bpc, off, stride: [sy, sc], tag: pic.tag };
                    // Marked lent before the parent hears of it: the parent may be done with the
                    // picture (and clear the mark) before `zc` returns, and a mark set after that
                    // kept the slot from the decoder for good (every slot within a few frames,
                    // then a zeroed 25 MB heap picture per frame on a 4K 10-bit decode).
                    pool.mark(i);
                    if zc(&z) {
                        pool.lend(i, pic.held);
                        continue;
                    }
                    pool.unmark(i);
                }
            }
            // SAFETY (for the slices below): the libraries allocate each plane as `stride *
            // rows` bytes; the strides were checked to be positive and to hold `pw` pixels, and
            // `ph >= 1` because `w > 0 && h > 0`.
            let plane = |i: usize, pw: usize, ph: usize, st: usize| -> Pl {
                let p = pic.data[i];
                if p.is_null() {
                    return Pl::None;
                }
                unsafe {
                    if bpc > 8 {
                        Pl::U16(std::slice::from_raw_parts(p as *const u16, (st / 2) * (ph - 1) + pw), st / 2)
                    } else {
                        Pl::U8(std::slice::from_raw_parts(p, st * (ph - 1) + pw), st)
                    }
                }
            };
            if bpc > 8 && pic.layout == 1 {
                // High bit depth 4:2:0 as it is: the parent scales or converts it (the same
                // samples as the pool's pictures, whichever way a picture travels).
                if let (Pl::U16(y, ys), Pl::U16(u, us), Pl::U16(v, _)) = (plane(0, w, h, sy), plane(1, cw, ch, sc), plane(2, cw, ch, sc)) {
                    let hi = super::frame::Hi { y, u, v, sy: ys, suv: us, depth: bpc };
                    out(Picture { w, h, y: &[], u: &[], v: &[], sy: 0, suv: 0, tag: pic.tag, hi: Some(hi) });
                }
            } else {
                let planes =
                    if pic.layout == 0 { [plane(0, w, h, sy), Pl::None, Pl::None] } else { [plane(0, w, h, sy), plane(1, cw, ch, sc), plane(2, cw, ch, sc)] };
                self.conv.emit(w, h, bpc, ss, planes, pic.tag, out);
            }
            pic.held.unref();
        }
        any
    }
}

impl Av1Core {
    /// `Decoder::decode` with the zero-copy route of `pull_zc`.
    fn decode_zc(&mut self, sample: &[u8], tag: u64, first: bool, out: &mut dyn FnMut(Picture<'_>), zc: &mut dyn FnMut(&Av1ZcPic) -> bool) -> Result<()> {
        if sample.is_empty() {
            return Ok(());
        }
        let with_seq;
        let sample = if first && !self.seq.is_empty() && !av1_obus(sample).iter().any(|o| o.0 == 1) {
            // After the temporal delimiter, which must come first.
            let obus = av1_obus(sample);
            let at = obus.first().filter(|o| o.0 == 2).map(|o| o.3).unwrap_or(0);
            with_seq = [&sample[..at], &self.seq, &sample[at..]].concat();
            &with_seq[..]
        } else {
            sample
        };
        #[cfg(retina_dav1d)]
        if let Av1Lib::Dav1d(d) = self.lib {
            // SAFETY: a live decoder; `rtd_data` copies the sample.
            unsafe {
                if dav1d_ffi::rtd_data(d, sample.as_ptr(), sample.len(), tag as i64) != 0 {
                    bail!("AV1 decoder: out of memory");
                }
                let again = dav1d_ffi::rtd_eagain();
                let mut stuck = 0;
                loop {
                    let r = dav1d_ffi::rtd_send(d);
                    if r != 0 && r != again {
                        // A damaged temporal unit: drop it and carry on.
                        dav1d_ffi::rtd_drop_pending(d);
                        break;
                    }
                    // One picture per send: the library holds one finished picture at a time,
                    // and refuses more data (EAGAIN) until it is taken.
                    let got = self.pull_zc(1, out, zc);
                    if dav1d_ffi::rtd_pending(d) == 0 {
                        break;
                    }
                    // EAGAIN with no picture: the library was still parsing the previous unit,
                    // which `get_picture` may have just finished (no picture yet with frame
                    // threads); the next send then goes in. Twice in a row, nothing moves:
                    // give up on this unit.
                    stuck = if r == again && !got { stuck + 1 } else { 0 };
                    if stuck >= 2 {
                        dav1d_ffi::rtd_drop_pending(d);
                        break;
                    }
                }
            }
            return Ok(());
        }
        #[cfg(retina_dav1d)]
        let Av1Lib::Rav1d(c) = self.lib
        else {
            unreachable!()
        };
        #[cfg(not(retina_dav1d))]
        let Av1Lib::Rav1d(c) = self.lib;
        use rav1d::include::dav1d::data::Dav1dData;
        use rav1d::src::lib::*;
        use std::ptr::NonNull;
        // SAFETY: the data buffer is allocated by dav1d_data_create with the sample's length,
        // filled, and handed to the decoder, which owns it from then on.
        unsafe {
            let mut data: Dav1dData = Default::default();
            let buf = dav1d_data_create(NonNull::new(&mut data), sample.len());
            if buf.is_null() {
                bail!("AV1 decoder: out of memory");
            }
            std::ptr::copy_nonoverlapping(sample.as_ptr(), buf, sample.len());
            data.m.timestamp = tag as i64;
            let mut stuck = 0;
            loop {
                let r = dav1d_send_data(c, NonNull::new(&mut data)).0;
                if r != 0 && r != EAGAIN {
                    // A damaged temporal unit: drop it and carry on.
                    dav1d_data_unref(NonNull::new(&mut data));
                    break;
                }
                // One picture per send, as with dav1d above.
                let got = self.pull_zc(1, out, zc);
                if data.sz == 0 {
                    break;
                }
                stuck = if r == EAGAIN && !got { stuck + 1 } else { 0 };
                if stuck >= 2 {
                    // Nothing came out and nothing went in twice: give up on this unit.
                    dav1d_data_unref(NonNull::new(&mut data));
                    break;
                }
            }
        }
        Ok(())
    }
    /// `Decoder::flush` with the zero-copy route of `pull_zc`.
    fn flush_zc(&mut self, out: &mut dyn FnMut(Picture<'_>), zc: &mut dyn FnMut(&Av1ZcPic) -> bool) -> Result<()> {
        // Draining: keep asking until the decoder has nothing left.
        for _ in 0..64 {
            if !self.pull_zc(usize::MAX, out, zc) {
                break;
            }
        }
        Ok(())
    }
}

impl Drop for Av1Core {
    fn drop(&mut self) {
        // Pictures still lent to the parent: released before the decoder goes.
        #[cfg(unix)]
        if let Some(p) = &self.pool {
            p.reclaim(true);
        }
        match &mut self.lib {
            // SAFETY: the context came from dav1d_open and is closed once.
            Av1Lib::Rav1d(c) => unsafe { rav1d::src::lib::dav1d_close(std::ptr::NonNull::new(c)) },
            #[cfg(retina_dav1d)]
            // SAFETY: as above, for dav1d.
            Av1Lib::Dav1d(d) => unsafe { dav1d_ffi::rtd_close(*d) },
        }
    }
}

/// Threads for the next AV1 worker (passed to it in `RETINA_AV1_THREADS`).
static AV1_THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

/// Set by `main()` so [`Av1Dec`] knows `std::env::current_exe()` handles `--internal-av1-worker`.
static AV1_WORKER_SELF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Optional explicit path to the `retina` executable for library callers that decode AV1.
static AV1_WORKER_EXE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Mark the running executable as able to serve `--internal-av1-worker` subprocesses.
pub fn set_av1_worker_self() {
    AV1_WORKER_SELF.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Configure the `retina` executable path used to isolate rav1d AV1 decoding when `retina` is
/// used as a library from another binary.
pub fn set_av1_worker_exe(path: std::path::PathBuf) {
    let _ = AV1_WORKER_EXE.set(path);
}

/// Find the `retina` executable to isolate rav1d in, when available (always in the CLI binary,
/// via [`set_av1_worker_exe`], next to the host executable, or in `cargo test` runs next to the
/// target output directory).
fn av1_worker_exe() -> Option<std::path::PathBuf> {
    if AV1_WORKER_SELF.load(std::sync::atomic::Ordering::Relaxed) {
        return std::env::current_exe().ok();
    }
    if let Some(p) = AV1_WORKER_EXE.get() {
        return p.is_file().then(|| p.clone());
    }
    let me = std::env::current_exe().ok()?;
    let dir = me.parent()?;
    let name = format!("retina{}", std::env::consts::EXE_SUFFIX);
    let sibling = dir.join(&name);
    if sibling.is_file() {
        return Some(sibling);
    }
    if matches!(dir.file_name().and_then(|n| n.to_str()), Some("deps" | "out")) {
        for anc in dir.ancestors().skip(1).take(5) {
            let bin = anc.join(&name);
            if bin.is_file() {
                return Some(bin);
            }
        }
    }
    None
}

/// Pictures travel from the AV1 worker through a shared-memory ring on Unix: a 4K picture is
/// 12 MB, and sending every one through the pipe cost a quarter of the decode time. Layout: a
/// 64-byte header whose first u64 counts the pictures the parent has consumed, then
/// [`AV1_SHM_SLOTS`] slots of `slot` bytes. The worker writes picture k into slot k % N only
/// while fewer than N pictures are unconsumed; the pipe carries the slot number.
#[cfg(unix)]
fn av1_shm_slots() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("RETINA_AV1_SLOTS").ok().and_then(|v| v.parse().ok()).filter(|&n: &usize| n >= 2).unwrap_or(8))
}

#[cfg(unix)]
struct Av1Shm {
    ptr: *mut u8,
    len: usize,
    slot: usize,
}

// SAFETY: the mapping is shared memory; the protocol (consumed counter, pipe messages) orders
// every access to a slot between the two processes, and within a process one thread uses it.
#[cfg(unix)]
unsafe impl Send for Av1Shm {}
#[cfg(unix)]
unsafe impl Sync for Av1Shm {}

#[cfg(unix)]
impl Av1Shm {
    /// Map `len` bytes of an open file, shared.
    fn map(file: &std::fs::File, len: usize, slot: usize) -> Option<Av1Shm> {
        use std::os::fd::AsRawFd;
        // SAFETY: a fresh shared mapping of a file this process opened, `len` bytes long.
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        (ptr != libc::MAP_FAILED).then_some(Av1Shm { ptr: ptr as *mut u8, len, slot })
    }
    fn consumed(&self) -> &std::sync::atomic::AtomicU64 {
        // SAFETY: the header's first 8 bytes, 64-byte aligned (page-aligned mapping).
        unsafe { &*(self.ptr as *const std::sync::atomic::AtomicU64) }
    }
    fn slot_ptr(&self, i: usize) -> *mut u8 {
        // SAFETY: i < av1_shm_slots(), so the slot lies inside the mapping.
        unsafe { self.ptr.add(64 + (i % av1_shm_slots()) * self.slot) }
    }
}

#[cfg(unix)]
impl Drop for Av1Shm {
    fn drop(&mut self) {
        // SAFETY: unmapped once, here.
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.len);
        }
    }
}

/// The worker side of the ring: created at the first picture.
#[cfg(unix)]
struct Av1ShmWriter {
    shm: Av1Shm,
    sent: u64,
}

#[cfg(unix)]
impl Av1ShmWriter {
    /// A ring for pictures of up to `bytes`; announces itself on `w` (message 4).
    fn create(bytes: usize, w: &mut impl std::io::Write) -> Option<Av1ShmWriter> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = if std::path::Path::new("/dev/shm").is_dir() { std::path::PathBuf::from("/dev/shm") } else { std::env::temp_dir() };
        let path = dir.join(format!("retina-av1-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let slot = bytes.next_multiple_of(4096);
        let len = 64 + av1_shm_slots() * slot;
        // A file system without room for the whole ring: the pipe instead (a write past a
        // full tmpfs is SIGBUS).
        if !fs_has_room(&dir, len) {
            return None;
        }
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).ok()?;
        let mapped = file.set_len(len as u64).ok().and_then(|_| Av1Shm::map(&file, len, slot));
        let Some(shm) = mapped else {
            let _ = std::fs::remove_file(&path);
            return None;
        };
        let p = path.as_os_str().as_encoded_bytes();
        let ok = (|| -> std::io::Result<()> {
            w.write_all(&[4])?;
            w.write_all(&(p.len() as u32).to_le_bytes())?;
            w.write_all(p)?;
            w.write_all(&(slot as u64).to_le_bytes())?;
            w.flush()
        })();
        if ok.is_err() {
            let _ = std::fs::remove_file(&path);
            return None;
        }
        Some(Av1ShmWriter { shm, sent: 0 })
    }

    /// Write a picture into the next slot and announce it (message 5). False when it does not
    /// fit (the caller sends it through the pipe).
    fn send(&mut self, p: &Picture<'_>, w: &mut impl std::io::Write) -> std::io::Result<bool> {
        let (planes, sy, suv, depth) = pic_bytes(p);
        let need = planes[0].len() + planes[1].len() + planes[2].len();
        if need > self.shm.slot {
            return Ok(false);
        }
        // Wait for a free slot; a parent that went away ends the worker.
        let mut waited = 0u32;
        while self.sent - self.shm.consumed().load(std::sync::atomic::Ordering::Acquire) >= av1_shm_slots() as u64 {
            std::thread::sleep(std::time::Duration::from_micros(100));
            waited += 1;
            // SAFETY: getppid has no preconditions.
            if waited.is_multiple_of(1000) && unsafe { libc::getppid() } == 1 {
                std::process::exit(1);
            }
        }
        let slot = (self.sent % av1_shm_slots() as u64) as usize;
        let dst = self.shm.slot_ptr(slot);
        // SAFETY: `need <= slot` bytes are written inside this slot, which the parent no longer
        // reads (fewer than N pictures are unconsumed).
        let dst = unsafe { std::slice::from_raw_parts_mut(dst, need) };
        let (dy, rest) = dst.split_at_mut(planes[0].len());
        let (du, dv) = rest.split_at_mut(planes[1].len());
        // In 1 MiB pieces on rayon's threads (one core copies a 4K picture in ~1.5 ms).
        use rayon::prelude::*;
        for (d, s) in [(dy, planes[0]), (du, planes[1]), (dv, planes[2])] {
            d.par_chunks_mut(1 << 20).zip(s.par_chunks(1 << 20)).for_each(|(d, s)| d.copy_from_slice(s));
        }
        self.sent += 1;
        w.write_all(&[5])?;
        w.write_all(&(slot as u32).to_le_bytes())?;
        for v in [p.w, p.h, sy, suv, planes[0].len(), planes[1].len(), planes[2].len(), depth as usize] {
            w.write_all(&(v as u32).to_le_bytes())?;
        }
        w.write_all(&p.tag.to_le_bytes())?;
        w.flush()?;
        Ok(true)
    }
}

/// A picture's planes as bytes, their strides in samples and the bit depth (8, or that of its
/// 16-bit planes, sent as little-endian bytes).
fn pic_bytes<'a>(p: &Picture<'a>) -> ([&'a [u8]; 3], usize, usize, u32) {
    match p.hi {
        // SAFETY: a u16 slice viewed as its bytes (the targets are little endian).
        Some(h) => unsafe {
            let b = |s: &'a [u16]| std::slice::from_raw_parts(s.as_ptr() as *const u8, s.len() * 2);
            ([b(h.y), b(h.u), b(h.v)], h.sy, h.suv, h.depth)
        },
        None => ([p.y, p.u, p.v], p.sy, p.suv, 8),
    }
}

/// A picture from byte planes (strides in samples; `depth` above 8: little-endian 16-bit
/// samples) to `f`; nothing when the planes do not hold the picture.
#[allow(clippy::too_many_arguments)]
fn bytes_picture(w: usize, h: usize, sy: usize, suv: usize, depth: u32, tag: u64, planes: [&[u8]; 3], f: &mut dyn FnMut(Picture<'_>)) {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    if w == 0 || h == 0 || sy < w || suv < cw {
        return;
    }
    let need = [sy * (h - 1) + w, suv * (ch - 1) + cw, suv * (ch - 1) + cw];
    if depth <= 8 {
        if planes.iter().zip(need).all(|(p, n)| p.len() >= n) {
            f(Picture { w, h, y: planes[0], u: planes[1], v: planes[2], sy, suv, tag, hi: None });
        }
        return;
    }
    let mut keep: [Vec<u16>; 3] = Default::default();
    let [k0, k1, k2] = &mut keep;
    let (y, u, v) = (le16(planes[0], k0), le16(planes[1], k1), le16(planes[2], k2));
    if [y.len(), u.len(), v.len()].iter().zip(need).all(|(&l, n)| l >= n) {
        let hi = super::frame::Hi { y, u, v, sy, suv, depth };
        f(Picture { w, h, y: &[], u: &[], v: &[], sy: 0, suv: 0, tag, hi: Some(hi) });
    }
}

/// 16-bit samples from little-endian bytes: borrowed when aligned, else copied into `keep`.
fn le16<'a>(b: &'a [u8], keep: &'a mut Vec<u16>) -> &'a [u16] {
    // SAFETY: any bit pattern is a valid u16; `align_to` only yields the aligned middle.
    let (pre, mid, post) = unsafe { b.align_to::<u16>() };
    if pre.is_empty() && post.is_empty() {
        return mid;
    }
    *keep = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    keep
}

/// A picture in a slot of [`Av1Pool`]: plane offsets from the slot start and strides in
/// bytes (4:2:0, `bpc` bits per sample, two bytes each above 8).
#[cfg_attr(not(unix), allow(dead_code))]
struct Av1ZcPic {
    slot: usize,
    w: usize,
    h: usize,
    bpc: u32,
    off: [usize; 3],
    stride: [usize; 2],
    tag: u64,
}

/// rav1d's pictures in memory shared with the parent (Unix): the worker's picture allocator
/// hands out fixed slots of a shared file, so a picture reaches the parent without a copy
/// and at its own bit depth. Layout: a header of one `u32` flag per slot (1 while the parent
/// holds the picture), then `n` slots of `slot` bytes. A picture sent to the parent stays
/// referenced in the worker until the parent clears its flag. A picture that does not fit a
/// slot (another size or chroma layout) or finds every slot taken comes from the heap and
/// travels the older way (8 bits, through the ring), so the allocator never waits.
#[cfg(unix)]
struct Av1Pool {
    map: Av1Shm,
    hdr: usize,
    slot: usize,
    free: std::sync::Mutex<Vec<usize>>,
    lent: std::sync::Mutex<Vec<Option<Av1Held>>>,
}

// SAFETY: the mapping is shared memory accessed through atomics (flags) and disjoint slots;
// the pictures in `lent` are only touched under its lock.
#[cfg(unix)]
unsafe impl Send for Av1Pool {}
#[cfg(unix)]
unsafe impl Sync for Av1Pool {}

#[cfg_attr(not(unix), allow(dead_code))]
/// The bytes rav1d's default allocator lays a picture out in (`w` x `h`, `bpc` bits, chroma
/// `layout`): the plane strides and sizes, with its 128-pixel alignment and stride padding.
fn av1_pic_layout(w: usize, h: usize, bpc: u32, layout: u32) -> ([usize; 2], [usize; 2]) {
    use rav1d::include::dav1d::headers::{DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I444};
    let hbd = (bpc > 8) as usize;
    let (aw, ah) = ((w + 127) & !127, (h + 127) & !127);
    let chroma = layout != DAV1D_PIXEL_LAYOUT_I400;
    let mut ys = aw << hbd;
    let mut uvs = if chroma { ys >> (layout != DAV1D_PIXEL_LAYOUT_I444) as usize } else { 0 };
    if ys & 1023 == 0 {
        ys += 64;
    }
    if chroma && uvs & 1023 == 0 {
        uvs += 64;
    }
    let ss_ver = (layout == DAV1D_PIXEL_LAYOUT_I420) as usize;
    ([ys, uvs], [ys * ah, uvs * (ah >> ss_ver)])
}

// Elsewhere (Windows) there is no shared pool: these only fill the signatures.
#[cfg(not(unix))]
#[allow(dead_code)]
struct Av1Pool;
#[cfg(not(unix))]
#[allow(dead_code)]
struct Av1PoolMap;

/// Memory to share with a worker process, `len` bytes of zeros: an anonymous memory file on
/// Linux (bounded by RAM, not by the size of /dev/shm, which is 64 MB in a default Docker
/// container), else a file in /dev/shm or the temporary directory, removed at once (the open
/// descriptor keeps it), and only when its file system has room for all of it (writing past
/// a full tmpfs would kill the process with SIGBUS instead of failing).
#[cfg(unix)]
fn av1_shared_file(len: usize) -> Option<std::fs::File> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::FromRawFd;
        // SAFETY: a fresh descriptor this process owns, handed to the File.
        let fd = unsafe { libc::memfd_create(c"retina-av1".as_ptr(), libc::MFD_CLOEXEC) };
        if fd >= 0 {
            // SAFETY: as above.
            let f = unsafe { std::fs::File::from_raw_fd(fd) };
            return f.set_len(len as u64).ok().map(|_| f);
        }
    }
    static K: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = if std::path::Path::new("/dev/shm").is_dir() { std::path::PathBuf::from("/dev/shm") } else { std::env::temp_dir() };
    if !fs_has_room(&dir, len) {
        return None;
    }
    let path = dir.join(format!("retina-av1p-{}-{}", std::process::id(), K.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let f = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    f.set_len(len as u64).ok().map(|_| f)
}

/// Does the file system of `dir` have `len` bytes free?
#[cfg(unix)]
fn fs_has_room(dir: &std::path::Path, len: usize) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    // SAFETY: statvfs writes the zeroed struct it is given; `c` is a valid C string.
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        libc::statvfs(c.as_ptr(), &mut st) == 0 && (st.f_bavail as u64).saturating_mul(st.f_frsize as u64) >= len as u64
    }
}

/// The shared picture pool for a worker decoding the sequence `seq` with `threads` threads
/// (4:2:0 only): its memory and the parent's mapping. Slots for rav1d's 8 references, its
/// frames in flight and the pictures the parent maps meanwhile. None when disabled
/// (`RETINA_AV1_NO_SHM`, `RETINA_AV1_NO_POOL`) or not possible.
#[cfg(unix)]
fn av1_pool_for(seq: &[u8], threads: usize) -> Option<(std::fs::File, Av1PoolMap)> {
    if std::env::var_os("RETINA_AV1_NO_SHM").is_some() || std::env::var_os("RETINA_AV1_NO_POOL").is_some() {
        return None;
    }
    let q = av1_sequence(seq).filter(|q| q.chroma == 1)?;
    let n = 16 + threads.clamp(1, 16);
    let (slot, hdr) = Av1Pool::layout(q.width as usize, q.height as usize, q.bit_depth, n)?;
    let len = hdr + n * slot;
    let file = av1_shared_file(len)?;
    let map = Av1Shm::map(&file, len, slot)?;
    Some((file, Av1PoolMap { map, n, hdr, slot }))
}

/// The parent's mapping of the worker's [`Av1Pool`].
#[cfg(unix)]
struct Av1PoolMap {
    map: Av1Shm,
    n: usize,
    hdr: usize,
    slot: usize,
}

#[cfg(unix)]
impl Av1PoolMap {
    fn base(&self, i: usize) -> *const u8 {
        // SAFETY: i < n (checked by the reader), so the slot lies inside the mapping.
        unsafe { self.map.ptr.add(self.hdr + i * self.slot) }
    }
    /// The parent is done with slot `i`'s picture.
    fn release(&self, i: usize) {
        if i < self.n {
            // SAFETY: the header holds n u32 flags at the page-aligned start.
            unsafe { &*(self.map.ptr.add(4 * i) as *const std::sync::atomic::AtomicU32) }.store(0, std::sync::atomic::Ordering::Release);
        }
    }
}

/// What `Dav1dPicture::allocator_data` points to: a slot (`slot + 1`) or a heap block.
#[cfg(unix)]
struct Av1PoolBuf {
    slot: usize,
    heap: usize,
    cap: usize,
}

#[cfg(unix)]
impl Av1Pool {
    /// The pool for 4:2:0 pictures up to `w` x `h` at `bpc` bits with `n` slots: slot and
    /// header bytes. None for sizes rav1d refuses.
    fn layout(w: usize, h: usize, bpc: u32, n: usize) -> Option<(usize, usize)> {
        use rav1d::include::dav1d::headers::DAV1D_PIXEL_LAYOUT_I420;
        if w == 0 || h == 0 || (w as u64) * (h as u64) > MAX_AV1_PIXELS || n == 0 || n > 64 {
            return None;
        }
        let (_, sz) = av1_pic_layout(w, h, bpc, DAV1D_PIXEL_LAYOUT_I420);
        Some(((sz[0] + 2 * sz[1] + 64).next_multiple_of(4096), (4 * n).next_multiple_of(4096)))
    }

    /// The worker's side of the pool the parent made (`fd`, inherited).
    fn from_fd(fd: i32, slot: usize, n: usize, hdr: usize) -> Option<std::sync::Arc<Av1Pool>> {
        use std::os::fd::FromRawFd;
        if fd < 3 || n == 0 || n > 64 || slot == 0 || !slot.is_multiple_of(4096) || hdr < 4 * n {
            return None;
        }
        // SAFETY: the parent passed this descriptor to this process for the pool only.
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        let len = hdr.checked_add(n.checked_mul(slot)?)?;
        if file.metadata().ok()?.len() as usize != len {
            return None;
        }
        let map = Av1Shm::map(&file, len, slot)?;
        Some(std::sync::Arc::new(Av1Pool {
            map,
            hdr,
            slot,
            free: std::sync::Mutex::new((0..n).rev().collect()),
            lent: std::sync::Mutex::new((0..n).map(|_| None).collect()),
        }))
    }

    fn flag(&self, i: usize) -> &std::sync::atomic::AtomicU32 {
        // SAFETY: i < n; the header holds n u32 flags at the page-aligned start.
        unsafe { &*(self.map.ptr.add(4 * i) as *const std::sync::atomic::AtomicU32) }
    }

    fn base(&self, i: usize) -> *mut u8 {
        // SAFETY: i < n, so the slot lies inside the mapping.
        unsafe { self.map.ptr.add(self.hdr + i * self.slot) }
    }

    /// Pictures the parent is done with (all of them with `all`) go back to rav1d.
    fn reclaim(&self, all: bool) {
        let mut back = vec![];
        if let Ok(mut lent) = self.lent.lock() {
            for (i, l) in lent.iter_mut().enumerate() {
                if l.is_some() && (all || self.flag(i).load(std::sync::atomic::Ordering::Acquire) == 0) {
                    back.push(l.take().unwrap());
                }
            }
        }
        for p in back {
            p.unref();
        }
    }

    /// Slot `i` is about to be lent to the parent (set before telling it).
    fn mark(&self, i: usize) {
        self.flag(i).store(1, std::sync::atomic::Ordering::Release);
    }

    /// The parent was not told about slot `i` after all.
    fn unmark(&self, i: usize) {
        self.flag(i).store(0, std::sync::atomic::Ordering::Release);
    }

    /// Keep picture `p` (in slot `i`, [`Av1Pool::mark`]ed) until the parent gives it back.
    fn lend(&self, i: usize, p: Av1Held) {
        if let Ok(mut lent) = self.lent.lock() {
            if let Some(old) = lent[i].replace(p) {
                // Cannot happen (a slot holds one picture); release it rather than leak it.
                old.unref();
            }
        }
    }

    fn take(&self) -> Option<usize> {
        if let Some(i) = self.free.lock().ok().and_then(|mut f| f.pop()) {
            return Some(i);
        }
        self.reclaim(false);
        self.free.lock().ok().and_then(|mut f| f.pop())
    }

    /// The slot of a picture this pool allocated (`priv_`: its `Av1PoolBuf`).
    fn slot_of(priv_: *const std::ffi::c_void) -> Option<usize> {
        if priv_.is_null() {
            return None;
        }
        // SAFETY: the allocator stored a boxed `Av1PoolBuf` there.
        let b = unsafe { &*(priv_ as *const Av1PoolBuf) };
        b.slot.checked_sub(1)
    }

    /// A picture of `w` x `h` at `bpc` bits, chroma `layout`, laid out as rav1d/dav1d's own
    /// allocator would: in a slot when it fits, else on the heap (never waits). The planes,
    /// the strides and the record to release it with.
    fn alloc(&self, w: usize, h: usize, bpc: u32, layout: u32) -> Option<([*mut u8; 3], [usize; 2], Box<Av1PoolBuf>)> {
        use rav1d::include::dav1d::headers::{DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420};
        let (stride, sz) = av1_pic_layout(w, h, bpc, layout);
        let cap = sz[0] + 2 * sz[1] + 64;
        let slot = if layout == DAV1D_PIXEL_LAYOUT_I420 && cap <= self.slot { self.take() } else { None };
        let (base, buf) = match slot {
            Some(i) => (self.base(i), Av1PoolBuf { slot: i + 1, heap: 0, cap }),
            None => {
                let l = std::alloc::Layout::from_size_align(cap, 64).ok()?;
                // SAFETY: a non-zero layout; zeroed, as the decoders want initialised memory.
                let m = unsafe { std::alloc::alloc_zeroed(l) };
                if m.is_null() {
                    return None;
                }
                (m, Av1PoolBuf { slot: 0, heap: m as usize, cap })
            }
        };
        let chroma = layout != DAV1D_PIXEL_LAYOUT_I400;
        // SAFETY: the offsets lie inside the `cap` bytes at `base`.
        let data =
            unsafe { [base, if chroma { base.add(sz[0]) } else { std::ptr::null_mut() }, if chroma { base.add(sz[0] + sz[1]) } else { std::ptr::null_mut() }] };
        Some((data, stride, Box::new(buf)))
    }

    /// Give back what `alloc` handed out.
    fn release(&self, buf: Av1PoolBuf) {
        if buf.slot > 0 {
            if let Ok(mut f) = self.free.lock() {
                f.push(buf.slot - 1);
            }
        } else if let Ok(l) = std::alloc::Layout::from_size_align(buf.cap, 64) {
            // SAFETY: allocated in `alloc` with this layout.
            unsafe { std::alloc::dealloc(buf.heap as *mut u8, l) };
        }
    }
}

/// A decoded picture held from one of the AV1 decoders until `unref`.
enum Av1Held {
    Rav1d(rav1d::include::dav1d::picture::Dav1dPicture),
    #[cfg(retina_dav1d)]
    Dav1d(*mut std::ffi::c_void),
}

impl Av1Held {
    fn unref(self) {
        match self {
            Av1Held::Rav1d(mut p) => {
                // SAFETY: a picture rav1d gave out and nobody reads any more.
                unsafe { rav1d::src::lib::dav1d_picture_unref(std::ptr::NonNull::new(&mut p)) };
            }
            #[cfg(retina_dav1d)]
            // SAFETY: a handle `rtd_get` gave out, released once.
            Av1Held::Dav1d(h) => unsafe { dav1d_ffi::rtd_unref(h) },
        }
    }
}

/// Retina's C interface to dav1d (`third_party/rt_dav1d.c`).
#[cfg(retina_dav1d)]
mod dav1d_ffi {
    use std::ffi::c_void;
    #[repr(C)]
    pub struct RtdPic {
        pub data: [*const u8; 3],
        pub stride: [isize; 2],
        pub w: i32,
        pub h: i32,
        pub bpc: i32,
        pub layout: i32,
        pub tag: i64,
        pub alloc_priv: *mut c_void,
        pub handle: *mut c_void,
    }
    pub type AllocCb = unsafe extern "C" fn(*mut c_void, i32, i32, i32, i32, *mut *mut u8, *mut isize, *mut *mut c_void) -> i32;
    pub type ReleaseCb = unsafe extern "C" fn(*mut c_void, *mut c_void);
    extern "C" {
        pub fn rtd_eagain() -> i32;
        pub fn rtd_open(
            threads: i32,
            max_frame_delay: i32,
            frame_size_limit: u32,
            cookie: *mut c_void,
            alloc: Option<AllocCb>,
            release: Option<ReleaseCb>,
        ) -> *mut c_void;
        pub fn rtd_data(d: *mut c_void, buf: *const u8, len: usize, tag: i64) -> i32;
        pub fn rtd_send(d: *mut c_void) -> i32;
        pub fn rtd_pending(d: *const c_void) -> usize;
        pub fn rtd_drop_pending(d: *mut c_void);
        pub fn rtd_get(d: *mut c_void, out: *mut RtdPic) -> i32;
        pub fn rtd_unref(handle: *mut c_void);
        pub fn rtd_close(d: *mut c_void);
    }
}

/// dav1d's picture allocator over [`Av1Pool`].
///
/// # Safety
///
/// `cookie` is the `Av1Pool`; `data` and `stride` point to 3 and 2 elements.
#[cfg(all(unix, retina_dav1d))]
unsafe extern "C" fn dav1d_pool_alloc(
    cookie: *mut std::ffi::c_void,
    w: i32,
    h: i32,
    bpc: i32,
    layout: i32,
    data: *mut *mut u8,
    stride: *mut isize,
    priv_: *mut *mut std::ffi::c_void,
) -> i32 {
    let pool = &*(cookie as *const Av1Pool);
    match pool.alloc(w.max(0) as usize, h.max(0) as usize, bpc.max(0) as u32, layout.max(0) as u32) {
        Some((d, st, buf)) => {
            for (k, p) in d.into_iter().enumerate() {
                *data.add(k) = p;
            }
            *stride = st[0] as isize;
            *stride.add(1) = st[1] as isize;
            *priv_ = Box::into_raw(buf) as *mut std::ffi::c_void;
            0
        }
        None => -libc::ENOMEM,
    }
}

/// # Safety
///
/// `priv_` came from [`dav1d_pool_alloc`] with the same `cookie`.
#[cfg(all(unix, retina_dav1d))]
unsafe extern "C" fn dav1d_pool_release(cookie: *mut std::ffi::c_void, priv_: *mut std::ffi::c_void) {
    if priv_.is_null() {
        return;
    }
    let pool = &*(cookie as *const Av1Pool);
    pool.release(*Box::from_raw(priv_ as *mut Av1PoolBuf));
}

/// rav1d's picture allocator over [`Av1Pool`].
///
/// # Safety
///
/// `cookie` is the `Av1Pool` given in `Av1Core::with_pool`; `p` a picture whose parameters
/// rav1d has set.
#[cfg(unix)]
unsafe extern "C" fn av1_pool_alloc(
    p: *mut rav1d::include::dav1d::picture::Dav1dPicture,
    cookie: Option<rav1d::src::send_sync_non_null::SendSyncNonNull<std::ffi::c_void>>,
) -> rav1d::Dav1dResult {
    use rav1d::src::send_sync_non_null::SendSyncNonNull;
    use std::ptr::NonNull;
    let (Some(cookie), Some(pic)) = (cookie, p.as_mut()) else {
        return rav1d::Dav1dResult(-libc::EINVAL);
    };
    let pool = &*(cookie.as_ptr().as_ptr() as *const Av1Pool);
    let Some((d, stride, buf)) = pool.alloc(pic.p.w.max(0) as usize, pic.p.h.max(0) as usize, pic.p.bpc as u32, pic.p.layout) else {
        return rav1d::Dav1dResult(-libc::ENOMEM);
    };
    pic.data = d.map(|x| NonNull::new(x as *mut std::ffi::c_void));
    pic.stride = [stride[0] as isize, stride[1] as isize];
    pic.allocator_data = Some(SendSyncNonNull::from_box(buf).cast());
    rav1d::Dav1dResult(0)
}

/// # Safety
///
/// `p` was allocated by [`av1_pool_alloc`] with the same `cookie`.
#[cfg(unix)]
unsafe extern "C" fn av1_pool_release(
    p: *mut rav1d::include::dav1d::picture::Dav1dPicture,
    cookie: Option<rav1d::src::send_sync_non_null::SendSyncNonNull<std::ffi::c_void>>,
) {
    let (Some(cookie), Some(pic)) = (cookie, p.as_mut()) else { return };
    let Some(data) = pic.allocator_data.take() else { return };
    let pool = &*(cookie.as_ptr().as_ptr() as *const Av1Pool);
    pool.release(*data.cast::<Av1PoolBuf>().into_box());
}

/// Set while the AV1 worker is inside a decoder call.
static AV1_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// CPU time of this process, user + system, in microseconds.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // the field types differ between platforms (i32 on macOS)
fn process_cpu_us() -> i64 {
    // SAFETY: getrusage writes the zeroed struct it is given.
    unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        let t = |v: libc::timeval| v.tv_sec as i64 * 1_000_000 + v.tv_usec as i64;
        t(u.ru_utime) + t(u.ru_stime)
    }
}

/// rav1d's frame threads can wait on each other forever on damaged data (found by a mutation
/// fuzzer): every thread blocks and the process uses no CPU. While a decoder call is running,
/// a second with almost no CPU time means that; the worker exits and the parent reports the
/// stream as damaged, as after a panic. A slow but working decoder always burns CPU.
fn av1_stall_watchdog() {
    #[cfg(unix)]
    std::thread::spawn(|| {
        let mut last = process_cpu_us();
        let mut idle = 0;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let now = process_cpu_us();
            let busy = AV1_BUSY.load(std::sync::atomic::Ordering::SeqCst);
            idle = if busy && now - last < 5_000 { idle + 1 } else { 0 };
            last = now;
            if idle >= 4 {
                std::process::exit(102);
            }
        }
    });
}

/// Internal AV1 decode worker entry point (`retina --internal-av1-worker`).
///
/// rav1d exposes only an `extern "C"` API: a Rust panic inside it cannot unwind across that
/// boundary and would abort the host process. Running rav1d in a worker subprocess isolates
/// any panic to the child — its panic hook exits with code 101 before unwinding into C (so no
/// SIGABRT, no core dump, no WER dialog, and no parked thread holding Rust's panic-hook lock).
pub fn run_av1_worker() -> i32 {
    use std::io::{BufReader, BufWriter, Read, Write};
    std::panic::set_hook(Box::new(|_| {
        // Exit immediately before unwinding into rav1d's `extern "C"` frame.
        std::process::exit(101);
    }));
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut r = BufReader::new(stdin.lock());
    let mut w = BufWriter::new(stdout.lock());
    let read_u32 = |r: &mut BufReader<_>| -> std::io::Result<u32> {
        let mut b = [0u8; 4];
        r.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    };
    let read_bytes = |r: &mut BufReader<_>, limit: u32| -> std::io::Result<Vec<u8>> {
        let n = read_u32(r)?;
        if n > limit {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "message too large"));
        }
        let mut v = vec![0u8; n as usize];
        r.read_exact(&mut v)?;
        Ok(v)
    };
    let Ok(seq) = read_bytes(&mut r, 16 << 20) else { return 1 };
    let threads = std::env::var("RETINA_AV1_THREADS").ok().and_then(|t| t.parse().ok()).unwrap_or(1usize).clamp(1, 16);
    // Frame threads need the stall watchdog, which reads the process CPU time (Unix only).
    let threads = if cfg!(unix) { threads } else { 1 };
    if threads > 1 {
        av1_stall_watchdog();
    }
    // rav1d decodes 4:2:0 pictures up to the sequence's size straight into memory shared with
    // the parent: slots for its references and frames in flight, and for the pictures the
    // parent maps meanwhile.
    // The parent made the pool (`av1_pool_for`) and passed its descriptor down.
    #[cfg(unix)]
    let pool = std::env::var("RETINA_AV1_POOL").ok().and_then(|v| {
        let f: Vec<usize> = v.split(',').filter_map(|x| x.parse().ok()).collect();
        match f[..] {
            [fd, slot, n, hdr] => Av1Pool::from_fd(fd as i32, slot, n, hdr),
            _ => None,
        }
    });
    #[cfg(not(unix))]
    let pool = None;
    let mut core = match Av1Core::with_pool(threads, pool) {
        Ok(mut c) => {
            c.seq = seq;
            if w.write_all(&[0]).is_err() || w.flush().is_err() {
                return 1;
            }
            c
        }
        Err(e) => {
            let msg = e.to_string();
            let _ = w.write_all(&[1]);
            let _ = w.write_all(&(msg.len() as u32).to_le_bytes());
            let _ = w.write_all(msg.as_bytes());
            let _ = w.flush();
            return 1;
        }
    };
    // Pictures to the parent: in the shared pool (lent, no copy), else 8 bits through the ring
    // or the pipe. One sender for both routes, used by one decoder call at a time.
    struct Tx<'w, W: Write> {
        w: &'w mut W,
        #[cfg(unix)]
        ring: Option<Av1ShmWriter>,
        #[cfg(unix)]
        no_ring: bool,
        err: bool,
    }
    impl<W: Write> Tx<'_, W> {
        fn picture(&mut self, p: &Picture<'_>) {
            if self.err {
                return;
            }
            // Blocked on a full pipe is not a stall of the decoder.
            let was = AV1_BUSY.swap(false, std::sync::atomic::Ordering::SeqCst);
            let ok = (|| -> std::io::Result<()> {
                #[cfg(unix)]
                {
                    if self.ring.is_none() && !self.no_ring {
                        let (b, _, _, _) = pic_bytes(p);
                        self.ring = Av1ShmWriter::create(b[0].len() + b[1].len() + b[2].len(), &mut *self.w);
                        self.no_ring = self.ring.is_none();
                    }
                    if let Some(r) = self.ring.as_mut() {
                        if r.send(p, &mut *self.w)? {
                            return Ok(());
                        }
                    }
                }
                let w = &mut *self.w;
                let (planes, sy, suv, depth) = pic_bytes(p);
                w.write_all(&[1])?;
                w.write_all(&(p.w as u32).to_le_bytes())?;
                w.write_all(&(p.h as u32).to_le_bytes())?;
                w.write_all(&(sy as u32).to_le_bytes())?;
                w.write_all(&(suv as u32).to_le_bytes())?;
                w.write_all(&depth.to_le_bytes())?;
                w.write_all(&p.tag.to_le_bytes())?;
                for plane in planes {
                    w.write_all(&(plane.len() as u32).to_le_bytes())?;
                    w.write_all(plane)?;
                }
                // Flushed here, so that the wait for the reader happens outside the decoder call.
                w.flush()?;
                Ok(())
            })();
            AV1_BUSY.store(was, std::sync::atomic::Ordering::SeqCst);
            if ok.is_err() {
                self.err = true;
            }
        }
        /// A picture lent in the shared pool (message 7). False if it could not be told.
        fn lent(&mut self, z: &Av1ZcPic) -> bool {
            if self.err {
                return false;
            }
            let was = AV1_BUSY.swap(false, std::sync::atomic::Ordering::SeqCst);
            let ok = (|| -> std::io::Result<()> {
                let w = &mut *self.w;
                w.write_all(&[7])?;
                for v in [z.slot, z.w, z.h, z.bpc as usize] {
                    w.write_all(&(v as u32).to_le_bytes())?;
                }
                for v in [z.off[0], z.off[1], z.off[2], z.stride[0], z.stride[1]] {
                    w.write_all(&(v as u64).to_le_bytes())?;
                }
                w.write_all(&z.tag.to_le_bytes())?;
                w.flush()
            })();
            AV1_BUSY.store(was, std::sync::atomic::Ordering::SeqCst);
            if ok.is_err() {
                self.err = true;
            }
            ok.is_ok()
        }
    }
    let tx = std::cell::RefCell::new(Tx {
        w: &mut w,
        #[cfg(unix)]
        ring: None,
        #[cfg(unix)]
        no_ring: std::env::var_os("RETINA_AV1_NO_SHM").is_some(),
        err: false,
    });
    loop {
        let mut op = [0u8; 1];
        if r.read_exact(&mut op).is_err() || op[0] == 0 {
            // Done: nothing is owed to the parent, which waits for this process to end, and the
            // kernel frees everything. Tearing the decoder down first (joining its threads,
            // freeing its buffers) took 10-15 ms at 4K that the whole run waited for.
            #[cfg(unix)]
            {
                let _ = w.flush();
                // SAFETY: ends the process without running destructors; no state outlives it.
                unsafe { libc::_exit(0) };
            }
            #[cfg(not(unix))]
            return 0;
        }
        // Pictures the parent has given back return to rav1d.
        #[cfg(unix)]
        if let Some(p) = core.pool.as_ref() {
            p.reclaim(false);
        }
        let mut send = |p: Picture<'_>| tx.borrow_mut().picture(&p);
        let mut zc = |z: &Av1ZcPic| tx.borrow_mut().lent(z);
        let res = match op[0] {
            1 => {
                let mut hdr = [0u8; 9];
                if r.read_exact(&mut hdr).is_err() {
                    return 0;
                }
                let tag = u64::from_le_bytes(hdr[..8].try_into().unwrap());
                let first = hdr[8] & 1 != 0;
                if hdr[8] & 2 != 0 && core.discard.len() < 4096 {
                    core.discard.insert(tag);
                }
                let Ok(sample) = read_bytes(&mut r, super::mp4::MAX_SAMPLE_BYTES) else { return 1 };
                AV1_BUSY.store(true, std::sync::atomic::Ordering::SeqCst);
                let r = core.decode_zc(&sample, tag, first, &mut send, &mut zc);
                AV1_BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
                r
            }
            2 => {
                AV1_BUSY.store(true, std::sync::atomic::Ordering::SeqCst);
                let r = core.flush_zc(&mut send, &mut zc);
                AV1_BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
                r
            }
            _ => return 1,
        };
        let mut t = tx.borrow_mut();
        if t.err {
            return 0;
        }
        let w = &mut *t.w;
        let done = match res {
            Ok(()) => w.write_all(&[0]),
            Err(e) => {
                let msg = e.to_string();
                w.write_all(&[2]).and_then(|_| w.write_all(&(msg.len() as u32).to_le_bytes())).and_then(|_| w.write_all(msg.as_bytes()))
            }
        };
        if done.is_err() || w.flush().is_err() {
            return 0;
        }
    }
}

/// Maximum AV1 frame area in pixels (8192 x 8192, matching `rav1d`'s `frame_size_limit`).
const MAX_AV1_PIXELS: u64 = 8192 * 8192;
/// Maximum time to wait for the AV1 worker subprocess handshake.
const AV1_INIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Maximum time to wait for the AV1 worker to decode or flush a single packet.
const AV1_PACKET_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Maximum time `Drop` waits for a healthy worker to exit after `op = 0` before sending SIGKILL.
const AV1_DROP_GRACE: std::time::Duration = std::time::Duration::from_millis(500);
/// Maximum decoded pictures accepted from one worker `decode` or `flush` call.
const AV1_MAX_FRAMES_PER_CALL: usize = 64;
/// Maximum error message bytes accepted from the worker.
const AV1_MAX_ERROR_BYTES: usize = 4096;

enum WorkerMsg {
    InitOk,
    InitErr(String),
    Done,
    /// Strides in samples; `depth` above 8: little-endian 16-bit samples.
    Frame {
        w: usize,
        h: usize,
        sy: usize,
        suv: usize,
        depth: u32,
        tag: u64,
        planes: [Vec<u8>; 3],
    },
    /// A picture lent in the worker's pool: slot, size, bit depth, plane offsets in the slot
    /// and strides in bytes.
    #[cfg(unix)]
    Lent {
        pool: std::sync::Arc<Av1PoolMap>,
        slot: usize,
        w: usize,
        h: usize,
        bpc: u32,
        off: [usize; 3],
        stride: [usize; 2],
        tag: u64,
    },
    /// A picture in the shared ring: its slot and the lengths of its planes, packed in order.
    #[cfg(unix)]
    Slot {
        shm: std::sync::Arc<Av1Shm>,
        slot: usize,
        w: usize,
        h: usize,
        sy: usize,
        suv: usize,
        lens: [usize; 3],
        depth: u32,
        tag: u64,
    },
    Err(String),
    Broken(&'static str),
}

fn av1_reader_loop(
    stdout: std::process::ChildStdout,
    tx: std::sync::mpsc::SyncSender<WorkerMsg>,
    pool: PlanePool,
    #[cfg_attr(not(unix), allow(unused_variables))] ppool: Option<std::sync::Arc<Av1PoolMap>>,
) {
    use std::io::{BufReader, Read};
    let mut r = BufReader::new(stdout);
    let max_plane = super::mp4::MAX_SAMPLE_BYTES as usize;
    let mut st = [0u8; 1];
    if r.read_exact(&mut st).is_err() {
        let _ = tx.send(WorkerMsg::Broken("the AV1 worker exited during startup"));
        return;
    }
    if st[0] != 0 {
        let mut lb = [0u8; 4];
        if r.read_exact(&mut lb).is_err() {
            let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped reporting startup error"));
            return;
        }
        let n = (u32::from_le_bytes(lb) as usize).min(AV1_MAX_ERROR_BYTES);
        let mut msg = vec![0u8; n];
        if r.read_exact(&mut msg).is_err() {
            let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped reporting startup error"));
            return;
        }
        let _ = tx.send(WorkerMsg::InitErr(String::from_utf8_lossy(&msg).into_owned()));
        return;
    }
    if tx.send(WorkerMsg::InitOk).is_err() {
        return;
    }
    #[cfg(unix)]
    let mut shm: Option<std::sync::Arc<Av1Shm>> = None;
    loop {
        let mut tag_b = [0u8; 1];
        if r.read_exact(&mut tag_b).is_err() {
            let _ = tx.send(WorkerMsg::Broken("the AV1 worker exited on damaged data"));
            return;
        }
        match tag_b[0] {
            0 => {
                if tx.send(WorkerMsg::Done).is_err() {
                    return;
                }
            }
            1 => {
                let mut hdr = [0u8; 28];
                if r.read_exact(&mut hdr).is_err() {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped mid-frame"));
                    return;
                }
                let w = u32::from_le_bytes(hdr[0..4].try_into().unwrap()) as usize;
                let h = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
                let sy = u32::from_le_bytes(hdr[8..12].try_into().unwrap()) as usize;
                let suv = u32::from_le_bytes(hdr[12..16].try_into().unwrap()) as usize;
                let depth = u32::from_le_bytes(hdr[16..20].try_into().unwrap());
                let tag = u64::from_le_bytes(hdr[20..28].try_into().unwrap());
                if !(8..=16).contains(&depth) {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker returned an invalid frame"));
                    return;
                }
                if w == 0 || h == 0 || (w as u64).saturating_mul(h as u64) > MAX_AV1_PIXELS {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker returned invalid dimensions"));
                    return;
                }
                let mut planes: [Vec<u8>; 3] = Default::default();
                for plane in &mut planes {
                    let mut lb = [0u8; 4];
                    if r.read_exact(&mut lb).is_err() {
                        let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped mid-plane"));
                        return;
                    }
                    let n = u32::from_le_bytes(lb) as usize;
                    if n > max_plane {
                        let _ = tx.send(WorkerMsg::Broken("the AV1 worker returned an oversized plane"));
                        return;
                    }
                    let mut buf = pool.lock().ok().and_then(|mut p| p.pop()).unwrap_or_default();
                    buf.resize(n, 0);
                    if r.read_exact(&mut buf).is_err() {
                        let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped mid-plane"));
                        return;
                    }
                    *plane = buf;
                }
                if tx.send(WorkerMsg::Frame { w, h, sy, suv, depth, tag, planes }).is_err() {
                    return;
                }
            }
            #[cfg(unix)]
            4 => {
                let mut lb = [0u8; 4];
                if r.read_exact(&mut lb).is_err() {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped mid-message"));
                    return;
                }
                let n = (u32::from_le_bytes(lb) as usize).min(4096);
                let mut path = vec![0u8; n];
                let mut sb = [0u8; 8];
                if r.read_exact(&mut path).is_err() || r.read_exact(&mut sb).is_err() {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped mid-message"));
                    return;
                }
                let slot = u64::from_le_bytes(sb) as usize;
                // SAFETY: the bytes came from OsStr::as_encoded_bytes in the same binary.
                let path = std::path::PathBuf::from(unsafe { std::ffi::OsString::from_encoded_bytes_unchecked(path) });
                let name_ok = path.file_name().and_then(|f| f.to_str()).is_some_and(|f| f.starts_with("retina-av1-"));
                let len = 64 + av1_shm_slots() * slot;
                let mapped = name_ok
                    .then(|| std::fs::OpenOptions::new().read(true).write(true).open(&path).ok())
                    .flatten()
                    .filter(|f| f.metadata().is_ok_and(|m| m.len() as usize == len) && slot > 0 && slot as u64 <= 4 * MAX_AV1_PIXELS)
                    .and_then(|f| Av1Shm::map(&f, len, slot));
                if name_ok {
                    let _ = std::fs::remove_file(&path);
                }
                match mapped {
                    Some(m) => shm = Some(std::sync::Arc::new(m)),
                    None => {
                        let _ = tx.send(WorkerMsg::Broken("the AV1 worker's shared memory could not be mapped"));
                        return;
                    }
                }
            }
            #[cfg(unix)]
            5 => {
                let mut b = [0u8; 4 * 9 + 8];
                if r.read_exact(&mut b).is_err() {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped mid-frame"));
                    return;
                }
                let u = |i: usize| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap()) as usize;
                let tag = u64::from_le_bytes(b[36..44].try_into().unwrap());
                let (slot, w, h, sy, suv, lens, depth) = (u(0), u(1), u(2), u(3), u(4), [u(5), u(6), u(7)], u(8) as u32);
                if !(8..=16).contains(&depth) || (depth > 8 && lens.iter().any(|l| l % 2 != 0)) {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker returned an invalid frame"));
                    return;
                }
                let Some(m) = shm.clone() else {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker used shared memory it never announced"));
                    return;
                };
                if slot >= av1_shm_slots() || lens.iter().sum::<usize>() > m.slot || w == 0 || h == 0 || (w as u64).saturating_mul(h as u64) > MAX_AV1_PIXELS {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker returned an invalid frame"));
                    return;
                }
                if tx.send(WorkerMsg::Slot { shm: m, slot, w, h, sy, suv, lens, depth, tag }).is_err() {
                    return;
                }
            }
            #[cfg(unix)]
            7 => {
                let mut b = [0u8; 4 * 4 + 8 * 5 + 8];
                if r.read_exact(&mut b).is_err() {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped mid-frame"));
                    return;
                }
                let u = |i: usize| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap()) as usize;
                let q = |i: usize| u64::from_le_bytes(b[16 + 8 * i..24 + 8 * i].try_into().unwrap()) as usize;
                let (slot, w, h, bpc) = (u(0), u(1), u(2), u(3) as u32);
                let (off, stride) = ([q(0), q(1), q(2)], [q(3), q(4)]);
                let tag = u64::from_le_bytes(b[56..64].try_into().unwrap());
                let Some(p) = ppool.clone() else {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker used a picture pool it was not given"));
                    return;
                };
                // Every plane inside its slot, rows that hold the picture, 16-bit samples aligned.
                let px = if bpc > 8 { 2 } else { 1 };
                let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
                let inside = |o: usize, st: usize, pw: usize, ph: usize| {
                    st >= pw * px && o.checked_add(st.saturating_mul(ph.saturating_sub(1))).and_then(|e| e.checked_add(pw * px)).is_some_and(|e| e <= p.slot)
                };
                let ok = slot < p.n
                    && w > 0
                    && h > 0
                    && (w as u64).saturating_mul(h as u64) <= MAX_AV1_PIXELS
                    && (8..=16).contains(&bpc)
                    && inside(off[0], stride[0], w, h)
                    && inside(off[1], stride[1], cw, ch)
                    && inside(off[2], stride[1], cw, ch)
                    && (px == 1 || off.iter().chain(stride.iter()).all(|v| v.is_multiple_of(2)));
                if !ok {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker returned an invalid frame"));
                    return;
                }
                if tx.send(WorkerMsg::Lent { pool: p, slot, w, h, bpc, off, stride, tag }).is_err() {
                    return;
                }
            }
            2 => {
                let mut lb = [0u8; 4];
                if r.read_exact(&mut lb).is_err() {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped reporting an error"));
                    return;
                }
                let n = (u32::from_le_bytes(lb) as usize).min(AV1_MAX_ERROR_BYTES);
                let mut msg = vec![0u8; n];
                if r.read_exact(&mut msg).is_err() {
                    let _ = tx.send(WorkerMsg::Broken("the AV1 worker stopped reporting an error"));
                    return;
                }
                if tx.send(WorkerMsg::Err(String::from_utf8_lossy(&msg).into_owned())).is_err() {
                    return;
                }
            }
            _ => {
                let _ = tx.send(WorkerMsg::Broken("unexpected reply from AV1 worker"));
                return;
            }
        }
    }
}

/// The AV1 decoder, always isolated in a worker subprocess (`retina --internal-av1-worker`).
/// Any panic inside rav1d's `extern "C"` API terminates only the child process; the parent
/// reaps it cleanly and unwinds on its own Rust thread, where `Video::decode`'s `guard::catch`
/// ends the run without holding any lock or leaking a thread. We never silently fall back to
/// in-process `Av1Core` on untrusted streams.
struct Av1Dec(Av1Worker, Option<u64>);

struct Av1Worker {
    child: std::process::Child,
    stdin: Option<std::io::BufWriter<std::process::ChildStdin>>,
    rx: Option<std::sync::mpsc::Receiver<WorkerMsg>>,
    reader: Option<std::thread::JoinHandle<()>>,
    packet_timeout: std::time::Duration,
    dead: Option<String>,
    reaped: bool,
    in_flight: bool,
    /// Plane buffers handed back to the reader thread, so a 4K picture does not cost three
    /// fresh zeroed allocations.
    pool: PlanePool,
    /// Ring pictures received so far (the worker fills the slots in this order).
    seq: u64,
    /// Which ring pictures are mapped: the worker may reuse a slot once every earlier one is.
    ring: std::sync::Arc<RingDone>,
    /// Threads mapping ring pictures, with `Decoder::parallel`'s sink.
    par: Option<MapPool>,
    /// How many threads `par` starts.
    map_threads: usize,
}

type PlanePool = std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>;

#[derive(Default)]
struct RingDone {
    st: std::sync::Mutex<RingState>,
    cv: std::sync::Condvar,
}

#[derive(Default)]
struct RingState {
    /// Every ring picture before this one is mapped (and counted in the ring's `consumed`).
    next: u64,
    done: std::collections::BTreeSet<u64>,
    in_flight: usize,
    /// Mapping jobs not finished yet, by the order they were handed out (`RingDone::enter`).
    jobs: std::collections::BTreeSet<u64>,
    next_job: u64,
    panic: Option<Box<dyn std::any::Any + Send>>,
}

impl RingDone {
    /// Ring picture `seq` is mapped: its slot (and those before it, once mapped) go back.
    #[cfg(unix)]
    fn release(&self, shm: &Av1Shm, seq: u64) {
        let mut g = self.st.lock().unwrap_or_else(|e| e.into_inner());
        g.done.insert(seq);
        loop {
            let n = g.next;
            if !g.done.remove(&n) {
                break;
            }
            g.next += 1;
            shm.consumed().fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }
    /// A picture handed to the mapping threads, once it is fewer than `span` jobs after the
    /// oldest one not finished; returns the job's number for `leave`. The consumer takes a
    /// picture that stays missing while 16 + 2 x threads later ones have arrived for lost (a
    /// decoder that skipped it), and a mapping thread descheduled on a busy host must not
    /// look like that. AV1's ring and lent pool hold up to 48 pictures: without this bound a
    /// picture whose job waited 300 ms was dropped (2 of 90 frames at 4 and 8 threads). HEVC
    /// is bounded the same way by its output sets.
    fn enter(&self, span: usize) -> u64 {
        let mut g = self.st.lock().unwrap_or_else(|e| e.into_inner());
        while g.jobs.first().is_some_and(|&oldest| g.next_job - oldest >= span.max(1) as u64) {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        let id = g.next_job;
        g.next_job += 1;
        g.jobs.insert(id);
        g.in_flight += 1;
        id
    }
    /// Job `id` is finished (with the sink's panic, if any).
    fn leave(&self, id: u64, panic: Option<Box<dyn std::any::Any + Send>>) {
        let mut g = self.st.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = panic {
            g.panic.get_or_insert(e);
        }
        g.jobs.remove(&id);
        g.in_flight -= 1;
        self.cv.notify_all();
    }
    /// Until no picture is being mapped; then the sink's panic, if any.
    fn wait(&self) -> Option<Box<dyn std::any::Any + Send>> {
        let mut g = self.st.lock().unwrap_or_else(|e| e.into_inner());
        while g.in_flight > 0 {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.panic.take()
    }
    /// Pictures are still being mapped (or wait in the sink): the worker may be waiting for
    /// their ring slots, which is this process's doing, not a stalled worker.
    fn busy(&self) -> bool {
        self.st.lock().unwrap_or_else(|e| e.into_inner()).in_flight > 0
    }
}

type MapJob = Box<dyn FnOnce() + Send>;

/// RETINA_DEV_AV1_MAP_DELAY_MS=<ms>: the mapping job of every 29th AV1 picture (tag % 29 == 7)
/// waits that long first, as a mapping thread descheduled on a busy host or a slow consumer
/// does (developer and regression checks of `RingDone::enter` and of the packet limit).
fn av1_dev_map_delay(tag: u64) {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ms = *MS.get_or_init(|| std::env::var("RETINA_DEV_AV1_MAP_DELAY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0));
    if ms > 0 && tag % 29 == 7 {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// The threads that run the parallel sink on ring pictures, so that mapping one picture
/// (a scale, a copy) overlaps the decoding of the next ones.
struct MapPool {
    tx: Option<std::sync::mpsc::Sender<MapJob>>,
    threads: Vec<std::thread::JoinHandle<()>>,
    sink: SinkPtr,
}

/// The caller's sink with its lifetime erased (see `Decoder::parallel`).
#[derive(Clone, Copy)]
struct SinkPtr(*const (dyn Fn(Picture<'_>) + Sync));
// SAFETY: the sink is `Sync`; the caller keeps it alive until `parallel(None)` or the drop,
// and both wait until no mapping thread uses it.
unsafe impl Send for SinkPtr {}

impl MapPool {
    fn start(n: usize, sink: SinkPtr) -> MapPool {
        let (tx, rx) = std::sync::mpsc::channel::<MapJob>();
        let rx = std::sync::Arc::new(std::sync::Mutex::new(rx));
        let threads = (0..n.max(1))
            .filter_map(|i| {
                let rx = rx.clone();
                std::thread::Builder::new()
                    .name(format!("av1-map-{i}"))
                    .spawn(move || loop {
                        let job = match rx.lock() {
                            Ok(r) => r.recv(),
                            Err(_) => return,
                        };
                        match job {
                            Ok(j) => j(),
                            Err(_) => return,
                        }
                    })
                    .ok()
            })
            .collect();
        MapPool { tx: Some(tx), threads, sink }
    }
}

impl Drop for MapPool {
    fn drop(&mut self) {
        self.tx.take();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Av1Worker {
    fn spawn(exe: &std::path::Path, seq: &[u8]) -> Result<Av1Worker> {
        // RETINA_DEV_AV1_TIMEOUT_MS: a shorter packet limit, for regression checks of what is
        // counted against the worker.
        let packet = std::env::var("RETINA_DEV_AV1_TIMEOUT_MS").ok().and_then(|v| v.parse().ok()).map_or(AV1_PACKET_TIMEOUT, std::time::Duration::from_millis);
        Self::spawn_with_timeout(exe, seq, AV1_INIT_TIMEOUT, packet)
    }

    fn spawn_with_timeout(exe: &std::path::Path, seq: &[u8], init_timeout: std::time::Duration, packet_timeout: std::time::Duration) -> Result<Av1Worker> {
        use std::process::{Command, Stdio};
        let threads = AV1_THREADS.load(std::sync::atomic::Ordering::Relaxed);
        let mut cmd = Command::new(exe);
        cmd.arg("--internal-av1-worker").env("RETINA_AV1_THREADS", threads.to_string()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        // The shared picture pool: made here, mapped here, and inherited by the worker.
        #[cfg(unix)]
        let (pool, _file) = match av1_pool_for(seq, threads) {
            Some((file, map)) => {
                use std::os::fd::AsRawFd;
                use std::os::unix::process::CommandExt;
                let fd = file.as_raw_fd();
                cmd.env("RETINA_AV1_POOL", format!("{fd},{},{},{}", map.slot, map.n, map.hdr));
                // SAFETY: fcntl is async-signal-safe; it only clears close-on-exec on the
                // pool's descriptor in the child before it executes the worker.
                unsafe {
                    cmd.pre_exec(move || {
                        if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                (Some(std::sync::Arc::new(map)), Some(file))
            }
            None => (None, None),
        };
        #[cfg(not(unix))]
        let pool = None;
        let child = cmd.spawn().with_context(|| format!("start AV1 worker ({})", exe.display()))?;
        Self::from_child(child, seq, init_timeout, packet_timeout, pool)
    }

    fn from_child(
        mut child: std::process::Child,
        seq: &[u8],
        init_timeout: std::time::Duration,
        packet_timeout: std::time::Duration,
        #[cfg_attr(not(unix), allow(unused_variables))] ppool: Option<std::sync::Arc<Av1PoolMap>>,
    ) -> Result<Av1Worker> {
        use std::io::{BufWriter, Write};
        let mut stdin = BufWriter::new(child.stdin.take().ok_or_else(|| anyhow!("AV1 worker: no stdin"))?);
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("AV1 worker: no stdout"))?;
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        // Linux pipes hold 64 KiB: a 4K picture would take hundreds of reads and writes.
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: fcntl on a pipe descriptor this process owns; failure leaves the size.
            unsafe {
                libc::fcntl(stdout.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20);
            }
        }
        let pool: PlanePool = Default::default();
        let reader_pool = pool.clone();
        let reader = match std::thread::Builder::new().name("av1-reader".into()).spawn(move || av1_reader_loop(stdout, tx, reader_pool, ppool)) {
            Ok(h) => h,
            Err(e) => {
                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
                return Err(anyhow!(e).context("AV1 decoder: cannot start worker reader thread"));
            }
        };
        let init = (|| -> Result<()> {
            stdin.write_all(&(seq.len() as u32).to_le_bytes())?;
            stdin.write_all(seq)?;
            stdin.flush()?;
            match rx.recv_timeout(init_timeout) {
                Ok(WorkerMsg::InitOk) => Ok(()),
                Ok(WorkerMsg::InitErr(msg)) => bail!("{msg}"),
                Ok(WorkerMsg::Broken(why)) => bail!("{why}"),
                Ok(_) => bail!("unexpected startup reply from AV1 worker"),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => bail!("the AV1 worker timed out starting"),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => bail!("the AV1 worker exited during startup"),
            }
        })();
        if let Err(e) = init {
            drop(stdin);
            drop(rx);
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(e.context("AV1 decoder: cannot start worker"));
        }
        Ok(Av1Worker {
            child,
            stdin: Some(stdin),
            rx: Some(rx),
            reader: Some(reader),
            packet_timeout,
            dead: None,
            reaped: false,
            in_flight: false,
            pool,
            seq: 0,
            ring: Default::default(),
            par: None,
            map_threads: 1,
        })
    }

    fn kill_and_reap(&mut self) {
        self.stdin.take();
        self.rx.take();
        self.in_flight = false;
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
    }

    fn fail(&mut self, reason: &str) -> ! {
        // Mapping threads may still read the ring and call the sink: not past this point.
        let _ = self.ring.wait();
        self.kill_and_reap();
        let m = self.dead.get_or_insert_with(|| reason.to_string()).clone();
        // Unwind on this thread, where the caller's catch_unwind ends the run cleanly.
        std::panic::resume_unwind(Box::new(format!("AV1 decoder failed on damaged data: {m}")))
    }

    /// Until every ring picture handed to the mapping threads is mapped; resumes a panic of
    /// the sink here, on the caller's thread.
    fn par_wait(&mut self) {
        if let Some(p) = self.ring.wait() {
            std::panic::resume_unwind(p);
        }
    }

    fn read_response(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        // The limit is on the time spent waiting for the worker. The time this thread spends
        // handing a picture on (the consumer of a long scan can hold a decode run back for
        // minutes while it catches up) is added to it: counted against the worker, it ended
        // healthy decodes as damaged and silently dropped the rest of the video. So is the time
        // the mapping threads hold ring slots the worker waits for.
        let mut deadline = std::time::Instant::now() + self.packet_timeout;
        let mut handed: Option<std::time::Instant> = None;
        let mut frames = 0usize;
        loop {
            if let Some(t) = handed.take() {
                deadline += t.elapsed();
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() && self.ring.busy() {
                deadline = std::time::Instant::now() + self.packet_timeout;
                continue;
            }
            if left.is_zero() {
                self.fail("the AV1 worker timed out");
            }
            let msg = match self.rx.as_ref().map(|rx| rx.recv_timeout(left)) {
                Some(Ok(m)) => m,
                Some(Err(std::sync::mpsc::RecvTimeoutError::Timeout)) if self.ring.busy() => {
                    deadline = std::time::Instant::now() + self.packet_timeout;
                    continue;
                }
                Some(Err(std::sync::mpsc::RecvTimeoutError::Timeout)) => self.fail("the AV1 worker timed out"),
                Some(Err(std::sync::mpsc::RecvTimeoutError::Disconnected)) | None => self.fail("the AV1 worker exited on damaged data"),
            };
            handed = Some(std::time::Instant::now());
            match msg {
                WorkerMsg::Done => {
                    self.in_flight = false;
                    return Ok(());
                }
                WorkerMsg::Frame { w, h, sy, suv, depth, tag, planes } => {
                    frames += 1;
                    if frames > AV1_MAX_FRAMES_PER_CALL {
                        self.fail("the AV1 worker returned too many frames for one packet");
                    }
                    if self.par.as_ref().is_some_and(|p| p.tx.is_some()) {
                        // Here, but within the mapping threads' span (see `RingDone::enter`).
                        let id = self.ring.enter(self.map_threads + 2);
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            bytes_picture(w, h, sy, suv, depth, tag, [&planes[0], &planes[1], &planes[2]], out)
                        }));
                        self.ring.leave(id, None);
                        if let Err(e) = r {
                            std::panic::resume_unwind(e);
                        }
                    } else {
                        bytes_picture(w, h, sy, suv, depth, tag, [&planes[0], &planes[1], &planes[2]], out);
                    }
                    if let Ok(mut p) = self.pool.lock() {
                        if p.len() < 12 {
                            p.extend(planes);
                        }
                    }
                }
                #[cfg(unix)]
                WorkerMsg::Slot { shm, slot, w, h, sy, suv, lens, depth, tag } => {
                    frames += 1;
                    if frames > AV1_MAX_FRAMES_PER_CALL {
                        self.fail("the AV1 worker returned too many frames for one packet");
                    }
                    let seq = self.seq;
                    self.seq += 1;
                    // SAFETY: the reader checked that the planes fit the slot; the worker does
                    // not write this slot again until `consumed` passes it (`RingDone::release`).
                    let planes = move |shm: &Av1Shm| unsafe {
                        let base = shm.slot_ptr(slot);
                        (
                            std::slice::from_raw_parts(base, lens[0]),
                            std::slice::from_raw_parts(base.add(lens[0]), lens[1]),
                            std::slice::from_raw_parts(base.add(lens[0] + lens[1]), lens[2]),
                        )
                    };
                    if let Some(par) = self.par.as_ref().filter(|p| p.tx.is_some()) {
                        let (ring, sink) = (self.ring.clone(), par.sink);
                        let id = ring.enter(self.map_threads + 2);
                        let job: MapJob = Box::new(move || {
                            let sink = sink;
                            av1_dev_map_delay(tag);
                            let (y, u, v) = planes(&shm);
                            // SAFETY: see `SinkPtr`.
                            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                bytes_picture(w, h, sy, suv, depth, tag, [y, u, v], &mut |p| unsafe { (*sink.0)(p) })
                            }));
                            ring.release(&shm, seq);
                            ring.leave(id, r.err());
                        });
                        if let Some(Err(e)) = par.tx.as_ref().map(|t| t.send(job)) {
                            // No mapping thread left: map it here (the job counts itself out).
                            (e.0)();
                        }
                        continue;
                    }
                    av1_dev_map_delay(tag);
                    let (y, u, v) = planes(&shm);
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| bytes_picture(w, h, sy, suv, depth, tag, [y, u, v], out)));
                    self.ring.release(&shm, seq);
                    if let Err(e) = r {
                        std::panic::resume_unwind(e);
                    }
                }
                #[cfg(unix)]
                WorkerMsg::Lent { pool, slot, w, h, bpc, off, stride, tag } => {
                    frames += 1;
                    if frames > AV1_MAX_FRAMES_PER_CALL {
                        self.fail("the AV1 worker returned too many frames for one packet");
                    }
                    // SAFETY: the reader checked that the planes lie inside the slot; the worker
                    // keeps the picture (and the slot) until `release`.
                    let picture = move |p: &Av1PoolMap, f: &mut dyn FnMut(Picture<'_>)| unsafe {
                        let base = p.base(slot);
                        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
                        if bpc > 8 {
                            let pl = |o: usize, st: usize, pw: usize, ph: usize| std::slice::from_raw_parts(base.add(o) as *const u16, st / 2 * (ph - 1) + pw);
                            let hi = super::frame::Hi {
                                y: pl(off[0], stride[0], w, h),
                                u: pl(off[1], stride[1], cw, ch),
                                v: pl(off[2], stride[1], cw, ch),
                                sy: stride[0] / 2,
                                suv: stride[1] / 2,
                                depth: bpc,
                            };
                            f(Picture { w, h, y: &[], u: &[], v: &[], sy: 0, suv: 0, tag, hi: Some(hi) })
                        } else {
                            let pl = |o: usize, st: usize, pw: usize, ph: usize| std::slice::from_raw_parts(base.add(o), st * (ph - 1) + pw);
                            f(Picture {
                                w,
                                h,
                                y: pl(off[0], stride[0], w, h),
                                u: pl(off[1], stride[1], cw, ch),
                                v: pl(off[2], stride[1], cw, ch),
                                sy: stride[0],
                                suv: stride[1],
                                tag,
                                hi: None,
                            })
                        }
                    };
                    if let Some(par) = self.par.as_ref().filter(|p| p.tx.is_some()) {
                        let (ring, sink) = (self.ring.clone(), par.sink);
                        let id = ring.enter(self.map_threads + 2);
                        let job: MapJob = Box::new(move || {
                            let sink = sink;
                            av1_dev_map_delay(tag);
                            // SAFETY: see `SinkPtr`.
                            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| picture(&pool, &mut |p| unsafe { (*sink.0)(p) })));
                            pool.release(slot);
                            ring.leave(id, r.err());
                        });
                        if let Some(Err(e)) = par.tx.as_ref().map(|t| t.send(job)) {
                            (e.0)();
                        }
                        continue;
                    }
                    av1_dev_map_delay(tag);
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| picture(&pool, out)));
                    pool.release(slot);
                    if let Err(e) = r {
                        std::panic::resume_unwind(e);
                    }
                }
                WorkerMsg::Err(msg) => {
                    self.in_flight = false;
                    bail!("{msg}");
                }
                WorkerMsg::Broken(why) => self.fail(why),
                WorkerMsg::InitOk | WorkerMsg::InitErr(_) => self.fail("unexpected reply from AV1 worker"),
            }
        }
    }
}

impl Drop for Av1Worker {
    fn drop(&mut self) {
        use std::io::Write;
        // The sink may go away right after this decoder: no mapping thread may still use it.
        let _ = self.ring.wait();
        self.par.take();
        if let Some(mut s) = self.stdin.take() {
            if !self.in_flight {
                let _ = s.write_all(&[0]);
                let _ = s.flush();
            }
        }
        // Drop `rx` before waiting so the reader thread cannot block on a full channel.
        self.rx.take();
        if !self.reaped {
            if self.in_flight {
                let _ = self.child.kill();
                let _ = self.child.wait();
            } else {
                let end = std::time::Instant::now() + AV1_DROP_GRACE;
                let mut exited = false;
                while std::time::Instant::now() < end {
                    match self.child.try_wait() {
                        Ok(Some(_)) | Err(_) => {
                            exited = true;
                            break;
                        }
                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(2)),
                    }
                }
                if !exited {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                }
            }
            self.reaped = true;
        }
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
    }
}

impl Av1Dec {
    fn spawn(seq: Vec<u8>, threads: usize) -> Result<Av1Dec> {
        AV1_THREADS.store(threads.max(1), std::sync::atomic::Ordering::Relaxed);
        let mut d = Self::spawn_with_exe(av1_worker_exe(), &seq)?;
        // Half as many mapping threads as decoder threads: a 4K scale or copy is a few ms
        // against tens of ms of decoding per picture.
        d.0.map_threads = threads.div_ceil(2).clamp(1, 8);
        Ok(d)
    }

    fn spawn_with_exe(exe: Option<std::path::PathBuf>, seq: &[u8]) -> Result<Av1Dec> {
        let Some(exe) = exe else {
            bail!(
                "AV1 decoding requires the isolated `retina` worker executable (rav1d exposes an `extern \"C\"` boundary that aborts on panic); \
                 run via the `retina` CLI or configure the worker path with `retina::media::codec::set_av1_worker_exe`"
            );
        };
        Ok(Av1Dec(Av1Worker::spawn(&exe, seq)?, None))
    }
}

impl Decoder for Av1Dec {
    fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        if sample.is_empty() {
            return Ok(());
        }
        let discard = self.1.take() == Some(tag);
        let w = &mut self.0;
        use std::io::Write;
        if w.dead.is_some() {
            w.fail("the AV1 worker already exited");
        }
        w.in_flight = true;
        let wrote = w.stdin.as_mut().map(|s| {
            s.write_all(&[1])?;
            s.write_all(&tag.to_le_bytes())?;
            s.write_all(&[u8::from(first) | if discard { 2 } else { 0 }])?;
            s.write_all(&(sample.len() as u32).to_le_bytes())?;
            s.write_all(sample)?;
            s.flush()
        });
        if !matches!(wrote, Some(Ok(()))) {
            w.fail("the AV1 worker exited on damaged data");
        }
        w.read_response(out)
    }
    fn will_discard(&mut self, tag: u64) {
        self.1 = Some(tag);
    }
    fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let w = &mut self.0;
        use std::io::Write;
        if w.dead.is_some() {
            return Ok(());
        }
        w.in_flight = true;
        let wrote = w.stdin.as_mut().map(|s| {
            s.write_all(&[2])?;
            s.flush()
        });
        if !matches!(wrote, Some(Ok(()))) {
            w.fail("the AV1 worker exited on damaged data");
        }
        w.read_response(out)?;
        // Every picture of the stream is out, mapped by the sink if there is one.
        w.par_wait();
        Ok(())
    }
    fn parallel(&mut self, sink: Option<&(dyn Fn(Picture<'_>) + Sync)>) -> bool {
        // Mapping threads beside the decoder, each mapping whole pictures serially (as HEVC
        // does). Mapping on the caller's thread split every picture's conversion and scale
        // over rayon's pool, which woke and parked the pool's threads about ten times per
        // picture: a 4K 10-bit scan switched context 5x as often as FFmpeg (259 k against
        // 51 k, 6 s excerpt, 8 threads) and its wall time was 1.07-1.16x FFmpeg's; with the
        // mapping threads 52 k switches, the same CPU, 0.88-0.99x. RETINA_AV1_PAR=0: on the
        // caller's thread (developer A/B checks).
        static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *OFF.get_or_init(|| std::env::var_os("RETINA_AV1_PAR").is_some_and(|v| v == "0")) {
            return false;
        }
        let w = &mut self.0;
        w.par_wait();
        w.par = None;
        if let Some(f) = sink {
            // SAFETY: only the lifetime is erased; the caller keeps the sink alive until
            // `parallel(None)` or the drop, which both wait for the mapping threads.
            let f: *const (dyn Fn(Picture<'_>) + Sync) = unsafe { std::mem::transmute(f as *const (dyn Fn(Picture<'_>) + Sync + '_)) };
            w.par = Some(MapPool::start(w.map_threads, SinkPtr(f)));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// libhevc with frame threads (two instances in lockstep from 6 threads) and a parallel
    /// sink: the decoder hands a picture out only while every picture still being mapped came
    /// out fewer than `nsets` pictures before it. While one picture is stuck in the sink, the
    /// others may not run ahead of it without bound: the caller gives a picture up as lost once
    /// enough later ones are waiting (a 4K decode at 16 threads lost up to 13 of 1799 frames
    /// when a mapping thread fell behind on a busy host).
    #[cfg(retina_ittiam)]
    #[test]
    fn hevc_frame_threads_do_not_run_ahead_of_a_picture_in_the_sink() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hevc_open_gop.mp4");
        let mp4 = super::super::mp4::Mp4::open(&path).unwrap();
        let t = mp4.video().unwrap();
        let config = t.entry().config.clone();
        let mut dec = open(Codec::Hevc, &config, 4, 8).unwrap();
        let stalled = AtomicBool::new(false);
        let stalling = AtomicBool::new(false);
        let during = AtomicUsize::new(0);
        let total = AtomicUsize::new(0);
        let sink = |_p: Picture<'_>| {
            total.fetch_add(1, Ordering::SeqCst);
            if !stalled.swap(true, Ordering::SeqCst) {
                stalling.store(true, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(400));
                stalling.store(false, Ordering::SeqCst);
            } else if stalling.load(Ordering::SeqCst) {
                during.fetch_add(1, Ordering::SeqCst);
            }
        };
        assert!(dec.parallel(Some(&sink)), "libhevc takes a parallel sink");
        for (i, smp) in t.samples.iter().enumerate() {
            let data = mp4.read_sample(smp).unwrap();
            dec.decode(&data, i as u64, i as i64, i == 0, &mut |_| panic!("pictures go to the parallel sink")).unwrap();
        }
        dec.flush(&mut |_| panic!("pictures go to the parallel sink")).unwrap();
        dec.parallel(None);
        assert_eq!(total.load(Ordering::SeqCst), t.samples.len(), "every picture reaches the sink");
        // 8 threads: 4 mapping threads, a window of 6. Pictures handed out before the stuck one
        // and after it: at most 5 each.
        let n = during.load(Ordering::SeqCst);
        assert!(n <= 10, "{n} pictures passed the one stuck in the sink");
    }

    /// The SIMD high-bit-depth row conversion equals the scalar formula for every value,
    /// depth and row length (the tail too).
    #[test]
    fn to8_row_matches_the_scalar_formula() {
        for depth in 9..=16u32 {
            let shift = depth - 8;
            let round = 1u32 << (shift - 1);
            for len in [0usize, 1, 15, 16, 17, 33, 100] {
                for base in (0..=65535u32).step_by(997) {
                    let src: Vec<u16> = (0..len).map(|k| ((base + k as u32 * 4099) & 0xffff) as u16).collect();
                    let mut got = vec![0u8; len];
                    crate::media::frame::to8_row(&src, &mut got, shift, round);
                    let want: Vec<u8> = src.iter().map(|&v| ((v as u32 + round) >> shift).min(255) as u8).collect();
                    assert_eq!(got, want, "depth {depth} len {len} base {base}");
                }
            }
        }
    }

    /// The "try again" value must be the one rav1d actually returns on this platform: an empty
    /// decoder has no picture, and says so with `-EAGAIN`.
    #[test]
    fn av1_eagain_matches_what_rav1d_returns_on_this_platform() {
        use rav1d::include::dav1d::picture::Dav1dPicture;
        use std::ptr::NonNull;
        std::env::set_var("RETINA_AV1_RAV1D", "1");
        let d = Av1Core::with_pool(1, None).unwrap();
        std::env::remove_var("RETINA_AV1_RAV1D");
        #[allow(irrefutable_let_patterns)]
        let Av1Lib::Rav1d(c) = d.lib
        else {
            panic!("rav1d was asked for")
        };
        let mut pic: Dav1dPicture = Default::default();
        // SAFETY: `c` comes from dav1d_open and is still open; `pic` is valid for writes.
        let r = unsafe { rav1d::src::lib::dav1d_get_picture(c, NonNull::new(&mut pic)).0 };
        assert_eq!(r, EAGAIN, "rav1d returned {r}");
        // dav1d's "try again" is the same value.
        #[cfg(retina_dav1d)]
        // SAFETY: a plain C function.
        assert_eq!(unsafe { dav1d_ffi::rtd_eagain() }, EAGAIN);
    }

    #[test]
    fn av1_refuses_in_process_fallback_when_worker_exe_is_missing() {
        let err = match Av1Dec::spawn_with_exe(None, &[]) {
            Ok(_) => panic!("expected Av1Dec to refuse in-process fallback"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("isolated") && err.contains("worker"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn av1_worker_times_out_and_reaps_stalled_subprocess() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        // 1. Startup handshake timeout: child never writes the init status byte.
        // Uses pure POSIX sh builtins (`read`, `printf`) so it works even with an empty PATH.
        let t0 = Instant::now();
        let child = Command::new("/bin/sh")
            .args(["-c", "while read x; do :; done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let err = match Av1Worker::from_child(child, &[], Duration::from_millis(120), Duration::from_millis(120), None) {
            Ok(_) => panic!("expected startup timeout"),
            Err(e) => format!("{e:#}"),
        };
        assert!(err.contains("timed out"), "{err}");
        assert!(t0.elapsed() < Duration::from_secs(3), "startup timeout took {:?}", t0.elapsed());

        // 2. Per-packet read timeout: child completes startup (0 byte), then stalls on decode.
        let t1 = Instant::now();
        let child = Command::new("/bin/sh")
            .args(["-c", "printf '\\0'; while read x; do :; done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut dec = Av1Dec(Av1Worker::from_child(child, &[], Duration::from_secs(2), Duration::from_millis(150), None).unwrap(), None);
        let res = super::super::guard::catch(|| dec.decode(b"dummy", 0, 0, true, &mut |_| {}));
        let msg = res.expect_err("expected per-packet timeout");
        assert!(msg.contains("timed out"), "{msg}");
        assert!(t1.elapsed() < Duration::from_secs(3), "packet timeout took {:?}", t1.elapsed());
    }
}
