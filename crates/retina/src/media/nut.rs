//! NUT, as FFmpeg writes and reads it, for one raw video stream: enough for the "decode one frame
//! to `-c:v rawvideo -f nut`, then ffprobe its pix_fmt" probe render engines use (HyperFrames
//! checks a VP9/VP8 source's alpha plane that way). Frames are coded with their own flags, a full
//! timestamp, their size and a header checksum; a syncpoint precedes each one (every raw frame is
//! a key frame).
//!
//! Written from the public NUT specification; FFmpeg's NUT muxer and demuxer were used as the
//! behaviour reference. This implementation is original.

use anyhow::{bail, Result};
use std::io::Write;

const ID: &[u8] = b"nut/multimedia container\0";
const MAIN: u64 = 0x4E4D_7A56_1F5F_04AD;
const STREAM: u64 = 0x4E53_1140_5BF2_F9DB;
const SYNC: u64 = 0x4E4B_E4AD_EECA_4569;

const FLAG_KEY: u64 = 1;
const FLAG_CODED_PTS: u64 = 8;
const FLAG_STREAM_ID: u64 = 16;
const FLAG_SIZE_MSB: u64 = 32;
const FLAG_CHECKSUM: u64 = 64;
const FLAG_CODED: u64 = 4096;
const MSB_PTS_SHIFT: u32 = 7;

/// CRC-32, polynomial 0x04C11DB7, MSB first, from 0 (FFmpeg's ff_crc04C11DB7_update).
fn crc(mut c: u32, data: &[u8]) -> u32 {
    for &b in data {
        c ^= (b as u32) << 24;
        for _ in 0..8 {
            c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
        }
    }
    c
}

fn put_v(out: &mut Vec<u8>, v: u64) {
    let mut n = 1;
    while n < 10 && v >> (7 * n) != 0 {
        n += 1;
    }
    for i in (0..n).rev() {
        let b = ((v >> (7 * i)) & 0x7f) as u8;
        out.push(if i > 0 { b | 0x80 } else { b });
    }
}

fn put_s(out: &mut Vec<u8>, v: i64) {
    put_v(out, if v > 0 { 2 * v as u64 - 1 } else { (-2 * v) as u64 });
}

fn put_vb(out: &mut Vec<u8>, b: &[u8]) {
    put_v(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// A packet: startcode, forward pointer (with a header checksum past 4096 bytes), the data and
/// its checksum.
fn packet(out: &mut Vec<u8>, startcode: u64, data: &[u8]) {
    let start = out.len();
    out.extend_from_slice(&startcode.to_be_bytes());
    put_v(out, data.len() as u64 + 4);
    if data.len() + 4 > 4096 {
        let c = crc(0, &out[start..]);
        out.extend_from_slice(&c.to_be_bytes());
    }
    out.extend_from_slice(data);
    out.extend_from_slice(&crc(0, data).to_be_bytes());
}

/// NUT's raw video fourcc for a pixel format (FFmpeg's ff_nut_video_tags / raw tags).
pub fn fourcc(pix: &str) -> Option<&'static [u8; 4]> {
    Some(match pix {
        "yuv420p" => b"I420",
        "gray" => b"Y800",
        "rgb24" => b"RGB\x18",
        "rgba" => b"RGBA",
        "yuva420p" => b"Y4\x0b\x08",
        _ => return None,
    })
}

pub fn pix_of_fourcc(t: &[u8]) -> Option<&'static str> {
    Some(match t {
        b"I420" | b"IYUV" | b"YV12" => "yuv420p",
        b"Y800" => "gray",
        b"RGB\x18" => "rgb24",
        b"RGBA" => "rgba",
        b"Y4\x0b\x08" => "yuva420p",
        _ => return None,
    })
}

pub struct NutWriter {
    out: Box<dyn Write + Send>,
    /// Bytes written, the syncpoints' positions and the largest timestamp (for the index).
    pos: u64,
    syncpoints: Vec<u64>,
    max_pts: u64,
}

const INDEX: u64 = 0x4E58_DD67_2F23_E64E;

