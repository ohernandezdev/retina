//! Audio files as FFmpeg writes them: WAV (pcm_u8/s16le/s24le/s32le/f32le/f64le, samples
//! converted as libswresample converts them), native FLAC (16-bit from 16-bit sources, else
//! 24-bit as FFmpeg's encoder picks for float input), Opus in Ogg (.opus/.ogg, libopus) and
//! AAC (ADTS .aac; the encoder lives in `aac.rs`).

use crate::media::audio::Pcm;
use crate::media::mux::{OutTrack, Src};
use anyhow::{anyhow, bail, Result};
use std::io::Write;
use std::path::Path;

/// PCM codecs of a WAV file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcmFmt {
    U8,
    S16,
    S24,
    S32,
    F32,
    F64,
}

impl PcmFmt {
    pub fn of_codec(name: &str) -> Option<PcmFmt> {
        Some(match name {
            "pcm_u8" => PcmFmt::U8,
            "pcm_s16le" => PcmFmt::S16,
            "pcm_s24le" => PcmFmt::S24,
            "pcm_s32le" => PcmFmt::S32,
            "pcm_f32le" => PcmFmt::F32,
            "pcm_f64le" => PcmFmt::F64,
            _ => return None,
        })
    }
    /// The sample format the codec takes (`-sample_fmt` must name it).
    pub fn sample_fmt(&self) -> &'static str {
        match self {
            PcmFmt::U8 => "u8",
            PcmFmt::S16 => "s16",
            PcmFmt::S24 | PcmFmt::S32 => "s32",
            PcmFmt::F32 => "flt",
            PcmFmt::F64 => "dbl",
        }
    }
    fn bits(&self) -> u16 {
        match self {
            PcmFmt::U8 => 8,
            PcmFmt::S16 => 16,
            PcmFmt::S24 => 24,
            PcmFmt::S32 | PcmFmt::F32 => 32,
            PcmFmt::F64 => 64,
        }
    }
    fn float(&self) -> bool {
        matches!(self, PcmFmt::F32 | PcmFmt::F64)
    }
}

/// The codec for `-sample_fmt` alone with WAV: only pcm_s16le's own format is accepted, as in
/// FFmpeg (its WAV muxer does not switch codecs for a sample format).
pub fn wav_codec(codec: Option<&str>, sample_fmt: Option<&str>) -> Result<PcmFmt> {
    let f = match codec {
        None => PcmFmt::S16,
        Some(c) => PcmFmt::of_codec(c)
            .ok_or_else(|| super::args::unsupported(format!("WAV output takes pcm_u8, pcm_s16le, pcm_s24le, pcm_s32le, pcm_f32le or pcm_f64le, not {c}")))?,
    };
    if let Some(sf) = sample_fmt {
        let sf = sf.trim_end_matches('p');
        if sf != f.sample_fmt() {
            bail!("Specified sample format {sf} is not supported by the {} encoder (it takes {})", codec.unwrap_or("pcm_s16le"), f.sample_fmt());
        }
    }
    Ok(f)
}

/// One sample as FFmpeg's converters write it.
fn put_sample(out: &mut Vec<u8>, x: f32, f: PcmFmt) {
    match f {
        PcmFmt::U8 => out.push(((x * 128.0).round_ties_even() as i32 + 0x80).clamp(0, 255) as u8),
        PcmFmt::S16 => out.extend_from_slice(&((x * 32768.0).round_ties_even().clamp(-32768.0, 32767.0) as i16).to_le_bytes()),
        PcmFmt::S24 => {
            let v = s32(x) >> 8;
            out.extend_from_slice(&v.to_le_bytes()[..3]);
        }
        PcmFmt::S32 => out.extend_from_slice(&s32(x).to_le_bytes()),
        PcmFmt::F32 => out.extend_from_slice(&x.to_le_bytes()),
        PcmFmt::F64 => out.extend_from_slice(&(x as f64).to_le_bytes()),
    }
}

