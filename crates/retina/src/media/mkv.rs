//! Matroska / WebM demuxer: tracks and the byte position of every frame, read with positional
//! reads like the MP4 demuxer, into the same [`Track`] / [`Sample`] model.
//!
//! Handles what real recordings contain: unknown-size segments and clusters (MediaRecorder,
//! live captures), no cues, `SimpleBlock` and `BlockGroup`, Xiph / EBML / fixed lacing, and
//! files that end in the middle of a cluster (the last frame is kept with its declared size,
//! so decoding stops there and `qa` reports it). MP4 sample entries are synthesised for the
//! codecs MP4 can carry, so the packet-copy commands (`trim`, `concat`, `mux`) accept WebM.

use super::mp4::{bounded_ratio, Edit, Entry, Kind, NativeClock, Sample, Track, Unsupported};
use super::mux;
use anyhow::{bail, Result};
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

const EBML: u32 = 0x1A45DFA3;
const DOC_TYPE: u32 = 0x4282;
const SEGMENT: u32 = 0x18538067;
const INFO: u32 = 0x1549A966;
const TIMESTAMP_SCALE: u32 = 0x2AD7B1;
const DURATION: u32 = 0x4489;
const TRACKS: u32 = 0x1654AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const CLUSTER: u32 = 0x1F43B675;
const CLUSTER_TIMESTAMP: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const BLOCK_ADDITIONS: u32 = 0x75A1;
const BLOCK_MORE: u32 = 0xA6;
const BLOCK_ADD_ID: u32 = 0xEE;
const BLOCK_ADDITIONAL: u32 = 0xA5;
const BLOCK_DURATION: u32 = 0x9B;
const REFERENCE_BLOCK: u32 = 0xFB;
const DISCARD_PADDING: u32 = 0x75A2;
/// Elements that may appear inside a cluster (an unknown-size cluster ends at anything else).
const CLUSTER_CHILDREN: [u32; 8] = [CLUSTER_TIMESTAMP, SIMPLE_BLOCK, BLOCK_GROUP, 0xA7, 0xAB, 0x5854, 0xAF, 0xBF];

/// Is this the start of an EBML (Matroska / WebM) file?
pub fn is_ebml(h: &[u8]) -> bool {
    h.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
}

/// A positional reader with a small read-ahead window (4 KiB).
struct Rd<'a> {
    f: &'a File,
    size: u64,
    at: u64,
    buf: Vec<u8>,
    /// The first element whose size is impossible for its type, as (what, byte, size). The
    /// readers return a neutral value and `parse` turns this into an error.
    bad: Option<(&'static str, u64, u64)>,
    /// Frames indexed so far, all tracks. Every frame holds at least one byte of the file, so
    /// this never exceeds the file size: a block cannot turn a few bytes into many frames.
    frames: u64,
}

/// TimestampScale bounds, in nanoseconds per tick. WebM uses 1,000,000 (1 ms); anything above
/// one second per tick is not a real file and makes every timestamp overflow.
const MAX_TIMESTAMP_SCALE: u64 = 1_000_000_000;
/// Track entries a file may declare (real files have a handful). Each block names its track
/// by number, found through an index, never a scan of the entries.
const MAX_TRACKS: usize = 256;
/// Child elements read from one metadata or block container (`EBML`, `Info`, `Tracks`,
/// `TrackEntry`, `BlockGroup`, ...). Bounds heap allocation before element-specific caps run.
const MAX_CHILDREN: usize = 4096;

impl Rd<'_> {
    /// Up to `n` bytes at `pos` (fewer at the end of the file).
    fn get(&mut self, pos: u64, n: usize) -> &[u8] {
        if pos >= self.size {
            return &[];
        }
        let n = n.min((self.size - pos) as usize);
        if pos < self.at || pos + n as u64 > self.at + self.buf.len() as u64 {
            // Small windows: the index needs element headers only, and a block's data (often
            // larger than a window) is skipped, not read.
            let want = n.max(4096).min((self.size - pos) as usize);
            self.buf.resize(want, 0);
            let mut got = 0;
            while got < want {
                match super::read_at(self.f, &mut self.buf[got..], pos + got as u64) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => got += k,
                }
            }
            self.buf.truncate(got);
            self.at = pos;
        }
        let a = (pos - self.at) as usize;
        let b = (a + n).min(self.buf.len());
        &self.buf[a..b]
    }

    /// Element header at `pos`: (id, size or `None` when unknown, header length).
    fn header(&mut self, pos: u64) -> Option<(u32, Option<u64>, u64)> {
        let h = self.get(pos, 12).to_vec();
        let (id, il) = vint(&h, true)?;
        if il > 4 {
            return None;
        }
        let (size, sl) = vint(h.get(il..)?, false)?;
        let unknown = size == (1u64 << (7 * sl)) - 1;
        Some((id as u32, if unknown { None } else { Some(size) }, (il + sl) as u64))
    }

    fn flag(&mut self, what: &'static str, pos: u64, len: u64) {
        self.bad.get_or_insert((what, pos, len));
    }

    /// An unsigned integer element: 0 to 8 bytes. A longer one is flagged, not truncated.
    fn uint(&mut self, pos: u64, len: u64) -> u64 {
        if len > 8 {
            self.flag("unsigned integer", pos, len);
            return 0;
        }
        self.get(pos, len as usize).iter().fold(0u64, |a, &b| (a << 8) | b as u64)
    }

    /// A float element: 0, 4 or 8 bytes. Any other size is flagged and nothing is read.
    fn float(&mut self, pos: u64, len: u64) -> f64 {
        if !matches!(len, 0 | 4 | 8) {
            self.flag("float", pos, len);
            return 0.0;
        }
        let b = self.get(pos, len as usize).to_vec();
        match b.len() {
            4 => f32::from_be_bytes(b[..4].try_into().unwrap()) as f64,
            8 => f64::from_be_bytes(b[..8].try_into().unwrap()),
            _ => 0.0,
        }
    }

    /// Fail on the first malformed element seen so far.
    fn check(&mut self, path: &Path) -> Result<()> {
        match self.bad.take() {
            Some((what, pos, len)) => bail!("{}: a {len}-byte {what} element at byte {pos}: the file is damaged", path.display()),
            None => Ok(()),
        }
    }

    fn bytes(&mut self, pos: u64, len: u64) -> Vec<u8> {
        self.get(pos, len.min(1 << 24) as usize).to_vec()
    }

    /// Children of the element whose data spans `[a, b)`: (id, data start, data size).
    fn children(&mut self, a: u64, b: u64) -> Vec<(u32, u64, u64)> {
        let mut out = vec![];
        let mut p = a;
        while p < b {
            if out.len() >= MAX_CHILDREN {
                self.flag("overfull container", p, b.saturating_sub(p));
                break;
            }
            let Some((id, size, hl)) = self.header(p) else { break };
            // A header that runs past the parent's end leaves an empty element, not an
            // underflow.
            let room = b.saturating_sub(p.saturating_add(hl));
            let size = size.unwrap_or(room).min(room);
            out.push((id, p + hl, size));
            p += hl + size;
        }
        out
    }
}