impl NutWriter {
    /// A file with one raw video stream of `w`×`h` `pix` frames in time base `tb` (num, den).
    pub fn new(mut out: Box<dyn Write + Send>, w: u32, h: u32, pix: &str, tb: (u64, u64)) -> Result<Self> {
        let Some(tag) = fourcc(pix) else { bail!("nut: raw video in {pix} is not supported (yuv420p, gray, rgb24, rgba are)") };
        let mut b = ID.to_vec();
        let mut m = vec![];
        put_v(&mut m, 3); // version
        put_v(&mut m, 1); // streams
        put_v(&mut m, 65536); // max_distance
        put_v(&mut m, 1); // time bases
        put_v(&mut m, tb.0);
        put_v(&mut m, tb.1);
        // One run of frame codes (all but 'N'): each frame codes its own flags.
        put_v(&mut m, FLAG_CODED);
        put_v(&mut m, 6); // fields: pts, mul, stream, size, reserved, count
        put_s(&mut m, 0);
        put_v(&mut m, 1);
        put_v(&mut m, 0);
        put_v(&mut m, 0);
        put_v(&mut m, 0);
        put_v(&mut m, 255);
        put_v(&mut m, 0); // elision headers: only the empty one (header_count - 1)
        packet(&mut b, MAIN, &m);
        let mut s = vec![];
        put_v(&mut s, 0); // stream id
        put_v(&mut s, 0); // class: video
        put_vb(&mut s, tag);
        put_v(&mut s, 0); // time base id
        put_v(&mut s, MSB_PTS_SHIFT as u64);
        put_v(&mut s, 0); // max_pts_distance
        put_v(&mut s, 0); // decode delay
        put_v(&mut s, 0); // flags
        put_vb(&mut s, &[]); // codec data
        put_v(&mut s, w as u64);
        put_v(&mut s, h as u64);
        put_v(&mut s, 0); // sample aspect
        put_v(&mut s, 0);
        put_v(&mut s, 0); // colorspace type
        packet(&mut b, STREAM, &s);
        out.write_all(&b)?;
        Ok(NutWriter { out, pos: b.len() as u64, syncpoints: vec![], max_pts: 0 })
    }

    pub fn frame(&mut self, pts: i64, data: &[u8]) -> Result<()> {
        let pts = pts.max(0) as u64;
        let mut s = vec![];
        put_v(&mut s, pts); // global key pts (one time base)
        put_v(&mut s, 0); // back pointer
        let mut b = vec![];
        packet(&mut b, SYNC, &s);
        let head = b.len();
        b.push(0); // frame code 0
        put_v(&mut b, FLAG_KEY | FLAG_CODED_PTS | FLAG_STREAM_ID | FLAG_SIZE_MSB | FLAG_CHECKSUM);
        put_v(&mut b, 0); // stream
        put_v(&mut b, pts + (1 << MSB_PTS_SHIFT));
        put_v(&mut b, data.len() as u64);
        let c = crc(0, &b[head..]);
        b.extend_from_slice(&c.to_be_bytes());
        self.syncpoints.push(self.pos);
        self.max_pts = self.max_pts.max(pts);
        self.out.write_all(&b)?;
        self.out.write_all(data)?;
        self.pos += (b.len() + data.len()) as u64;
        Ok(())
    }

    /// The index FFmpeg writes at the end (and reads to learn the duration without a scan): the
    /// largest timestamp, the syncpoints, no key-frame list, and the index's own length last.
    pub fn finish(mut self) -> Result<()> {
        let mut p = vec![];
        put_v(&mut p, self.max_pts);
        put_v(&mut p, self.syncpoints.len() as u64);
        let mut prev = 0u64;
        for &sp in &self.syncpoints {
            put_v(&mut p, (sp >> 4) - (prev >> 4));
            prev = sp;
        }
        // One stream: every syncpoint "without a listed key frame" (type 1, flag 0, run of n).
        put_v(&mut p, 4 * self.syncpoints.len() as u64 + 1);
        let forw = p.len() as u64 + 8 + 4;
        let mut lv = vec![];
        put_v(&mut lv, forw);
        let total = 8 + lv.len() as u64 + forw + if forw > 4096 { 4 } else { 0 };
        p.extend_from_slice(&total.to_be_bytes());
        let mut b = vec![];
        packet(&mut b, INDEX, &p);
        self.out.write_all(&b)?;
        self.out.flush()?;
        Ok(())
    }
}