/// float -> s32 as swr: llrintf(x * 2^31), clipped.
fn s32(x: f32) -> i32 {
    ((x as f64 * 2147483648.0).round_ties_even()).clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

/// The samples of a headerless PCM format (`-f s16le`).
pub fn raw_pcm(format: &str) -> Option<PcmFmt> {
    Some(match format {
        "u8" => PcmFmt::U8,
        "s16le" => PcmFmt::S16,
        "s24le" => PcmFmt::S24,
        "s32le" => PcmFmt::S32,
        "f32le" => PcmFmt::F32,
        "f64le" => PcmFmt::F64,
        _ => return None,
    })
}

/// The samples alone, in `f`.
pub fn write_raw(p: &Pcm, out: &mut dyn std::io::Write, f: PcmFmt) -> Result<()> {
    let mut b = Vec::with_capacity(1 << 20);
    for part in p.samples.chunks(1 << 17) {
        b.clear();
        part.iter().for_each(|&x| put_sample(&mut b, x, f));
        out.write_all(&b)?;
    }
    Ok(out.flush()?)
}

/// A WAV file with FFmpeg's header choices: WAVE_FORMAT_EXTENSIBLE above two channels, above
/// 48 kHz or for 24/32-bit integers; IEEE float (format 3) with an 18-byte fmt chunk for float
/// mono or stereo up to 48 kHz; plain PCM otherwise.
/// `tags`: written as a `LIST INFO` chunk, for the keys it has.
pub fn write_wav(p: &Pcm, path: &Path, f: PcmFmt, tags: &[(String, String)]) -> Result<u64> {
    let c = p.channels.max(1) as u16;
    let bits = f.bits();
    let block = c * bits / 8;
    if p.samples.len() as u64 * (bits as u64 / 8) > u32::MAX as u64 - 64 {
        bail!("{}: a WAV file holds at most 4 GB of samples; write .flac (or cut the audio)", path.display());
    }
    let mut data = Vec::with_capacity(p.samples.len() * bits as usize / 8);
    for &x in &p.samples {
        put_sample(&mut data, x, f);
    }
    let ext = c > 2 || p.rate > 48_000 || matches!(f, PcmFmt::S24 | PcmFmt::S32);
    let mut h = Vec::with_capacity(80);
    let fmt_len: u32 = if ext {
        40
    } else if f.float() {
        18
    } else {
        16
    };
    let info = crate::media::tags::riff_info(tags);
    let riff_len = 4 + 8 + fmt_len + 8 + info.len() as u32 + data.len() as u32;
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&riff_len.to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&fmt_len.to_le_bytes());
    let tag: u16 = if ext {
        0xfffe
    } else if f.float() {
        3
    } else {
        1
    };
    h.extend_from_slice(&tag.to_le_bytes());
    h.extend_from_slice(&c.to_le_bytes());
    h.extend_from_slice(&p.rate.to_le_bytes());
    h.extend_from_slice(&(p.rate * block as u32).to_le_bytes());
    h.extend_from_slice(&block.to_le_bytes());
    h.extend_from_slice(&bits.to_le_bytes());
    if !ext && f.float() {
        h.extend_from_slice(&0u16.to_le_bytes());
    }
    if ext {
        h.extend_from_slice(&22u16.to_le_bytes());
        h.extend_from_slice(&bits.to_le_bytes());
        let mask = super::filters::swr::default_mask(c as usize) as u32;
        h.extend_from_slice(&mask.to_le_bytes());
        // KSDATAFORMAT_SUBTYPE_PCM / _IEEE_FLOAT
        h.extend_from_slice(&(if f.float() { 3u32 } else { 1u32 }).to_le_bytes());
        h.extend_from_slice(&[0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
    }
    h.extend_from_slice(&info);
    h.extend_from_slice(b"data");
    h.extend_from_slice(&(data.len() as u32).to_le_bytes());
    let mut w = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| anyhow!("{}: {e}", path.display()))?);
    w.write_all(&h)?;
    w.write_all(&data)?;
    w.flush()?;
    Ok((h.len() + data.len()) as u64)
}

fn mem(t: &OutTrack) -> impl Iterator<Item = &[u8]> {
    t.samples.iter().filter_map(|s| match &s.src {
        Src::Mem(v) => Some(&v[..]),
        Src::File(..) => None,
    })
}

/// The body of a child box `name` of a sample entry.
fn child<'a>(entry: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    let i = entry.windows(4).position(|w| w == name)?;
    let size = u32::from_be_bytes(entry.get(i - 4..i)?.try_into().ok()?) as usize;
    entry.get(i + 4..i - 4 + size)
}

/// A native FLAC file: `fLaC`, the STREAMINFO block, the frames.
/// `tags`: written as a Vorbis comment block.
pub fn write_flac(p: &Pcm, path: &Path, bits: u32, tags: &[(String, String)]) -> Result<u64> {
    let ints = crate::media::flac::quantize(&p.samples, bits);
    let t = crate::media::flac::track(&ints, p.channels, p.rate, bits, crate::media::mux::ticks(p.duration_s()))?;
    let dfla = child(&t.entry, b"dfLa").ok_or_else(|| anyhow!("FLAC encoder: no STREAMINFO"))?;
    let mut w = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| anyhow!("{}: {e}", path.display()))?);
    let mut n = 0u64;
    w.write_all(b"fLaC")?;
    // dfLa is a full box: version and flags first, then the metadata blocks.
    let mut blocks = dfla[4..].to_vec();
    if !tags.is_empty() {
        let c = crate::media::tags::vorbis(concat!("retina ", env!("CARGO_PKG_VERSION")), &[], tags);
        if c.len() > 0xFF_FFFF {
            bail!("{}: the tags are larger than a FLAC block", path.display());
        }
        // STREAMINFO is no longer the last block (the header's first bit).
        blocks[0] &= 0x7F;
        blocks.push(0x84);
        blocks.extend(&(c.len() as u32).to_be_bytes()[1..]);
        blocks.extend(c);
    }
    w.write_all(&blocks)?;
    n += 4 + blocks.len() as u64;
    for f in mem(&t) {
        w.write_all(f)?;
        n += f.len() as u64;
    }
    w.flush()?;
    Ok(n)
}

// ------------------------------------------------------------------ Ogg