/// An EBML variable-length integer: (value, length). IDs keep their marker bit.
fn vint(b: &[u8], keep_marker: bool) -> Option<(u64, usize)> {
    let first = *b.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || b.len() < len {
        return None;
    }
    let mut v = if keep_marker { first as u64 } else { (first as u64) & (0xFF >> len) };
    for &x in &b[1..len] {
        v = (v << 8) | x as u64;
    }
    Some((v, len))
}

#[derive(Default)]
struct TrackInfo {
    alpha_mode: u64,
    number: u64,
    kind: u64,
    codec_id: String,
    private: Vec<u8>,
    default_duration: u64,
    codec_delay: u64,
    language: String,
    width: u64,
    height: u64,
    rate: f64,
    channels: u64,
    bit_depth: u64,
    matrix: Option<u64>,
    range: Option<u64>,
    /// ChromaSitingHorz, ChromaSitingVert.
    siting: (u64, u64),
    encoded: bool,
    /// DisplayWidth, DisplayHeight and DisplayUnit, when stated.
    display_w: Option<u64>,
    display_h: Option<u64>,
    display_unit: u64,
    /// PixelCropTop, PixelCropBottom, PixelCropLeft and PixelCropRight.
    crop: [u64; 4],
}

/// A frame: byte range, presentation time (ns), key, invisible.
#[derive(Clone, Copy)]
struct Frame {
    offset: u64,
    size: u32,
    pts: i64,
    dur: i64,
    key: bool,
    hidden: bool,
    /// Samples to drop from the end of this frame (DiscardPadding), ns.
    discard: i64,
    /// Its BlockAdditional of id 1 (VP8/VP9 alpha): offset and size.
    add: Option<(u64, u32)>,
}

pub struct Parsed {
    pub tracks: Vec<Track>,
    pub doc_type: String,
    pub duration_s: f64,
    /// The data ended inside an element: the file is truncated.
    pub truncated: bool,
}

