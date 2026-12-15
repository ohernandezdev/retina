//! AAC-LC encoding with the VisualOn encoder (vo-aacenc, Apache-2.0, vendored and built by
//! build.rs): ADTS files (`.aac`) and AAC tracks for MP4/M4A (`-c:a aac`).
//!
//! The stream is laid out as FFmpeg's encoder lays it out: 1024 samples of priming before the
//! first sample (vo-aacenc's own delay is 1600: 448 samples of silence go in front and
//! the first coded frame is dropped), zero padding after the last, and in MP4 an edit list that
//! skips the priming and ends at the last sample.

use crate::media::audio::Pcm;
use crate::media::mp4::Kind;
use crate::media::mux::{self, OutSample, OutTrack, Src};
use anyhow::{anyhow, bail, Result};
use std::io::Write;
use std::os::raw::{c_int, c_short, c_uchar, c_void};
use std::path::Path;

extern "C" {
    fn retina_aac_open(rate: c_int, channels: c_int, bitrate: c_int, adts: c_int) -> *mut c_void;
    fn retina_aac_encode(h: *mut c_void, pcm: *const c_short, nsamples: c_int, out: *mut c_uchar, outcap: c_int) -> c_int;
    fn retina_aac_close(h: *mut c_void);
}

/// FFmpeg's priming (encoder delay) for AAC.
pub const PRIMING: usize = 1024;
const VO_DELAY: usize = 1600;
const FRAME: usize = 1024;

const RATES: [u32; 12] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000];

pub const MAX_RATE: u32 = RATES[0];

struct Enc(*mut c_void);

impl Drop for Enc {
    fn drop(&mut self) {
        // SAFETY: a handle from retina_aac_open, closed once.
        unsafe { retina_aac_close(self.0) }
    }
}

/// The coded frames of `p` (raw, or with ADTS headers), FFmpeg's layout: 1024 samples of
/// priming, then the signal, then silence to the end of the last frame.
pub fn encode(p: &Pcm, bitrate: u32, adts: bool) -> Result<Vec<Vec<u8>>> {
    let c = p.channels.max(1);
    if c > 2 {
        return Err(super::args::unsupported("the AAC encoder takes one or two channels: add -ac 2"));
    }
    if !RATES.contains(&p.rate) {
        return Err(super::args::unsupported(format!("AAC at {} Hz is not supported: add -ar 48000 (or 44100)", p.rate)));
    }
    // vo-aacenc replaces a rate above 160 kb/s per channel (or 6 bits per sample) with its
    // default: cap it there instead.
    let br = bitrate.clamp(8000 * c as u32, (160_000 * c as u32).min(p.rate * 6 * c as u32));
    // SAFETY: plain constructor, checked for null; closed by Enc.
    let h = unsafe { retina_aac_open(p.rate as c_int, c as c_int, br as c_int, adts as c_int) };
    if h.is_null() {
        bail!("AAC encoder: cannot open {} Hz, {c} channels, {br} b/s", p.rate);
    }
    let enc = Enc(h);
    let n = p.frames();
    let lead = 2 * FRAME - VO_DELAY;
    // Frames out after dropping the first: enough for the priming and every sample.
    let want = (PRIMING + n).div_ceil(FRAME);
    let total_in = (want + 1) * FRAME;
    let mut pcm = vec![0i16; total_in * c];
    for (i, &x) in p.samples.iter().enumerate() {
        pcm[lead * c + i] = (x * 32768.0).round_ties_even().clamp(-32768.0, 32767.0) as i16;
    }
    let mut out = vec![0u8; 8192];
    let mut frames = Vec::with_capacity(want);
    for (k, f) in pcm.chunks_exact(FRAME * c).enumerate() {
        // SAFETY: `f` holds FRAME * c samples; `out` holds out.len() bytes.
        let len = unsafe { retina_aac_encode(enc.0, f.as_ptr(), (FRAME * c) as c_int, out.as_mut_ptr(), out.len() as c_int) };
        if len < 0 {
            bail!("AAC encoder: error on frame {k}");
        }
        if k > 0 {
            frames.push(out[..len as usize].to_vec());
        }
    }
    Ok(frames)
}

/// An ADTS file (`.aac`).
pub fn write_adts(p: &Pcm, path: &Path, bitrate: u32) -> Result<u64> {
    let frames = encode(p, bitrate, true)?;
    let mut w = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| anyhow!("{}: {e}", path.display()))?);
    let mut n = 0u64;
    for f in &frames {
        w.write_all(f)?;
        n += f.len() as u64;
    }
    w.flush()?;
    Ok(n)
}

/// The AudioSpecificConfig of an AAC-LC stream.
pub fn asc(rate: u32, channels: usize) -> [u8; 2] {
    let fi = RATES.iter().position(|&r| r == rate).unwrap_or(3) as u16;
    let v: u16 = (2 << 11) | (fi << 7) | ((channels as u16 & 0xf) << 3);
    v.to_be_bytes()
}

/// An AAC track for MP4: raw frames, an edit list that skips the priming.
pub fn track(p: &Pcm, bitrate: u32) -> Result<OutTrack> {
    let frames = encode(p, bitrate, false)?;
    let c = p.channels.max(1);
    let samples = frames.into_iter().map(|f| OutSample { size: f.len() as u32, src: Src::Mem(f), duration: FRAME as u32, cto: 0, sync: true }).collect();
    let dur = mux::ticks(p.frames() as f64 / p.rate as f64);
    Ok(OutTrack {
        kind: Kind::Audio,
        timescale: p.rate,
        entry: mux::mp4a_entry(c as u16, p.rate, 0x40, &asc(p.rate, c)),
        samples,
        edits: vec![(dur, PRIMING as i64)],
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_cover_priming_and_signal() {
        let p =
            Pcm { rate: 48000, channels: 2, channel_mask: 0, samples: (0..48000 * 2).map(|i| ((i as f32) * 0.01).sin() * 0.3).collect(), codec: String::new() };
        let f = encode(&p, 128_000, true).unwrap();
        assert_eq!(f.len(), (PRIMING + 48000usize).div_ceil(FRAME));
        assert!(f.iter().all(|x| x.len() > 7 && x[0] == 0xff && x[1] & 0xf0 == 0xf0));
        assert_eq!(asc(48000, 2), [0x11, 0x90]);
    }
}
