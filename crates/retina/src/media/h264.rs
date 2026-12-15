//! H.264 decoding through the statically linked OpenH264, plus the bits of the bitstream that
//! the decoder does not report: SPS geometry, profile, colour description.

use anyhow::{anyhow, bail, Result};
use openh264::decoder::Decoder;
use openh264_sys2::{SBufferInfo, DECODER_OPTION, DECODER_OPTION_ERROR_CON_IDC, DECODER_OPTION_NUM_OF_FRAMES_REMAINING_IN_BUFFER, ERROR_CON_SLICE_COPY};
use std::ptr::null_mut;

/// What the sequence parameter set says.
#[derive(Clone, Debug, Default)]
pub struct Sps {
    pub profile_idc: u8,
    pub level_idc: u8,
    pub chroma_format_idc: u32,
    pub bit_depth: u32,
    pub width: u32,
    pub height: u32,
    pub full_range: bool,
    /// ISO/IEC 23091-2 matrix coefficients (1 = BT.709, 5/6 = BT.601), 2 when absent.
    pub matrix: u32,
    pub frame_mbs_only: bool,
    /// Sample (pixel) aspect ratio from the VUI, (0, 0) when absent or unspecified.
    pub sar: (u32, u32),
}

/// The sample aspect ratios of `aspect_ratio_idc` 1 to 16 (H.264 table E-1).
const SAR_TABLE: [(u32, u32); 16] =
    [(1, 1), (12, 11), (10, 11), (16, 11), (40, 33), (24, 11), (20, 11), (32, 11), (80, 33), (18, 11), (15, 11), (64, 33), (160, 99), (4, 3), (3, 2), (2, 1)];

impl Sps {
    pub fn profile_name(&self) -> &'static str {
        match self.profile_idc {
            66 => "Baseline",
            77 => "Main",
            88 => "Extended",
            100 => "High",
            110 => "High 10",
            122 => "High 4:2:2",
            244 => "High 4:4:4",
            _ => "unknown",
        }
    }
    pub fn pix_fmt(&self) -> String {
        let c = match self.chroma_format_idc {
            0 => "gray",
            2 => "yuv422p",
            3 => "yuv444p",
            _ => "yuv420p",
        };
        let mut s = c.to_string();
        if self.bit_depth > 8 {
            s += &format!("{}le", self.bit_depth);
        }
        if self.full_range && self.chroma_format_idc == 1 && self.bit_depth == 8 {
            s = "yuvj420p".into();
        }
        s
    }
    /// Can OpenH264 decode it? 8-bit 4:2:0 progressive only.
    pub fn supported(&self) -> Option<String> {
        if self.bit_depth > 8 {
            return Some(format!("h264 {} ({}-bit)", self.profile_name(), self.bit_depth));
        }
        if self.chroma_format_idc != 1 {
            return Some(format!("h264 {} ({})", self.profile_name(), self.pix_fmt()));
        }
        if !self.frame_mbs_only {
            return Some("h264 interlaced".into());
        }
        None
    }
}

pub(crate) struct Bits<'a> {
    pub b: &'a [u8],
    pub p: usize,
}

impl Bits<'_> {
    pub fn bit(&mut self) -> Result<u32> {
        let byte = *self.b.get(self.p / 8).ok_or_else(|| anyhow!("SPS ends early"))?;
        let v = (byte >> (7 - self.p % 8)) & 1;
        self.p += 1;
        Ok(v as u32)
    }
    pub fn bits(&mut self, n: usize) -> Result<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Ok(v)
    }
    pub fn ue(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                bail!("bad exp-golomb code");
            }
        }
        Ok(((1u64 << zeros) - 1 + self.bits(zeros)? as u64) as u32)
    }
    pub fn se(&mut self) -> Result<i32> {
        let k = self.ue()? as i64;
        Ok(if k % 2 == 1 { ((k + 1) / 2) as i32 } else { -(k / 2) as i32 })
    }
}

/// Remove emulation-prevention bytes (00 00 03 -> 00 00).
pub fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