pub fn parse(f: &File, size: u64, path: &Path) -> Result<Parsed> {
    let mut r = Rd { f, size, at: u64::MAX, buf: vec![], bad: None, frames: 0 };
    let Some((id, hsize, hl)) = r.header(0) else { bail!("{}: broken EBML header", path.display()) };
    if id != EBML {
        bail!("{}: not an EBML file", path.display());
    }
    let hend = hl + hsize.unwrap_or(0);
    let mut doc_type = "matroska".to_string();
    for (cid, a, n) in r.children(hl, hend) {
        if cid == DOC_TYPE {
            doc_type = String::from_utf8_lossy(&r.bytes(a, n)).trim_end_matches('\0').to_string();
        }
    }
    r.check(path)?;
    // The segment (there is normally one).
    let mut pos = hend;
    let (seg_a, seg_b) = loop {
        let Some((id, s, hl)) = r.header(pos) else { bail!("{} has no Matroska segment: the file is truncated", path.display()) };
        if id == SEGMENT {
            let a = pos + hl;
            break (a, s.map(|s| (a + s).min(size)).unwrap_or(size));
        }
        match s {
            Some(s) => pos += hl + s,
            None => bail!("{}: unknown-size element before the segment", path.display()),
        }
    };
    let mut scale = 1_000_000u64;
    let mut duration_ticks = 0.0f64;
    let mut infos: Vec<TrackInfo> = vec![];
    // Track number -> index in `infos` (the first entry with that number).
    let mut by_number: HashMap<u64, usize> = HashMap::new();
    let mut frames: Vec<Vec<Frame>> = vec![];
    let mut truncated = false;
    let mut p = seg_a;
    while p < seg_b {
        let Some((id, s, hl)) = r.header(p) else {
            truncated = p < size;
            break;
        };
        let a = p + hl;
        match id {
            INFO | TRACKS => {
                let Some(n) = s else { bail!("{}: unknown-size {} element", path.display(), if id == INFO { "Info" } else { "Tracks" }) };
                let b = (a + n).min(seg_b);
                if id == INFO {
                    for (cid, ca, cn) in r.children(a, b) {
                        match cid {
                            TIMESTAMP_SCALE => {
                                scale = r.uint(ca, cn);
                                r.check(path)?;
                                if !(1..=MAX_TIMESTAMP_SCALE).contains(&scale) {
                                    bail!("{}: TimestampScale {scale} ns is outside 1..={MAX_TIMESTAMP_SCALE}: the file is damaged", path.display());
                                }
                            }
                            DURATION => duration_ticks = r.float(ca, cn),
                            _ => {}
                        }
                    }
                } else {
                    for (cid, ca, cn) in r.children(a, b) {
                        if cid == TRACK_ENTRY {
                            if infos.len() == MAX_TRACKS {
                                bail!("{}: more than {MAX_TRACKS} track entries: the file is damaged", path.display());
                            }
                            let t = track_entry(&mut r, ca, ca + cn);
                            by_number.entry(t.number).or_insert(infos.len());
                            infos.push(t);
                            frames.push(vec![]);
                        }
                    }
                }
                r.check(path)?;
                p = a + n;
            }
            CLUSTER => {
                let (end, partial) = cluster(&mut r, a, s.map(|n| a + n), seg_b, scale, (&infos, &by_number), &mut frames);
                r.check(path)?;
                truncated |= partial;
                p = end;
            }
            _ => match s {
                Some(n) => p = a + n,
                // An unknown-size element we do not read: nothing after it can be found.
                None => break,
            },
        }
        if p > size {
            truncated = true;
        }
    }
    if infos.is_empty() {
        bail!("{} has no Matroska Tracks element: the file is truncated or damaged", path.display());
    }
    let mut tracks = vec![];
    for (ti, info) in infos.iter().enumerate() {
        if info.encoded {
            return Err(Unsupported {
                what: "container",
                detected: format!("{doc_type} with compressed or encrypted frames (ContentEncoding)"),
                path: path.to_path_buf(),
            }
            .into());
        }
        if let Some(t) = build_track(&mut r, info, &mut frames[ti], scale, path) {
            tracks.push(t);
        }
    }
    let duration_s = duration_ticks * scale as f64 / 1e9;
    let duration_s = if duration_s.is_finite() && duration_s > 0.0 { duration_s } else { 0.0 };
    Ok(Parsed { tracks, doc_type, duration_s, truncated })
}

