//! Matroska / WebM writer: one video track (VP8, VP9 or H.264) and an optional Opus or AAC track,
//! millisecond timestamps (FFmpeg's), clusters that start on video key frames, cues for every
//! cluster, and the segment's duration. Written in one pass into memory, then to the file.

use anyhow::{bail, Result};
use std::path::Path;

pub enum VCodec {
    Vp8,
    Vp9,
    /// H.264 with its `avcC` record (length-prefixed NAL units in the blocks).
    H264(Vec<u8>),
}

pub struct VTrack {
    pub codec: VCodec,
    pub width: u32,
    pub height: u32,
    /// How the picture is shown when its pixels are not square: its display aspect ratio in
    /// Matroska, its size in pixels in WebM.
    pub display: Option<(u32, u32)>,
    /// Colour: (matrix, full range) as ISO/IEC 23091-2.
    pub color: Option<(u32, bool)>,
    /// Frame duration in ns (DefaultDuration), when constant.
    pub default_ns: Option<u64>,
    /// VP8/VP9 with an alpha plane: AlphaMode 1, the alpha frames in BlockAdditions (ID 1).
    pub alpha: bool,
    /// Primaries and transfer (ISO/IEC 23091-2) when they are not the matrix's own.
    pub prim_trc: (Option<u8>, Option<u8>),
    pub tags: StreamTags,
}

pub struct ATrack {
    pub channels: u16,
    pub rate: u32,
    /// Opus pre-skip in samples at 48 kHz.
    pub preskip: u16,
    /// AAC (Matroska only): the AudioSpecificConfig. `preskip` is then the priming in samples
    /// at `rate`, written as CodecDelay (FFmpeg's layout: the first block starts before 0).
    pub aac: Option<Vec<u8>>,
    pub tags: StreamTags,
}

/// A track's own tags: `-metadata:s`, or the source's.
#[derive(Clone, Debug, Default)]
pub struct StreamTags {
    /// ISO 639-2; `und` when unknown.
    pub language: Option<String>,
    pub title: Option<String>,
    /// Other keys, written as a `Tag` of the track.
    pub other: Vec<(String, String)>,
}

impl StreamTags {
    /// The elements of the track entry: Language (an absent one means English) and Name.
    fn entry(&self) -> Vec<u8> {
        let mut v = string(0x22B59C, self.language.as_deref().unwrap_or("und"));
        if let Some(t) = &self.title {
            v.extend(string(0x536E, t));
        }
        v
    }
}

/// A block: track (1 video, 2 audio), time in ms, key, data.
pub struct Block {
    pub track: u8,
    pub ms: i64,
    pub key: bool,
    pub data: Vec<u8>,
    /// Nanoseconds of decoded sound to drop at the end of this block (Opus end padding).
    pub discard_ns: i64,
    /// BlockAdditional with BlockAddID 1 (VP8/VP9 alpha: the alpha plane's own frame).
    pub additional: Option<Vec<u8>>,
}

fn vint_size(n: u64) -> Vec<u8> {
    // The smallest EBML length that holds n (all-ones is reserved).
    for len in 1..=8u32 {
        if n < (1u64 << (7 * len)) - 1 {
            let mut v = vec![0u8; len as usize];
            let x = n | (1u64 << (7 * len));
            for (i, b) in v.iter_mut().enumerate() {
                *b = (x >> (8 * (len as usize - 1 - i))) as u8;
            }
            return v;
        }
    }
    unreachable!()
}

fn el(id: u32, body: &[u8]) -> Vec<u8> {
    let mut v = vec![];
    let ib = id.to_be_bytes();
    let skip = ib.iter().take_while(|&&b| b == 0).count();
    v.extend_from_slice(&ib[skip..]);
    v.extend_from_slice(&vint_size(body.len() as u64));
    v.extend_from_slice(body);
    v
}

fn uint(id: u32, x: u64) -> Vec<u8> {
    let b = x.to_be_bytes();
    let skip = b.iter().take_while(|&&c| c == 0).count().min(7);
    el(id, &b[skip..])
}

/// A signed integer's body: the fewest big-endian bytes that keep its sign.
fn signed(x: i64) -> Vec<u8> {
    let b = x.to_be_bytes();
    let mut i = 0;
    while i < 7 && ((b[i] == 0 && b[i + 1] & 0x80 == 0) || (b[i] == 0xFF && b[i + 1] & 0x80 != 0)) {
        i += 1;
    }
    b[i..].to_vec()
}

fn float(id: u32, x: f64) -> Vec<u8> {
    el(id, &x.to_be_bytes())
}

fn string(id: u32, s: &str) -> Vec<u8> {
    el(id, s.as_bytes())
}

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

