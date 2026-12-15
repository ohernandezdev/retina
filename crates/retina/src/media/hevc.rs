//! HEVC bitstream facts the decoder does not report: the `hvcC` parameter sets and, from the
//! SPS, the picture size after the conformance window, bit depth, chroma format, profile and
//! colour description.

use super::h264::{unescape, Bits};
use anyhow::{anyhow, bail, Result};

#[derive(Clone, Debug, Default)]
pub struct HevcSps {
    pub profile_idc: u32,
    pub chroma_format_idc: u32,
    pub width: u32,
    pub height: u32,
    pub bit_depth: u32,
    pub full_range: bool,
    /// ISO/IEC 23091-2 matrix coefficients, 2 when absent.
    pub matrix: u32,
}

impl HevcSps {
    pub fn profile_name(&self) -> &'static str {
        match self.profile_idc {
            1 => "Main",
            2 => "Main 10",
            3 => "Main Still Picture",
            4 => "Rext",
            _ => "unknown",
        }
    }
}

pub struct HvcConfig {
    pub nal_len: usize,
    /// VPS, SPS, PPS and SEI NAL units, in the order given.
    pub nals: Vec<Vec<u8>>,
}

pub fn parse_hvcc(c: &[u8]) -> Result<HvcConfig> {
    if c.len() < 23 {
        bail!("hvcC too short");
    }
    let nal_len = (c[21] & 3) as usize + 1;
    let mut p = 23usize;
    let mut nals = vec![];
    for _ in 0..c[22] {
        let n = u16::from_be_bytes([*c.get(p + 1).ok_or_else(|| anyhow!("hvcC ends early"))?, *c.get(p + 2).ok_or_else(|| anyhow!("hvcC ends early"))?]);
        p += 3;
        for _ in 0..n {
            let len =
                u16::from_be_bytes([*c.get(p).ok_or_else(|| anyhow!("hvcC ends early"))?, *c.get(p + 1).ok_or_else(|| anyhow!("hvcC ends early"))?]) as usize;
            nals.push(c.get(p + 2..p + 2 + len).ok_or_else(|| anyhow!("hvcC ends early"))?.to_vec());
            p += 2 + len;
        }
    }
    Ok(HvcConfig { nal_len, nals })
}

/// NAL unit type of an HEVC NAL unit (header included).
pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| (b >> 1) & 0x3F).unwrap_or(63)
}

fn profile_tier_level(r: &mut Bits, max_sub_layers_minus1: u32) -> Result<u32> {
    r.bits(2)?;
    r.bit()?;
    let profile = r.bits(5)?;
    r.bits(32)?;
    r.bits(4)?;
    r.bits(32)?;
    r.bits(11)?;
    r.bit()?;
    r.bits(8)?;
    let mut flags = vec![];
    for _ in 0..max_sub_layers_minus1 {
        flags.push((r.bit()?, r.bit()?));
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            r.bits(2)?;
        }
    }
    for (prof, lvl) in flags {
        if prof == 1 {
            r.bits(32)?;
            r.bits(32)?;
            r.bits(24)?;
        }
        if lvl == 1 {
            r.bits(8)?;
        }
    }
    Ok(profile)
}

fn scaling_list_data(r: &mut Bits) -> Result<()> {
    for size_id in 0..4 {
        let step = if size_id == 3 { 3 } else { 1 };
        let mut m = 0;
        while m < 6 {
            if r.bit()? == 0 {
                r.ue()?;
            } else {
                let n = 64.min(1 << (4 + (size_id << 1)));
                if size_id > 1 {
                    r.se()?;
                }
                for _ in 0..n {
                    r.se()?;
                }
            }
            m += step;
        }
    }
    Ok(())
}

/// Parse an SPS NAL unit (with its 2-byte header).
pub fn parse_sps(nal: &[u8]) -> Result<HevcSps> {
    let raw = unescape(nal);
    let mut r = Bits { b: &raw, p: 16 };
    r.bits(4)?;
    let max_sub = r.bits(3)?;
    r.bit()?;
    let mut s = HevcSps { matrix: 2, ..Default::default() };
    s.profile_idc = profile_tier_level(&mut r, max_sub)?;
    r.ue()?;
    s.chroma_format_idc = r.ue()?;
    if s.chroma_format_idc == 3 {
        r.bit()?;
    }
    let (w, h) = (r.ue()?, r.ue()?);
    let (sw, sh) = match s.chroma_format_idc {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    let (mut cl, mut cr, mut ct, mut cb) = (0, 0, 0, 0);
    if r.bit()? == 1 {
        (cl, cr, ct, cb) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
    }
    // Arithmetic on stream fields is checked: a wrapped size could pass the checks that follow.
    let crop = |c: u32, a: u32, b: u32| a.checked_add(b).and_then(|x| x.checked_mul(c));
    s.width = crop(sw, cl, cr).and_then(|c| w.checked_sub(c)).ok_or_else(|| anyhow!("SPS: bad cropping"))?;
    s.height = crop(sh, ct, cb).and_then(|c| h.checked_sub(c)).ok_or_else(|| anyhow!("SPS: bad cropping"))?;
    s.bit_depth = r.ue()?.checked_add(8).filter(|d| *d <= 16).ok_or_else(|| anyhow!("SPS: bad bit depth"))?;
    r.ue()?;
    let log2_poc = r.ue()?.checked_add(4).filter(|l| *l <= 16).ok_or_else(|| anyhow!("SPS: bad POC length"))?;
    let all = r.bit()?;
    for _ in (if all == 1 { 0 } else { max_sub })..=max_sub {
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    for _ in 0..6 {
        r.ue()?;
    }
    if r.bit()? == 1 && r.bit()? == 1 {
        scaling_list_data(&mut r)?;
    }
    r.bit()?;
    r.bit()?;
    if r.bit()? == 1 {
        r.bits(8)?;
        r.ue()?;
        r.ue()?;
        r.bit()?;
    }
    let n_sets = r.ue()?;
    if n_sets > 64 {
        bail!("bad SPS: {n_sets} short-term reference picture sets");
    }
    let mut num_delta: Vec<u32> = vec![];
    for i in 0..n_sets {
        let inter = if i != 0 { r.bit()? } else { 0 };
        if inter == 1 {
            r.bit()?;
            r.ue()?;
            let refn = num_delta[i as usize - 1];
            let mut n = 0;
            for _ in 0..=refn {
                let used = r.bit()?;
                let use_delta = if used == 0 { r.bit()? } else { 1 };
                if used == 1 || use_delta == 1 {
                    n += 1;
                }
            }
            num_delta.push(n);
        } else {
            let (neg, pos) = (r.ue()?, r.ue()?);
            if neg > 16 || pos > 16 {
                bail!("bad SPS reference picture set");
            }
            for _ in 0..neg + pos {
                r.ue()?;
                r.bit()?;
            }
            num_delta.push(neg + pos);
        }
    }
    if r.bit()? == 1 {
        for _ in 0..r.ue()? {
            r.bits(log2_poc as usize)?;
            r.bit()?;
        }
    }
    r.bit()?;
    r.bit()?;
    if r.bit().unwrap_or(0) == 1 {
        let _ = (|| -> Result<()> {
            if r.bit()? == 1 && r.bits(8)? == 255 {
                r.bits(32)?;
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
    }
    Ok(s)
}