pub fn parse_sps(nal: &[u8]) -> Result<Sps> {
    let raw = unescape(nal);
    let mut r = Bits { b: &raw, p: 8 };
    let mut s = Sps { profile_idc: r.bits(8)? as u8, chroma_format_idc: 1, bit_depth: 8, matrix: 2, ..Default::default() };
    r.bits(8)?;
    s.level_idc = r.bits(8)? as u8;
    r.ue()?;
    if matches!(s.profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        s.chroma_format_idc = r.ue()?;
        if s.chroma_format_idc == 3 {
            r.bit()?;
        }
        // Every field below comes from the stream: arithmetic on it is checked (a wrapped
        // width could pass the size checks that follow).
        s.bit_depth = r.ue()?.checked_add(8).filter(|d| *d <= 16).ok_or_else(|| anyhow!("SPS: bad bit depth"))?;
        r.ue()?;
        r.bit()?;
        if r.bit()? == 1 {
            for i in 0..if s.chroma_format_idc != 3 { 8 } else { 12 } {
                if r.bit()? == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            next = (last as i64 + r.se()? as i64).rem_euclid(256) as i32;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    r.ue()?;
    match r.ue()? {
        0 => {
            r.ue()?;
        }
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            for _ in 0..r.ue()? {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue()?;
    r.bit()?;
    let wmbs = r.ue()?.checked_add(1).ok_or_else(|| anyhow!("SPS: bad width"))?;
    let hmap = r.ue()?.checked_add(1).ok_or_else(|| anyhow!("SPS: bad height"))?;
    s.frame_mbs_only = r.bit()? == 1;
    if !s.frame_mbs_only {
        r.bit()?;
    }
    r.bit()?;
    let (mut cl, mut cr, mut ct, mut cb) = (0, 0, 0, 0);
    if r.bit()? == 1 {
        (cl, cr, ct, cb) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
    }
    let (sub_w, sub_h) = match s.chroma_format_idc {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    let mult_h = if s.frame_mbs_only { 1 } else { 2 };
    let (crop_x, crop_y) = if s.chroma_format_idc == 0 { (1, mult_h) } else { (sub_w, sub_h * mult_h) };
    let crop = |c: u32, a: u32, b: u32| a.checked_add(b).and_then(|x| x.checked_mul(c));
    s.width = wmbs.checked_mul(16).and_then(|w| w.checked_sub(crop(crop_x, cl, cr)?)).ok_or_else(|| anyhow!("SPS: bad width or cropping"))?;
    s.height = hmap.checked_mul(16 * mult_h).and_then(|h| h.checked_sub(crop(crop_y, ct, cb)?)).ok_or_else(|| anyhow!("SPS: bad height or cropping"))?;
    // VUI: only the colour description is wanted.
    if r.bit().unwrap_or(0) == 1 {
        let vui = (|| -> Result<()> {
            if r.bit()? == 1 {
                let idc = r.bits(8)?;
                s.sar = match idc {
                    255 => (r.bits(16)?, r.bits(16)?),
                    1..=16 => SAR_TABLE[idc as usize - 1],
                    _ => (0, 0),
                };
            }
            if r.bit()? == 1 {
                r.bit()?;
            }
            if r.bit()? == 1 {
                r.bits(3)?;
                s.full_range = r.bit()? == 1;
                if r.bit()? == 1 {
                    r.bits(16)?;
                    s.matrix = r.bits(8)?;
                }
            }
            Ok(())
        })();
        let _ = vui;
    }
    Ok(s)
}

/// Bit position of `vui_parameters_present_flag` in an SPS RBSP (header byte included), for
/// profiles without scaling matrices.
fn vui_flag_at(raw: &[u8]) -> Result<usize> {
    let mut r = Bits { b: raw, p: 8 };
    let profile = r.bits(8)?;
    r.bits(16)?;
    r.ue()?;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        if r.ue()? == 3 {
            r.bit()?;
        }
        r.ue()?;
        r.ue()?;
        r.bit()?;
        if r.bit()? == 1 {
            bail!("SPS with scaling matrices");
        }
    }
    r.ue()?;
    match r.ue()? {
        0 => {
            r.ue()?;
        }
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            for _ in 0..r.ue()? {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue()?;
    r.bit()?;
    r.ue()?;
    r.ue()?;
    if r.bit()? == 0 {
        r.bit()?;
    }
    r.bit()?;
    if r.bit()? == 1 {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    Ok(r.p)
}

/// The SPS NAL unit `nal` with its VUI stating sample aspect ratio `sar` (everything else
/// unchanged). `None` when the SPS cannot be rewritten (scaling matrices, damage).
pub fn sps_with_sar(nal: &[u8], sar: (u32, u32)) -> Option<Vec<u8>> {
    let raw = unescape(nal);
    let at = vui_flag_at(&raw).ok()?;
    let bit = |p: usize| raw.get(p / 8).map(|b| (b >> (7 - p % 8)) & 1);
    // The last set bit is the RBSP stop bit.
    let stop = (0..raw.len() * 8).rev().find(|&p| bit(p) == Some(1))?;
    let mut out: Vec<u8> = (0..at).map(|p| bit(p).unwrap()).collect();
    let mut aspect = vec![1u8];
    let idc = SAR_TABLE.iter().position(|&x| x == sar).map_or(255, |i| i as u32 + 1);
    aspect.extend((0..8).rev().map(|i| ((idc >> i) & 1) as u8));
    if idc == 255 {
        // Both terms brought into 16 bits together (clamping one changes the shape).
        let (n, d) = super::mp4::bounded_ratio(sar.0.max(1), sar.1.max(1), 65_535);
        aspect.extend((0..16).rev().map(|i| ((n >> i) & 1) as u8));
        aspect.extend((0..16).rev().map(|i| ((d >> i) & 1) as u8));
    }
    out.push(1);
    out.extend(&aspect);
    if bit(at)? == 1 && at < stop {
        // Replace the existing aspect ratio information, keep the rest of the VUI.
        let mut p = at + 1;
        if bit(p)? == 1 {
            let old = (p + 1..p + 9).fold(0u32, |v, q| v << 1 | bit(q).unwrap_or(0) as u32);
            p += 9 + if old == 255 { 32 } else { 0 };
        } else {
            p += 1;
        }
        if p > stop {
            return None;
        }
        out.extend((p..=stop).map(|q| bit(q).unwrap()));
    } else {
        // A VUI with only the aspect ratio: eight absent groups, then the stop bit.
        out.extend([0u8; 8]);
        out.push(1);
    }
    while out.len() % 8 != 0 {
        out.push(0);
    }
    let rbsp: Vec<u8> = out.chunks(8).map(|c| c.iter().fold(0u8, |v, &b| v << 1 | b)).collect();
    // Emulation prevention.
    let mut nal = Vec::with_capacity(rbsp.len() + 4);
    let mut zeros = 0;
    for (i, &b) in rbsp.iter().enumerate() {
        if i > 0 && zeros >= 2 && b <= 3 {
            nal.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        nal.push(b);
    }
    Some(nal)
}

/// The parameter sets of an `avcC` box, and its NAL length size.
pub struct AvcConfig {
    pub nal_len: usize,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

pub fn parse_avcc(c: &[u8]) -> Result<AvcConfig> {
    if c.len() < 7 {
        bail!("avcC too short");
    }
    let nal_len = (c[4] & 3) as usize + 1;
    let mut p = 5;
    let take = |p: &mut usize| -> Result<Vec<u8>> {
        let n = u16::from_be_bytes([*c.get(*p).ok_or_else(|| anyhow!("avcC ends early"))?, *c.get(*p + 1).ok_or_else(|| anyhow!("avcC ends early"))?]) as usize;
        let v = c.get(*p + 2..*p + 2 + n).ok_or_else(|| anyhow!("avcC ends early"))?.to_vec();
        *p += 2 + n;
        Ok(v)
    };
    let nsps = c[p] & 31;
    p += 1;
    let mut sps = vec![];
    for _ in 0..nsps {
        sps.push(take(&mut p)?);
    }
    let npps = *c.get(p).unwrap_or(&0);
    p += 1;
    let mut pps = vec![];
    for _ in 0..npps {
        pps.push(take(&mut p)?);
    }
    Ok(AvcConfig { nal_len, sps, pps })
}

/// Length-prefixed NAL units to Annex B (start codes), appended to `out`.
pub fn to_annexb(data: &[u8], nal_len: usize, out: &mut Vec<u8>) {
    let mut p = 0;
    while p + nal_len <= data.len() {
        let mut n = 0usize;
        for k in 0..nal_len {
            n = (n << 8) | data[p + k] as usize;
        }
        p += nal_len;
        let end = (p + n).min(data.len());
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&data[p..end]);
        p = end;
    }
}

/// Split Annex B into NAL units (without start codes).
pub fn annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = vec![];
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = vec![];
    for (k, &s) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).map(|&n| n - 3).unwrap_or(data.len());
        while e > s && data[e - 1] == 0 {
            e -= 1;
        }
        out.push(&data[s..e]);
    }
    out
}

/// One decoded picture, borrowed from the decoder until the next call.
pub struct Picture<'a> {
    pub w: usize,
    pub h: usize,
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub sy: usize,
    pub suv: usize,
    /// The tag passed with the packet this picture came from.
    pub tag: u64,
    /// A high bit depth picture as the decoder made it (`y`, `u` and `v` are then empty);
    /// see [`super::frame::Planes::hi`].
    pub hi: Option<super::frame::Hi<'a>>,
}

pub struct H264 {
    dec: Decoder,
    nal_len: usize,
    headers: Vec<u8>,
    buf: Vec<u8>,
    pub errors: usize,
    /// The sequence parameter set in use: a sample bringing another one (an `avc3` track that
    /// joins differently encoded parts) starts a new sequence.
    sps: Vec<u8>,
}

impl H264 {
    pub fn new(avcc: &[u8]) -> Result<H264> {
        let cfg = parse_avcc(avcc)?;
        let mut headers = vec![];
        for n in cfg.sps.iter().chain(&cfg.pps) {
            headers.extend_from_slice(&[0, 0, 0, 1]);
            headers.extend_from_slice(n);
        }
        let mut dec = Decoder::new().map_err(|e| anyhow!("OpenH264 decoder: {e}"))?;
        // Error concealment lets decoding start on a key frame that is not an IDR picture (open
        // GOPs). The pictures it conceals are the leading ones of the run that starts there,
        // which the caller decodes a GOP early and discards.
        let mut ec: DECODER_OPTION = ERROR_CON_SLICE_COPY;
        // SAFETY: `dec` is a live decoder; the option value is read from `ec`, which outlives the
        // call, as the `DECODER_OPTION` the option id expects.
        unsafe {
            dec.raw_api().set_option(DECODER_OPTION_ERROR_CON_IDC, (&mut ec as *mut DECODER_OPTION).cast());
        }
        let sps = cfg.sps.first().cloned().unwrap_or_default();
        Ok(H264 { dec, nal_len: cfg.nal_len, headers, buf: Vec::with_capacity(1 << 20), errors: 0, sps })
    }

    /// Decode one sample (length-prefixed NAL units). `first` prepends the parameter sets, as
    /// needed at the start of every independently decoded run.
    pub fn decode(&mut self, sample: &[u8], tag: u64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        // OpenH264 drops the pictures it holds for reordering when a different SPS arrives:
        // return them first.
        let mut p = 0;
        while p + self.nal_len <= sample.len() {
            let n = sample[p..p + self.nal_len].iter().fold(0usize, |v, &b| v << 8 | b as usize);
            let nal = &sample[(p + self.nal_len).min(sample.len())..(p + self.nal_len + n).min(sample.len())];
            if nal.first().is_some_and(|h| h & 31 == 7) && nal != self.sps.as_slice() {
                if !first {
                    self.flush(out)?;
                }
                self.sps = nal.to_vec();
            }
            p += self.nal_len + n;
        }
        self.buf.clear();
        if first {
            self.buf.extend_from_slice(&self.headers);
        }
        to_annexb(sample, self.nal_len, &mut self.buf);
        let mut dst = [null_mut::<u8>(); 3];
        let Ok(len) = i32::try_from(self.buf.len()) else { bail!("H.264 sample of {} bytes is too large to decode", self.buf.len()) };
        let mut info = SBufferInfo { uiInBsTimeStamp: tag, ..Default::default() };
        // SAFETY: `buf` holds `len` initialised bytes for the duration of the call; OpenH264 writes
        // at most three plane pointers into `dst` and the picture description into `info`. The
        // planes stay owned by the decoder and valid until its next call, so `emit` reads them
        // before this method returns.
        let state = unsafe { self.dec.raw_api().decode_frame_no_delay(self.buf.as_ptr(), len, dst.as_mut_ptr(), &mut info) };
        if state != 0 {
            self.errors += 1;
        }
        if info.iBufferStatus == 1 {
            emit(&dst, &info, out);
        }
        Ok(())
    }

    /// Return the pictures still held for reordering.
    pub fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let mut n: DECODER_OPTION = 0;
        // SAFETY: `dec` is a live decoder and `n` is a writable `DECODER_OPTION`.
        unsafe {
            self.dec.raw_api().get_option(DECODER_OPTION_NUM_OF_FRAMES_REMAINING_IN_BUFFER, (&mut n as *mut DECODER_OPTION).cast());
        }
        for _ in 0..n.max(0) {
            let mut dst = [null_mut::<u8>(); 3];
            let mut info = SBufferInfo::default();
            // SAFETY: as in `decode`: `dst` and `info` are written by the decoder, and the planes are
            // read by `emit` before the decoder is called again.
            unsafe {
                self.dec.raw_api().flush_frame(dst.as_mut_ptr(), &mut info);
            }
            if info.iBufferStatus == 1 {
                emit(&dst, &info, out);
            }
        }
        Ok(())
    }
}

/// Picture geometry from OpenH264, as (w, h, luma stride, chroma stride), when it describes
/// planes that can be read: positive sizes, and strides that hold a whole row.
fn plane_geometry(w: i32, h: i32, sy: i32, suv: i32) -> Option<(usize, usize, usize, usize)> {
    if w <= 0 || h <= 0 || sy < w || (suv as i64) < (w as i64 + 1) / 2 {
        return None;
    }
    Some((w as usize, h as usize, sy as usize, suv as usize))
}

fn emit(dst: &[*mut u8; 3], info: &SBufferInfo, out: &mut dyn FnMut(Picture<'_>)) {
    if dst.iter().any(|p| p.is_null()) {
        return;
    }
    // SAFETY: reading a plain-data field of the output description the decoder just wrote.
    let sb = unsafe { info.UsrData.sSystemBuffer };
    let Some((w, h, sy, suv)) = plane_geometry(sb.iWidth, sb.iHeight, sb.iStride[0], sb.iStride[1]) else { return };
    // SAFETY: the pointers are non-null and point at OpenH264's output planes, `h` rows of
    // `sy` (luma) and `ceil(h / 2)` rows of `suv` (chroma) bytes, valid until the decoder is
    // called again. `plane_geometry` guarantees h >= 1 and strides at least a row wide, so each
    // length below stays within the plane and cannot underflow.
    unsafe {
        let y = std::slice::from_raw_parts(dst[0], sy * (h - 1) + w);
        let u = std::slice::from_raw_parts(dst[1], suv * (h.div_ceil(2) - 1) + w.div_ceil(2));
        let v = std::slice::from_raw_parts(dst[2], suv * (h.div_ceil(2) - 1) + w.div_ceil(2));
        out(Picture { w, h, y, u, v, sy, suv, tag: info.uiOutYuvTimeStamp, hi: None });
    }
}

#[cfg(test)]
mod tests {
    use super::plane_geometry;

    #[test]
    fn plane_geometry_rejects_what_would_underflow_or_overrun() {
        assert_eq!(plane_geometry(1920, 1080, 1984, 992), Some((1920, 1080, 1984, 992)));
        assert_eq!(plane_geometry(5, 3, 5, 3), Some((5, 3, 5, 3)));
        assert_eq!(plane_geometry(1920, 0, 1984, 992), None, "h == 0 would make h - 1 wrap");
        assert_eq!(plane_geometry(0, 1080, 1984, 992), None);
        assert_eq!(plane_geometry(-16, 1080, 1984, 992), None);
        assert_eq!(plane_geometry(1920, 1080, 1919, 992), None, "luma stride shorter than a row");
        assert_eq!(plane_geometry(1920, 1080, 1984, 959), None, "chroma stride shorter than a row");
        assert_eq!(plane_geometry(1920, 1080, -1984, 992), None);
        assert_eq!(plane_geometry(i32::MAX, 2, i32::MAX, i32::MAX / 2), None);
    }
}