/// The `avcC` record from an SPS and a PPS.
pub fn avcc(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut v = vec![1, sps.get(1).copied().unwrap_or(66), sps.get(2).copied().unwrap_or(0), sps.get(3).copied().unwrap_or(30), 0xff, 0xe1];
    v.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    v.extend_from_slice(sps);
    v.push(1);
    v.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    v.extend_from_slice(pps);
    v
}

/// Write the file. `webm`: DocType webm (VP8/VP9 + Opus only) or matroska.
/// `metadata`: (key, value) global tags. Blocks may come in any order; they are sorted.
pub fn write(path: &Path, webm: bool, v: Option<&VTrack>, a: Option<&ATrack>, mut blocks: Vec<Block>, metadata: &[(String, String)]) -> Result<u64> {
    if webm && matches!(v.map(|v| &v.codec), Some(VCodec::H264(_))) {
        bail!("WebM holds VP8/VP9 video only");
    }
    blocks.sort_by_key(|b| (b.ms, b.track));
    let duration_ms = blocks.iter().map(|b| b.ms).max().unwrap_or(0).max(0) as f64 + v.and_then(|v| v.default_ns).map(|ns| ns as f64 / 1e6).unwrap_or(0.0);
    let header = el(
        0x1A45DFA3,
        &cat(&[
            uint(0x4286, 1),
            uint(0x42F7, 1),
            uint(0x42F2, 4),
            uint(0x42F3, 8),
            string(0x4282, if webm { "webm" } else { "matroska" }),
            uint(0x4287, 4),
            uint(0x4285, 2),
        ]),
    );
    let app = format!("retina {}", env!("CARGO_PKG_VERSION"));
    // The title goes in Info (where FFmpeg writes and reads it), other keys in Tags.
    let title = metadata.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("title")).map(|(_, v)| v.as_str());
    let mut info_parts = vec![uint(0x2AD7B1, 1_000_000), string(0x4D80, &app), string(0x5741, &app), float(0x4489, duration_ms)];
    if let Some(t) = title {
        info_parts.push(string(0x7BA9, t));
    }
    // DateUTC, in nanoseconds since 2001.
    if let Some(t) = metadata.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("creation_time")).and_then(|t| super::tags::parse_date(&t.1)) {
        info_parts.push(el(0x4461, &(t - super::tags::MKV_EPOCH).saturating_mul(1_000_000_000).to_be_bytes()));
    }
    let info = el(0x1549A966, &cat(&info_parts));
    let metadata: Vec<&(String, String)> =
        metadata.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("title") && !k.eq_ignore_ascii_case("creation_time")).collect();
    let mut entries = vec![];
    if let Some(v) = v {
        let (cid, private) = match &v.codec {
            VCodec::Vp8 => ("V_VP8", None),
            VCodec::Vp9 => ("V_VP9", None),
            VCodec::H264(c) => ("V_MPEG4/ISO/AVC", Some(c.clone())),
        };
        let mut video = vec![uint(0xB0, v.width as u64), uint(0xBA, v.height as u64)];
        if v.alpha {
            video.push(uint(0x53C0, 1));
        }
        if let Some((dw, dh)) = v.display {
            video.push(uint(0x54B0, dw as u64));
            video.push(uint(0x54BA, dh as u64));
            if !webm {
                video.push(uint(0x54B2, 3)); // DisplayUnit: an aspect ratio (WebM has pixels only)
            }
        }
        if let Some((m, full)) = v.color {
            let (prim, trc) = match m {
                1 => (1, 1),
                9 | 10 => (9, 14),
                5 => (5, 6),
                _ => (6, 6),
            };
            let (prim, trc) = (v.prim_trc.0.map_or(prim, u64::from), v.prim_trc.1.map_or(trc, u64::from));
            video.push(el(0x55B0, &cat(&[uint(0x55B1, m as u64), uint(0x55B9, if full { 2 } else { 1 }), uint(0x55BA, trc), uint(0x55BB, prim)])));
        }
        let mut t = vec![uint(0xD7, 1), uint(0x73C5, 1), uint(0x83, 1), uint(0x9C, 0), string(0x86, cid)];
        t.push(v.tags.entry());
        if v.alpha {
            t.push(uint(0x55EE, 1)); // MaxBlockAdditionID
        }
        if let Some(ns) = v.default_ns {
            t.push(uint(0x23E383, ns));
        }
        if let Some(p) = private {
            t.push(el(0x63A2, &p));
        }
        t.push(el(0xE0, &cat(&video)));
        entries.push(el(0xAE, &cat(&t)));
    }
    if let Some(a) = a {
        let t = if let Some(asc) = &a.aac {
            let delay_ns = a.preskip as u64 * 1_000_000_000 / a.rate.max(1) as u64;
            cat(&[
                uint(0xD7, 2),
                uint(0x73C5, 2),
                uint(0x83, 2),
                uint(0x9C, 0),
                a.tags.entry(),
                string(0x86, "A_AAC"),
                uint(0x56AA, delay_ns),
                el(0x63A2, asc),
                el(0xE1, &cat(&[float(0xB5, a.rate as f64), uint(0x9F, a.channels as u64)])),
            ])
        } else {
            let mut head = b"OpusHead".to_vec();
            head.push(1);
            head.push(a.channels as u8);
            head.extend_from_slice(&a.preskip.to_le_bytes());
            head.extend_from_slice(&a.rate.to_le_bytes());
            head.extend_from_slice(&0u16.to_le_bytes());
            head.push(0);
            let delay_ns = a.preskip as u64 * 1_000_000_000 / 48_000;
            cat(&[
                uint(0xD7, 2),
                uint(0x73C5, 2),
                uint(0x83, 2),
                uint(0x9C, 0),
                a.tags.entry(),
                string(0x86, "A_OPUS"),
                uint(0x56AA, delay_ns),
                uint(0x56BB, 80_000_000),
                el(0x63A2, &head),
                el(0xE1, &cat(&[float(0xB5, 48_000.0), uint(0x9F, a.channels as u64)])),
            ])
        };
        entries.push(el(0xAE, &t));
    }
    if super::mux::audio_first() {
        entries.reverse();
    }
    let tracks = el(0x1654AE6B, &cat(&entries));
    let simple = |m: &mut dyn Iterator<Item = (&str, &str)>| {
        cat(&m.map(|(k, v)| el(0x67C8, &cat(&[string(0x45A3, &k.to_ascii_uppercase()), string(0x4487, v)]))).collect::<Vec<_>>())
    };
    let mut tag = vec![];
    if !metadata.is_empty() {
        tag.push(el(0x7373, &cat(&[el(0x63C0, &[]), simple(&mut metadata.iter().map(|(k, v)| (k.as_str(), v.as_str())))])));
    }
    for (uid, g) in [(1, v.map(|v| &v.tags)), (2, a.map(|a| &a.tags))] {
        if let Some(g) = g.filter(|g| !g.other.is_empty()) {
            tag.push(el(0x7373, &cat(&[el(0x63C0, &uint(0x63C5, uid)), simple(&mut g.other.iter().map(|(k, v)| (k.as_str(), v.as_str())))])));
        }
    }
    let tags = if tag.is_empty() { vec![] } else { el(0x1254C367, &cat(&tag)) };
    // Clusters: a new one on each video key frame, or every 5 s / 5 MB.
    let has_video = v.is_some();
    // (start ms, body, cued): a cluster gets a cue point when it starts on a video key frame
    // (or always, without video), so a seek through the cues lands where decoding can start.
    let mut clusters: Vec<(i64, Vec<u8>, bool)> = vec![];
    let mut cur: Option<(i64, Vec<u8>, bool)> = None;
    let mut last_video_ms: Option<i64> = None;
    for b in &blocks {
        let start_new = match &cur {
            None => true,
            Some((t0, body, _)) => (has_video && b.track == 1 && b.key) || b.ms - t0 > 5000 || body.len() > 5 << 20,
        };
        if start_new {
            if let Some(c) = cur.take() {
                clusters.push(c);
            }
            cur = Some((b.ms.max(0), uint(0xE7, b.ms.max(0) as u64), !has_video || (b.track == 1 && b.key)));
        }
        let (t0, body, _) = cur.as_mut().unwrap();
        let rel = b.ms - *t0;
        let mut sb = vec![0x80 | b.track];
        sb.extend_from_slice(&(rel as i16).to_be_bytes());
        if let Some(add) = &b.additional {
            // A BlockGroup: the Block, its BlockAdditions, and for a non-key frame a
            // ReferenceBlock (FFmpeg's layout for VP8/VP9 with alpha).
            sb.push(0);
            sb.extend_from_slice(&b.data);
            let more = el(0xA6, &cat(&[uint(0xEE, 1), el(0xA5, add)]));
            let mut g = vec![el(0xA1, &sb), el(0x75A1, &more)];
            if !b.key {
                if let Some(prev) = last_video_ms {
                    g.push(el(0xFB, &signed(prev - b.ms)));
                }
            }
            body.extend_from_slice(&el(0xA0, &cat(&g)));
            if b.track == 1 {
                last_video_ms = Some(b.ms);
            }
            continue;
        }
        if b.track == 1 {
            last_video_ms = Some(b.ms);
        }
        if b.discard_ns != 0 {
            // A BlockGroup: the Block (no key flag in its header) and its DiscardPadding.
            sb.push(0);
            sb.extend_from_slice(&b.data);
            let pad = el(0x75A2, &signed(b.discard_ns));
            body.extend_from_slice(&el(0xA0, &cat(&[el(0xA1, &sb), pad])));
            continue;
        }
        sb.push(if b.key { 0x80 } else { 0 });
        sb.extend_from_slice(&b.data);
        body.extend_from_slice(&el(0xA3, &sb));
    }
    if let Some(c) = cur.take() {
        clusters.push(c);
    }
    // Segment layout: SeekHead, Info, Tracks, Tags, Clusters, Cues. Seek positions are
    // written on 8 bytes, so the seek head's size does not depend on them.
    let seek = |id: u32, p: u64| el(0x4DBB, &cat(&[el(0x53AB, &id.to_be_bytes()), el(0x53AC, &p.to_be_bytes())]));
    let ids: Vec<u32> = if tags.is_empty() { vec![0x1549A966, 0x1654AE6B, 0x1C53BB6B] } else { vec![0x1549A966, 0x1654AE6B, 0x1254C367, 0x1C53BB6B] };
    let sh_len = el(0x114D9B74, &cat(&ids.iter().map(|&i| seek(i, 0)).collect::<Vec<_>>())).len();
    let pos_info = sh_len as u64;
    let pos_tracks = pos_info + info.len() as u64;
    let pos_tags = pos_tracks + tracks.len() as u64;
    let mut pos = pos_tags + tags.len() as u64;
    let mut cue_points = vec![];
    let mut cluster_bytes = vec![];
    for (t0, body, cued) in &clusters {
        let c = el(0x1F43B675, body);
        if *cued {
            cue_points.push(el(0xBB, &cat(&[uint(0xB3, (*t0).max(0) as u64), el(0xB7, &cat(&[uint(0xF7, if has_video { 1 } else { 2 }), uint(0xF1, pos)]))])));
        }
        pos += c.len() as u64;
        cluster_bytes.push(c);
    }
    let cues = el(0x1C53BB6B, &cat(&cue_points));
    let pos_cues = pos;
    let seekhead = el(
        0x114D9B74,
        &cat(&ids
            .iter()
            .map(|&i| {
                let p = match i {
                    0x1549A966 => pos_info,
                    0x1654AE6B => pos_tracks,
                    0x1254C367 => pos_tags,
                    _ => pos_cues,
                };
                seek(i, p)
            })
            .collect::<Vec<_>>()),
    );
    debug_assert_eq!(seekhead.len(), sh_len);
    let mut seg_body = Vec::with_capacity(pos as usize + cues.len());
    seg_body.extend_from_slice(&seekhead);
    seg_body.extend_from_slice(&info);
    seg_body.extend_from_slice(&tracks);
    seg_body.extend_from_slice(&tags);
    for c in &cluster_bytes {
        seg_body.extend_from_slice(c);
    }
    seg_body.extend_from_slice(&cues);
    let mut file = header;
    file.extend_from_slice(&el(0x18538067, &seg_body));
    std::fs::write(path, &file)?;
    Ok(file.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vints() {
        assert_eq!(vint_size(0), vec![0x80]);
        assert_eq!(vint_size(126), vec![0xFE]);
        assert_eq!(vint_size(127), vec![0x40, 0x7F]);
        assert_eq!(uint(0x83, 1), vec![0x83, 0x81, 1]);
        assert_eq!(signed(13_500_000), vec![0x00, 0xCD, 0xFE, 0x60]);
        assert_eq!(signed(-1), vec![0xFF]);
        assert_eq!(signed(127), vec![0x7F]);
    }
    #[test]
    fn writes_a_parseable_file() {
        let d = std::env::temp_dir().join(format!("retina-mkvmux-{}.webm", std::process::id()));
        let v = VTrack {
            codec: VCodec::Vp9,
            width: 64,
            height: 48,
            display: None,
            color: None,
            default_ns: Some(40_000_000),
            alpha: false,
            prim_trc: (None, None),
            tags: StreamTags::default(),
        };
        let blocks =
            (0..5).map(|i| Block { track: 1, ms: i * 40, key: i == 0, data: vec![0x82, 0x49, 0x83, i as u8], discard_ns: 0, additional: None }).collect();
        let n = write(&d, true, Some(&v), None, blocks, &[("title".into(), "x".into())]).unwrap();
        let bytes = std::fs::read(&d).unwrap();
        assert_eq!(bytes.len() as u64, n);
        assert!(super::super::mkv::is_ebml(&bytes));
        let _ = std::fs::remove_file(&d);
    }
}