fn ogg_crc(data: &[u8]) -> u32 {
    static T: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = T.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut r = (i as u32) << 24;
            for _ in 0..8 {
                r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04c1_1db7 } else { r << 1 };
            }
            *e = r;
        }
        t
    });
    let mut crc = 0u32;
    for &b in data {
        crc = (crc << 8) ^ t[((crc >> 24) as u8 ^ b) as usize];
    }
    crc
}

struct Ogg<W: Write> {
    w: W,
    serial: u32,
    seq: u32,
    bytes: u64,
}

impl<W: Write> Ogg<W> {
    /// One page holding whole packets (each under 64 KiB).
    fn page(&mut self, packets: &[&[u8]], granule: i64, flags: u8) -> Result<()> {
        let mut lacing = vec![];
        for p in packets {
            let mut n = p.len();
            while n >= 255 {
                lacing.push(255u8);
                n -= 255;
            }
            lacing.push(n as u8);
        }
        if lacing.len() > 255 {
            bail!("Ogg page with too many segments");
        }
        let mut pg = Vec::with_capacity(27 + lacing.len() + packets.iter().map(|p| p.len()).sum::<usize>());
        pg.extend_from_slice(b"OggS");
        pg.push(0);
        pg.push(flags);
        pg.extend_from_slice(&granule.to_le_bytes());
        pg.extend_from_slice(&self.serial.to_le_bytes());
        pg.extend_from_slice(&self.seq.to_le_bytes());
        pg.extend_from_slice(&[0; 4]);
        pg.push(lacing.len() as u8);
        pg.extend_from_slice(&lacing);
        for p in packets {
            pg.extend_from_slice(p);
        }
        let crc = ogg_crc(&pg);
        pg[22..26].copy_from_slice(&crc.to_le_bytes());
        self.w.write_all(&pg)?;
        self.seq += 1;
        self.bytes += pg.len() as u64;
        Ok(())
    }
}

/// Opus (libopus, 20 ms frames) in an Ogg file: OpusHead, OpusTags, then pages of about one
/// second; the last granule position cuts the padding.
pub fn write_ogg_opus(p: &Pcm, path: &Path, bitrate: i32, o: &crate::media::audio::OpusOpts, comments: &[(String, String)]) -> Result<u64> {
    let p48 = if p.rate == 48_000 {
        std::borrow::Cow::Borrowed(p)
    } else {
        // libopus takes 48 kHz: resample as swr would.
        let mut rs = super::filters::swr::Resampler::new(p.rate, 48_000, p.channels.max(1), super::filters::swr::Tuning::default())?;
        let mut out = vec![];
        rs.push(&p.samples, &mut out);
        rs.flush(&mut out);
        std::borrow::Cow::Owned(Pcm { rate: 48_000, channels: p.channels, channel_mask: p.channel_mask, samples: out, codec: p.codec.clone() })
    };
    if p48.channels > 2 {
        return Err(super::args::unsupported("Opus output holds one or two channels: add -ac 2"));
    }
    let t = crate::media::audio::opus_track_with(&p48, bitrate, o)?;
    let dops = child(&t.entry, b"dOps").ok_or_else(|| anyhow!("Opus encoder: no header"))?;
    let preskip = u16::from_be_bytes([dops[2], dops[3]]);
    let ch = p48.channels.max(1) as u8;
    let total = p48.frames() as i64;
    let mut head = b"OpusHead".to_vec();
    head.push(1);
    head.push(ch);
    head.extend_from_slice(&preskip.to_le_bytes());
    head.extend_from_slice(&p.rate.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    let mut tags = b"OpusTags".to_vec();
    tags.extend(crate::media::tags::vorbis("Lavf62.3.100", &[("encoder", "Lavc62.11.100 libopus")], comments));
    if tags.len() > 65_000 {
        return Err(super::args::unsupported("tags of more than 65,000 bytes in an Ogg file are not supported"));
    }
    let f = std::fs::File::create(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    let mut o = Ogg { w: std::io::BufWriter::new(f), serial: 0x5245_5449, seq: 0, bytes: 0 };
    o.page(&[&head], 0, 0x02)?;
    o.page(&[&tags], 0, 0)?;
    let packets: Vec<(&[u8], u32)> = t.samples.iter().zip(mem(&t)).map(|(s, d)| (d, s.duration)).collect();
    let end = preskip as i64 + total;
    let mut granule = 0i64;
    let mut i = 0;
    while i < packets.len() {
        // About one second (50 packets of 20 ms) a page.
        let j = (i + 50).min(packets.len());
        let mut lens = 0usize;
        let mut k = i;
        while k < j && lens + packets[k].0.len() / 255 < 255 {
            lens += packets[k].0.len() / 255 + 1;
            k += 1;
        }
        let k = k.max(i + 1);
        for pk in &packets[i..k] {
            granule += pk.1 as i64;
        }
        let last = k == packets.len();
        let g = if last { end } else { granule.min(end) };
        let ps: Vec<&[u8]> = packets[i..k].iter().map(|p| p.0).collect();
        o.page(&ps, g, if last { 0x04 } else { 0 })?;
        i = k;
    }
    o.w.flush()?;
    Ok(o.bytes)
}