fn track_entry(r: &mut Rd, a: u64, b: u64) -> TrackInfo {
    let mut t = TrackInfo { language: "und".into(), ..Default::default() };
    for (id, ca, cn) in r.children(a, b) {
        match id {
            0xD7 => t.number = r.uint(ca, cn),
            0x83 => t.kind = r.uint(ca, cn),
            0x86 => t.codec_id = String::from_utf8_lossy(&r.bytes(ca, cn)).trim_end_matches('\0').to_string(),
            0x63A2 => t.private = r.bytes(ca, cn),
            0x23E383 => t.default_duration = r.uint(ca, cn),
            0x56AA => t.codec_delay = r.uint(ca, cn),
            0x22B59C => t.language = String::from_utf8_lossy(&r.bytes(ca, cn)).trim_end_matches('\0').to_string(),
            0x6D80 => t.encoded = r.children(ca, ca + cn).iter().any(|c| c.0 == 0x6240),
            0xE0 => {
                for (vid, va, vn) in r.children(ca, ca + cn) {
                    match vid {
                        0xB0 => t.width = r.uint(va, vn),
                        0x53C0 => t.alpha_mode = r.uint(va, vn),
                        0xBA => t.height = r.uint(va, vn),
                        0x54B0 => t.display_w = Some(r.uint(va, vn)),
                        0x54BA => t.display_h = Some(r.uint(va, vn)),
                        0x54B2 => t.display_unit = r.uint(va, vn),
                        0x54BB => t.crop[0] = r.uint(va, vn),
                        0x54AA => t.crop[1] = r.uint(va, vn),
                        0x54CC => t.crop[2] = r.uint(va, vn),
                        0x54DD => t.crop[3] = r.uint(va, vn),
                        0x55B0 => {
                            for (cid, xa, xn) in r.children(va, va + vn) {
                                match cid {
                                    0x55B1 => t.matrix = Some(r.uint(xa, xn)),
                                    0x55B9 => t.range = Some(r.uint(xa, xn)),
                                    0x55B7 => t.siting.0 = r.uint(xa, xn),
                                    0x55B8 => t.siting.1 = r.uint(xa, xn),
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            0xE1 => {
                for (aid, aa, an) in r.children(ca, ca + cn) {
                    match aid {
                        0xB5 => t.rate = r.float(aa, an),
                        0x9F => t.channels = r.uint(aa, an),
                        0x6264 => t.bit_depth = r.uint(aa, an),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    t
}

/// Read one cluster. Returns where the next top-level element starts and whether the data
/// ended inside the cluster.
/// The track entries and the index from track number to entry.
type Infos<'a> = (&'a [TrackInfo], &'a HashMap<u64, usize>);

fn cluster(r: &mut Rd, a: u64, end: Option<u64>, seg_b: u64, scale: u64, infos: Infos, frames: &mut [Vec<Frame>]) -> (u64, bool) {
    let limit = end.unwrap_or(seg_b).min(seg_b);
    let mut tc = 0i64;
    let mut p = a;
    let mut partial = end.is_some_and(|e| e > r.size);
    while p < limit {
        let Some((id, s, hl)) = r.header(p) else {
            partial |= p < r.size;
            return (r.size.max(p), partial);
        };
        if end.is_none() && !CLUSTER_CHILDREN.contains(&id) {
            // An unknown-size cluster ends where the next top-level element starts.
            return (p, partial);
        }
        let ca = p + hl;
        let Some(n) = s else { return (limit, partial) };
        match id {
            CLUSTER_TIMESTAMP => tc = r.uint(ca, n) as i64,
            SIMPLE_BLOCK => {
                block(r, ca, n.min(limit.saturating_sub(ca)), tc, scale, None, true, infos, frames);
            }
            BLOCK_GROUP => {
                // The group's children stay inside the group and the cluster.
                let kids = r.children(ca, ca.saturating_add(n).min(limit).min(r.size));
                let refs = kids.iter().any(|k| k.0 == REFERENCE_BLOCK);
                let dur = kids.iter().find(|k| k.0 == BLOCK_DURATION).map(|k| r.uint(k.1, k.2) as i64);
                if let Some(&(_, ba, bn)) = kids.iter().find(|k| k.0 == BLOCK) {
                    let to = block(r, ba, bn, tc, scale, Some((!refs, dur)), false, infos, frames);
                    // BlockAdditions > BlockMore > (BlockAddID, default 1; BlockAdditional).
                    if let (Some(ti), Some(&(_, aa, an))) = (to, kids.iter().find(|k| k.0 == BLOCK_ADDITIONS)) {
                        for (_, ma, mn) in r.children(aa, aa.saturating_add(an).min(r.size)).into_iter().filter(|k| k.0 == BLOCK_MORE) {
                            let more = r.children(ma, ma.saturating_add(mn).min(r.size));
                            let id = more.iter().find(|k| k.0 == BLOCK_ADD_ID).map(|k| r.uint(k.1, k.2)).unwrap_or(1);
                            if let (1, Some(&(_, xa, xn))) = (id, more.iter().find(|k| k.0 == BLOCK_ADDITIONAL)) {
                                if let Some(f) = frames[ti].last_mut() {
                                    f.add = Some((xa, xn.min(u32::MAX as u64) as u32));
                                }
                            }
                        }
                    }
                    if let (Some(ti), Some(&(_, da, dn))) = (to, kids.iter().find(|k| k.0 == DISCARD_PADDING)) {
                        let raw = r.uint(da, dn);
                        let v = if dn > 0 && dn < 8 && raw >> (8 * dn - 1) & 1 == 1 { raw as i64 - (1i64 << (8 * dn)) } else { raw as i64 };
                        if let Some(f) = frames[ti].last_mut() {
                            f.discard = v.max(0);
                        }
                    }
                }
            }
            _ => {}
        }
        if ca + n > r.size {
            partial = true;
        }
        p = ca + n;
    }
    (limit.max(p), partial)
}

/// One block: its frames (after lacing) go to their track, whose index is returned. A block
/// whose lacing does not add up (sizes past its end, a fixed size that does not divide it,
/// frames of no bytes) is dropped.
fn block(
    r: &mut Rd,
    a: u64,
    n: u64,
    tc: i64,
    scale: u64,
    group: Option<(bool, Option<i64>)>,
    simple: bool,
    (infos, by_number): Infos,
    frames: &mut [Vec<Frame>],
) -> Option<usize> {
    let head = r.get(a, 64.min(n as usize)).to_vec();
    let (track, tl) = vint(&head, false)?;
    let ti = *by_number.get(&track)?;
    if head.len() < tl + 3 {
        return None;
    }
    let rel = i16::from_be_bytes([head[tl], head[tl + 1]]) as i64;
    let flags = head[tl + 2];
    let key = if simple { flags & 0x80 != 0 } else { group.map(|g| g.0).unwrap_or(true) };
    let hidden = flags & 0x08 != 0;
    // Ticks from the file times a scale of at most 1e9: overflow means a damaged cluster or
    // block timestamp, and the block is dropped rather than given a wrapped time.
    let pts = tc.checked_add(rel).and_then(|t| t.checked_mul(scale as i64))?;
    let block_dur = group.and_then(|g| g.1).and_then(|d| d.checked_mul(scale as i64));
    let mut p = a + tl as u64 + 3;
    let end = a.saturating_add(n);
    let lacing = (flags >> 1) & 3;
    let mut sizes: Vec<u64> = vec![];
    if lacing == 0 {
        sizes.push(end.saturating_sub(p));
    } else {
        // Lacing header: frame count - 1, then the sizes of all frames but the last. It is
        // read from the block only, never past its end.
        let lh = r.get(p, end.saturating_sub(p).min(4096) as usize).to_vec();
        let count = *lh.first()? as usize + 1;
        let mut q = 1usize;
        match lacing {
            1 => {
                for _ in 0..count - 1 {
                    let mut s = 0u64;
                    loop {
                        let b = *lh.get(q)?;
                        q += 1;
                        s += b as u64;
                        if b != 255 {
                            break;
                        }
                    }
                    sizes.push(s);
                }
            }
            3 if count > 1 => {
                let (first, l) = vint(lh.get(q..)?, false)?;
                q += l;
                sizes.push(first);
                let mut prev = i64::try_from(first).ok()?;
                for _ in 1..count - 1 {
                    let (raw, l) = vint(lh.get(q..)?, false)?;
                    q += l;
                    let bias = (1i64 << (7 * l - 1)) - 1;
                    prev = prev.checked_add(i64::try_from(raw).ok()? - bias).filter(|&v| v >= 0)?;
                    sizes.push(prev as u64);
                }
            }
            _ => {}
        }
        p += q as u64;
        let used = sizes.iter().try_fold(0u64, |a, &s| a.checked_add(s))?;
        let rest = end.saturating_sub(p);
        if lacing == 2 {
            if rest % count as u64 != 0 {
                return None;
            }
            sizes = vec![rest / count as u64; count];
        } else {
            sizes.push(rest.checked_sub(used)?);
        }
    }
    // A laced frame of no bytes is damage (a 7-byte block could otherwise claim 256 frames).
    if sizes.len() > 1 && sizes.contains(&0) {
        return None;
    }
    if r.frames + sizes.len() as u64 > r.size {
        return None;
    }
    r.frames += sizes.len() as u64;
    let count = sizes.len() as i64;
    let dd = infos[ti].default_duration as i64;
    for (k, s) in sizes.into_iter().enumerate() {
        let each = if dd > 0 { dd } else { block_dur.map(|d| d / count).unwrap_or(0) };
        frames[ti].push(Frame {
            offset: p,
            size: s.min(u32::MAX as u64) as u32,
            pts: pts.saturating_add((k as i64).saturating_mul(each)),
            dur: if dd > 0 { dd } else { block_dur.map(|d| d / count).unwrap_or(0) },
            key: key && k == 0 || infos[ti].kind == 2,
            hidden,
            discard: 0,
            add: None,
        });
        p += s;
    }
    Some(ti)
}

fn build_track(r: &mut Rd, info: &TrackInfo, frames: &mut [Frame], scale: u64, path: &Path) -> Option<Track> {
    let kind = match info.kind {
        1 => Kind::Video,
        2 => Kind::Audio,
        _ => return None,
    };
    let rate = if info.rate > 0.0 { info.rate.round() as u32 } else { 48_000 };
    let timescale: u32 = if kind == Kind::Video { 90_000 } else { rate.max(1) };
    let to_ts = |ns: i64| ((ns as i128 * timescale as i128 + 500_000_000) / 1_000_000_000) as i64;
    let mut e = Entry {
        width: u16::try_from(info.width).unwrap_or(u16::MAX),
        height: u16::try_from(info.height).unwrap_or(u16::MAX),
        // Saturated, never wrapped: 65537 channels must not read as 1 (the audio decoder
        // refuses counts outside 1..=64).
        channels: u16::try_from(info.channels.max(1)).unwrap_or(u16::MAX),
        sample_rate: rate,
        sample_size: if info.bit_depth > 0 { u16::try_from(info.bit_depth).unwrap_or(u16::MAX) } else { 16 },
        // FFmpeg: horizontal 1 (left, collocated) with vertical 2 (half) is "left".
        chroma_left: match info.siting {
            (0, _) | (_, 0) => None,
            s => Some(s == (1, 2)),
        },
        alpha: info.alpha_mode == 1,
        ..Default::default()
    };
    let id = info.codec_id.as_str();
    e.codec = match id {
        "V_MPEG4/ISO/AVC" => "h264",
        "V_MPEGH/ISO/HEVC" => "hevc",
        "V_VP8" => "vp8",
        "V_VP9" => "vp9",
        "V_AV1" => "av1",
        "V_FFV1" => "ffv1",
        "V_MS/VFW/FOURCC" if kind == Kind::Video && info.private.len() >= 40 && info.private.get(16..20) == Some(b"FFV1") => "ffv1",
        "A_OPUS" => "opus",
        "A_VORBIS" => "vorbis",
        "A_FLAC" => "flac",
        "A_MPEG/L3" => "mp3",
        "A_AC3" => "ac3",
        "A_EAC3" => "eac3",
        x if x.starts_with("A_AAC") => "aac",
        "A_PCM/INT/LIT" => "pcm_le",
        "A_PCM/INT/BIG" => "pcm_be",
        "A_PCM/FLOAT/IEEE" => "pcm_f32le",
        x => x.split('_').nth(1).unwrap_or(x),
    }
    .to_ascii_lowercase();
    if e.codec == "pcm_le" || e.codec == "pcm_be" {
        let bits = if info.bit_depth == 8 { "u8".to_string() } else { format!("s{}", e.sample_size) };
        e.codec = if bits == "u8" { "pcm_u8".into() } else { format!("pcm_{bits}{}", &e.codec[4..]) };
    }
    if e.codec == "pcm_f32le" && info.bit_depth == 64 {
        e.codec = "pcm_f64le".into();
    }
    // Decoder configuration as the MP4 demuxer would give it, and an MP4 sample entry.
    match e.codec.as_str() {
        "h264" | "hevc" | "av1" => e.config = info.private.clone(),
        "ffv1" if id == "V_FFV1" => e.config = info.private.clone(),
        "ffv1" if id == "V_MS/VFW/FOURCC" => {
            // Legacy Matroska muxers prefix the FFV1 configuration with a BITMAPINFOHEADER.
            e.config = info.private[40..].to_vec();
        }
        "opus" => {
            // OpusHead (little endian) to dOps (big endian).
            let h = &info.private;
            if h.len() >= 19 && h.starts_with(b"OpusHead") {
                let ch = h[9];
                let pre = u16::from_le_bytes([h[10], h[11]]);
                let rate_in = u32::from_le_bytes([h[12], h[13], h[14], h[15]]);
                let gain = i16::from_le_bytes([h[16], h[17]]);
                let mapping = h[18];
                let mut d = vec![0, ch];
                d.extend_from_slice(&pre.to_be_bytes());
                d.extend_from_slice(&rate_in.to_be_bytes());
                d.extend_from_slice(&gain.to_be_bytes());
                d.extend_from_slice(&h[18..]);
                e.config = d;
                e.channels = ch.max(1) as u16;
                // Only mono/stereo mapping-family-0 Opus can be remuxed cleanly into an MP4
                // sample entry with our dOps layout; preserve the exact dOps (including output
                // gain). Multichannel or non-zero mapping families stay uncopyable so remux
                // and decode reject them with a structured Unsupported error instead of writing
                // an invalid family-0 header.
                if (1..=2).contains(&ch) && mapping == 0 {
                    e.raw = mux::audio_entry(b"Opus", ch as u16, 48000, 16, &[(b"dOps", &e.config)]);
                }
            }
            e.sample_rate = 48_000;
        }
        "flac" => {
            // "fLaC" + metadata blocks -> dfLa body (version/flags + blocks).
            if info.private.starts_with(b"fLaC") {
                e.config = [&[0u8, 0, 0, 0][..], &info.private[4..]].concat();
            }
        }
        "aac" | "vorbis" => e.config = info.private.clone(),
        _ => {}
    }
    let (w, h) = (info.width as u32, info.height as u32);
    // The pixel shape: the display size stated by the container, else the one the H.264
    // parameters state (as for an MP4 without `pasp`). VP9 and AV1 streams state none (their
    // render size is not a display aspect ratio, and libavformat ignores it as well).
    let stream_sar = if e.codec == "h264" {
        super::h264::parse_avcc(&e.config)
            .ok()
            .and_then(|c| c.sps.first().and_then(|s| super::h264::parse_sps(s).ok()))
            .map(|s| s.sar)
            .filter(|s| s.0 > 0 && s.1 > 0)
    } else {
        None
    };
    let shown_sar = if kind == Kind::Video { display_sar(info) } else { None };
    e.sar = shown_sar.or(stream_sar).unwrap_or((0, 0));
    // A `pasp` box carries the shape into a copied MP4 track, as FFmpeg writes it: whenever
    // the pixels are not square, and as 1:1 when the container says square pixels but the
    // stream does not (MP4 readers fall back to the stream without one).
    let pasp: Vec<u8> = if e.pixel_aspect() != (1, 1) || stream_sar.is_some_and(|s| bounded_ratio(s.0, s.1, 65_535) != e.pixel_aspect()) {
        let (n, d) = e.pixel_aspect();
        [n.to_be_bytes(), d.to_be_bytes()].concat()
    } else {
        vec![]
    };
    let with_pasp = |cfg: (&'static [u8; 4], &[u8])| -> Vec<(&'static [u8; 4], Vec<u8>)> {
        let mut v = vec![(cfg.0, cfg.1.to_vec())];
        if !pasp.is_empty() {
            v.push((b"pasp", pasp.clone()));
        }
        v
    };
    let entry = |fourcc: &[u8; 4], kids: Vec<(&'static [u8; 4], Vec<u8>)>| {
        let kids: Vec<(&[u8; 4], &[u8])> = kids.iter().map(|(t, b)| (*t, b.as_slice())).collect();
        mux::visual_entry(fourcc, w, h, &kids)
    };
    if e.raw.is_empty() {
        e.raw = match e.codec.as_str() {
            "h264" if !e.config.is_empty() => entry(b"avc1", with_pasp((b"avcC", &e.config))),
            "hevc" if !e.config.is_empty() => entry(b"hvc1", with_pasp((b"hvcC", &e.config))),
            "av1" if !e.config.is_empty() => entry(b"av01", with_pasp((b"av1C", &e.config))),
            "vp8" | "vp9" => {
                let first = frames.iter().find(|f| f.key).map(|f| r.bytes(f.offset, f.size.min(64) as u64)).unwrap_or_default();
                let vpcc = super::codec::vpcc(&e.codec, &first, info.matrix, info.range);
                // As an MP4 reader gives it: the `vpcC` body with its version and flags.
                e.config = [&[1u8, 0, 0, 0][..], &vpcc].concat();
                entry(if e.codec == "vp8" { b"vp08" } else { b"vp09" }, with_pasp((b"vpcC", &vpcc)))
            }
            "aac" if !e.config.is_empty() => mux::mp4a_entry(e.channels, rate, 0x40, &e.config),
            "mp3" => mux::mp4a_entry(e.channels, rate, 0x6B, &[]),
            "flac" if !e.config.is_empty() => mux::audio_entry(b"fLaC", e.channels, rate, e.sample_size, &[(b"dfLa", &e.config)]),
            _ => vec![],
        };
    }
    e.fourcc = e.raw.get(4..8).and_then(|b| b.try_into().ok()).unwrap_or(*b"    ");
    let _ = (info.matrix, info.range, path);
    if frames.is_empty() {
        return Some(Track {
            display_end: None,
            id: info.number as u32,
            kind,
            handler: if kind == Kind::Video { *b"vide" } else { *b"soun" },
            timescale,
            entries: vec![e],
            samples: vec![],
            edits: vec![],
            rotation: 0,
            mirror: false,
            tkhd_w: w as f64,
            tkhd_h: h as f64,
            language: lang3(&info.language),
            timestamp_jump: None,
            adds: vec![],
            native: None,
        });
    }
    // VP8 keeps hidden (alt-ref) frames as frames of their own: find them in the frame tag.
    if e.codec == "vp8" {
        for f in frames.iter_mut() {
            let b = r.get(f.offset, 1);
            if let Some(&tag) = b.first() {
                f.hidden |= tag & 0x10 == 0;
                f.key = tag & 1 == 0;
            }
        }
    }
    // Which lengths the file states (block or track default; Opus packets below): an inferred
    // one says nothing about a gap.
    let mut stated: Vec<bool> = frames.iter().map(|f| f.dur > 0).collect();
    // Durations: from the block or the track default, else up to the next frame in time.
    let mut by_pts: Vec<usize> = (0..frames.len()).filter(|&i| !frames[i].hidden).collect();
    by_pts.sort_by_key(|&i| (frames[i].pts, i));
    for w in by_pts.windows(2) {
        if frames[w[0]].dur <= 0 {
            frames[w[0]].dur = frames[w[1]].pts.saturating_sub(frames[w[0]].pts).max(0);
        }
    }
    let typical = {
        let mut d: Vec<i64> = frames.iter().map(|f| f.dur).filter(|&d| d > 0).collect();
        d.sort();
        d.get(d.len() / 2).copied().unwrap_or(if kind == Kind::Video { 33_333_333 } else { 20_000_000 })
    };
    for f in frames.iter_mut() {
        if f.dur <= 0 && !f.hidden {
            f.dur = typical;
        }
    }
    // Matroska block timestamps are often rounded to milliseconds. The
    // Opus TOC gives exact sample counts. Snap only a continuous run within
    // one millisecond of its clock, preserving real delays and gaps.
    if e.codec == "opus" && timescale == 48_000 {
        let mut next = frames[0].pts;
        for f in frames.iter_mut() {
            let toc = r.get(f.offset, (f.size as usize).min(2));
            if toc.is_empty() {
                break;
            }
            // SAFETY: libopus reads the TOC and, for code 3, one count
            // byte. The supplied length is the size of this live slice.
            let n = unsafe { opusic_sys::opus_packet_get_nb_samples(toc.as_ptr(), toc.len() as i32, 48000) };
            if n <= 0 {
                break;
            }
            if f.pts.abs_diff(next) <= 1_000_000 {
                f.pts = next;
            }
            f.dur = n as i64 * 1_000_000_000 / 48_000;
            next = f.pts.saturating_add(f.dur);
        }
        for (s, f) in stated.iter_mut().zip(frames.iter()) {
            *s |= f.dur > 0;
        }
    }
    let timestamp_jump = if kind == Kind::Audio { timestamp_jump(frames, &stated) } else { None };
    // Decode times: presentation times sorted, delayed so that no frame decodes after it is
    // shown (B-frames).
    let pts: Vec<i64> = frames.iter().map(|f| to_ts(f.pts)).collect();
    let mut sorted: Vec<i64> = pts.clone();
    sorted.sort();
    let delay = sorted.iter().zip(&pts).map(|(s, p)| s.saturating_sub(*p)).max().unwrap_or(0).max(0);
    let dts: Vec<i64> = sorted.iter().map(|s| s.saturating_sub(delay)).collect();
    let adds: Vec<(u64, u32)> = if frames.iter().any(|f| f.add.is_some()) { frames.iter().map(|f| f.add.unwrap_or((0, 0))).collect() } else { vec![] };
    let mut samples = Vec::with_capacity(frames.len());
    for (i, f) in frames.iter().enumerate() {
        let dur = if i + 1 < frames.len() { dts[i + 1].saturating_sub(dts[i]).max(0) } else { to_ts(f.dur).max(1) };
        samples.push(Sample {
            offset: f.offset,
            size: f.size,
            dts: dts[i],
            cts: pts[i],
            duration: dur.min(u32::MAX as i64) as u32,
            sync: f.key,
            sdi: 1,
            hidden: f.hidden,
        });
    }
    // Decoder delay (CodecDelay; Opus pre-skip when it is missing) is cut with an edit list,
    // as an MP4 would: the first decoded samples are priming, the rest start at the first
    // block's time.
    let mut edits = vec![];
    if kind == Kind::Audio {
        let pre = if info.codec_delay > 0 {
            to_ts(info.codec_delay as i64)
        } else if e.codec == "opus" {
            e.config.get(2..4).map(|b| u16::from_be_bytes([b[0], b[1]]) as i64 * timescale as i64 / 48_000).unwrap_or(0)
        } else {
            0
        };
        if pre > 0 {
            let first = samples.iter().map(|s| s.cts).min().unwrap_or(0);
            let end = samples.iter().map(|s| s.cts.saturating_add(s.duration as i64)).max().unwrap_or(0);
            let tail = frames.iter().max_by_key(|f| f.pts).map(|f| to_ts(f.discard)).unwrap_or(0);
            let len = end.saturating_sub(first).saturating_sub(pre).saturating_sub(tail).max(0);
            // Movie timescale is 1000 for Matroska.
            edits.push(Edit { duration: (len as f64 / timescale as f64 * 1000.0).round() as u64, media_time: first.saturating_add(pre), rate: 1.0 });
            // Keep the track where Matroska puts it: a stream that starts late keeps its delay.
            if first > 0 {
                edits.insert(0, Edit { duration: (first as f64 / timescale as f64 * 1000.0).round() as u64, media_time: -1, rate: 1.0 });
            }
        }
    }
    let display_end = by_pts.last().filter(|_| kind == Kind::Video).map(|&i| to_ts(frames[i].pts.saturating_add(frames[i].dur)));
    // The stored clock, for reports that show it: video block times are whole ticks (`block`
    // multiplies them by the scale), durations are rounded to ticks.
    let native = (kind == Kind::Video && scale > 0).then(|| {
        let s = scale as i64;
        NativeClock {
            ns_per_tick: scale,
            pts: frames.iter().map(|f| f.pts.div_euclid(s)).collect(),
            dur: frames.iter().map(|f| f.dur.max(0).saturating_add(s / 2) / s).collect(),
            default_ns: (info.default_duration > 0).then_some(info.default_duration),
        }
    });
    Some(Track {
        display_end,
        id: info.number as u32,
        kind,
        handler: if kind == Kind::Video { *b"vide" } else { *b"soun" },
        timescale,
        entries: vec![e],
        samples,
        edits,
        rotation: 0,
        mirror: false,
        tkhd_w: w as f64,
        tkhd_h: h as f64,
        language: lang3(&info.language),
        timestamp_jump,
        adds,
        native,
    })
}

/// The first jump of more than 0.1 s between the end of an audio frame of stated length and
/// the start of the next frame in time: where it starts (a presentation time, on the clock of
/// the file's frames) and how long it is, in seconds.
fn timestamp_jump(frames: &[Frame], stated: &[bool]) -> Option<(f64, f64)> {
    let mut order: Vec<usize> = (0..frames.len()).filter(|&i| !frames[i].hidden).collect();
    order.sort_by_key(|&i| (frames[i].pts, i));
    order.windows(2).find_map(|w| {
        let (a, b) = (&frames[w[0]], &frames[w[1]]);
        let end = a.pts.saturating_add(a.dur);
        let gap = b.pts.saturating_sub(end);
        (stated[w[0]] && gap > 100_000_000).then(|| (end as f64 / 1e9, gap as f64 / 1e9))
    })
}

/// The sample aspect ratio a Matroska video track states with DisplayWidth and DisplayHeight
/// (in pixels, centimetres, inches or as a ratio: DisplayUnit 0 to 3), relative to the visible
/// coded rectangle (the pixel size less the crops), as libavformat reads it. None when the
/// track states neither, or states something unusable.
fn display_sar(info: &TrackInfo) -> Option<(u32, u32)> {
    if info.display_w.is_none() && info.display_h.is_none() || info.display_unit > 3 {
        return None;
    }
    let cw = info.width.checked_sub(info.crop[2])?.checked_sub(info.crop[3]).filter(|&v| v > 0)?;
    let ch = info.height.checked_sub(info.crop[0])?.checked_sub(info.crop[1]).filter(|&v| v > 0)?;
    // An unstated term defaults to the visible size (only in pixels).
    let dw = info.display_w.unwrap_or(cw);
    let dh = info.display_h.unwrap_or(ch);
    if dw == 0 || dh == 0 {
        return None;
    }
    let (mut n, mut d) = (dw as u128 * ch as u128, dh as u128 * cw as u128);
    let g = gcd128(n, d);
    (n, d) = (n / g, d / g);
    // Huge sizes: the ratio within the terms a pixel aspect ratio can hold; none when it does
    // not fit them at all.
    while n > u32::MAX as u128 || d > u32::MAX as u128 {
        (n, d) = (n >> 1, d >> 1);
    }
    (n > 0 && d > 0).then_some((n as u32, d as u32))
}

fn gcd128(a: u128, b: u128) -> u128 {
    if b == 0 {
        a.max(1)
    } else {
        gcd128(b, a % b)
    }
}

fn lang3(l: &str) -> [u8; 3] {
    let b = l.as_bytes();
    if b.len() >= 3 && b[..3].iter().all(|c| c.is_ascii_lowercase()) {
        [b[0], b[1], b[2]]
    } else {
        *b"und"
    }
}

#[cfg(test)]
mod tests {
    use super::{display_sar, TrackInfo};

    fn video(w: u64, h: u64, dw: Option<u64>, dh: Option<u64>, unit: u64, crop: [u64; 4]) -> TrackInfo {
        TrackInfo { width: w, height: h, display_w: dw, display_h: dh, display_unit: unit, crop, ..Default::default() }
    }

    #[test]
    fn display_size_gives_the_pixel_shape_of_the_visible_rectangle() {
        // FFmpeg's scaled VP9 (pixels) and its PAL x264 (display aspect ratio, unit 3).
        assert_eq!(display_sar(&video(96, 72, Some(128), Some(72), 0, [0; 4])), Some((4, 3)));
        assert_eq!(display_sar(&video(720, 576, Some(16), Some(9), 3, [0; 4])), Some((64, 45)));
        assert_eq!(display_sar(&video(720, 576, Some(1024), Some(576), 0, [0; 4])), Some((64, 45)));
        // Relative to the picture less its crops: 1920x1088 cropped by 8 rows shown at 16:9.
        assert_eq!(display_sar(&video(1920, 1088, Some(1920), Some(1080), 0, [0, 8, 0, 0])), Some((1, 1)));
        // One stated term: the other is the visible size.
        assert_eq!(display_sar(&video(720, 576, Some(1024), None, 0, [0; 4])), Some((64, 45)));
        // Nothing stated, an unknown unit, zero terms or crops past the picture: no shape.
        assert_eq!(display_sar(&video(720, 576, None, None, 0, [0; 4])), None);
        assert_eq!(display_sar(&video(720, 576, Some(16), Some(9), 4, [0; 4])), None);
        assert_eq!(display_sar(&video(720, 576, Some(0), Some(576), 0, [0; 4])), None);
        assert_eq!(display_sar(&video(720, 576, Some(16), Some(9), 3, [0, 0, 400, 400])), None);
        // Huge terms stay within 32 bits and keep the ratio; a ratio no 32-bit terms hold is none.
        let (n, d) = display_sar(&video(720, 576, Some((1 << 40) + 7), Some(1 << 40), 0, [0; 4])).unwrap();
        assert!(((n as f64 / d as f64) / 0.8 - 1.0).abs() < 1e-6, "{n}:{d}");
        assert_eq!(display_sar(&video(3, 1, Some(u64::MAX / 2), Some(1), 0, [0; 4])), None);
    }
}