/// What ffprobe reports of a NUT file's first video stream.
pub struct NutInfo {
    pub width: u64,
    pub height: u64,
    pub pix_fmt: Option<&'static str>,
    pub fourcc: Vec<u8>,
    pub tb: (u64, u64),
}

struct R<'a> {
    b: &'a [u8],
    i: usize,
}

impl R<'_> {
    fn v(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for _ in 0..10 {
            let Some(&c) = self.b.get(self.i) else { bail!("nut: truncated") };
            self.i += 1;
            v = (v << 7) | (c & 0x7f) as u64;
            if c & 0x80 == 0 {
                return Ok(v);
            }
        }
        bail!("nut: bad number")
    }
    fn vb(&mut self) -> Result<Vec<u8>> {
        let n = self.v()? as usize;
        let s = self.b.get(self.i..self.i + n).ok_or_else(|| anyhow::anyhow!("nut: truncated"))?.to_vec();
        self.i += n;
        Ok(s)
    }
}

/// The NUT headers of `path` (None if it is not NUT).
pub fn probe(path: &std::path::Path) -> Result<Option<NutInfo>> {
    let b = std::fs::read(path)?;
    if !b.starts_with(ID) {
        return Ok(None);
    }
    let mut r = R { b: &b, i: ID.len() };
    let mut tbs = vec![];
    for _ in 0..16 {
        if r.i + 8 > b.len() {
            break;
        }
        let code = u64::from_be_bytes(b[r.i..r.i + 8].try_into().unwrap());
        r.i += 8;
        let size = r.v()? as usize;
        if size > 4096 {
            r.i += 4;
        }
        let end = r.i + size;
        if end > b.len() {
            bail!("nut: truncated header");
        }
        let mut p = R { b: &b[..end - 4], i: r.i };
        if code == MAIN {
            let _version = p.v()?;
            let _streams = p.v()?;
            let _max = p.v()?;
            for _ in 0..p.v()? {
                tbs.push((p.v()?, p.v()?));
            }
        } else if code == STREAM {
            let _id = p.v()?;
            let class = p.v()?;
            let tag = p.vb()?;
            let tbi = p.v()? as usize;
            let _shift = p.v()?;
            let _maxd = p.v()?;
            let _delay = p.v()?;
            let _flags = p.v()?;
            let _cd = p.vb()?;
            if class == 0 {
                let (w, h) = (p.v()?, p.v()?);
                return Ok(Some(NutInfo { width: w, height: h, pix_fmt: pix_of_fourcc(&tag), fourcc: tag, tb: tbs.get(tbi).copied().unwrap_or((1, 25)) }));
            }
        } else {
            break;
        }
        r.i = end;
    }
    bail!("nut: no video stream")
}

#[cfg(test)]
mod tests {
    #[test]
    fn yuva420p_fourcc_both_ways() {
        let t = fourcc("yuva420p").unwrap();
        assert_eq!(t, b"Y4\x0b\x08");
        assert_eq!(pix_of_fourcc(t), Some("yuva420p"));
    }

    use super::*;

    #[test]
    fn crc_zero_after_big_endian_checksum() {
        let mut d = b"hello nut".to_vec();
        let c = crc(0, &d);
        d.extend_from_slice(&c.to_be_bytes());
        assert_eq!(crc(0, &d), 0);
    }

    #[test]
    fn varints() {
        let mut o = vec![];
        put_v(&mut o, 300);
        assert_eq!(o, [0x82, 0x2c]);
        let mut r = R { b: &o, i: 0 };
        assert_eq!(r.v().unwrap(), 300);
    }

    #[test]
    fn roundtrip_headers() {
        let p = std::env::temp_dir().join(format!("retina-nut-{}.nut", std::process::id()));
        let mut w = NutWriter::new(Box::new(std::io::BufWriter::new(std::fs::File::create(&p).unwrap())), 8, 8, "yuv420p", (1, 25)).unwrap();
        w.frame(0, &[16u8; 96]).unwrap();
        w.finish().unwrap();
        let i = probe(&p).unwrap().unwrap();
        assert_eq!((i.width, i.height, i.pix_fmt), (8, 8, Some("yuv420p")));
        let _ = std::fs::remove_file(&p);
    }
}
