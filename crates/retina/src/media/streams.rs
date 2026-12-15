//! Every stream of a file, numbered as FFmpeg numbers them: not only the picture and the sound
//! Retina decodes, but the other video and audio tracks, subtitles, data, cover pictures and
//! attachments. What a command selects is decided on this list, so a stream that cannot be
//! carried is named instead of being left out in silence.

use super::tags::{elements, text};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stream {
    /// The container's own number: the MP4 track id, the Matroska track number; 0: none.
    pub id: u64,
    /// `v`, `a`, `s` (subtitles), `d` (data) or `t` (an attachment).
    pub kind: char,
    /// FFmpeg's codec name where it is known.
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    /// MP4: the handler's name.
    pub handler: Option<String>,
    /// Marked as one of the streams to play first.
    pub default: bool,
    /// A cover picture: FFmpeg lists it as a video stream.
    pub cover: bool,
    pub width: u64,
    pub height: u64,
    pub channels: u64,
    /// The stream's other tags: a Matroska track's, an Ogg file's.
    pub tags: Vec<(String, String)>,
    /// Never selected: a track without samples, or one that -vn, -an, -sn or -dn before -i
    /// turns off.
    pub skip: bool,
}

impl Stream {
    /// `audio (aac, spa)`, for messages.
    pub fn describe(&self) -> String {
        let kind = match (self.kind, self.cover) {
            ('v', true) => "cover picture",
            ('v', _) => "video",
            ('a', _) => "audio",
            ('s', _) => "subtitle",
            ('t', _) => "attachment",
            _ => "data",
        };
        let about: Vec<&str> = [Some(self.codec.as_str()), self.language.as_deref()].into_iter().flatten().filter(|s| !s.is_empty()).collect();
        format!("{kind} ({})", about.join(", "))
    }
}

/// The streams of `path`; empty when it is not a file this module reads. Damage is not an error:
/// the streams that can be told are returned.
pub fn list(path: &Path) -> Vec<Stream> {
    let Ok(f) = File::open(path) else { return vec![] };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut r = Rd { f, size };
    match r.at(0, 12.min(size)).unwrap_or_default().as_slice() {
        [0x1A, 0x45, 0xDF, 0xA3, ..] => matroska(&mut r),
        h if h.starts_with(b"ID3") || h.starts_with(b"fLaC") || h.starts_with(b"OggS") => sound(&mut r, h),
        h if h.get(4..8).is_some_and(|t| t.iter().all(|b| (0x20..0x7F).contains(b))) => mp4(&mut r),
        _ => vec![],
    }
}

struct Rd {
    f: File,
    size: u64,
}

/// The largest element read whole.
const MAX: u64 = 1 << 20;

impl Rd {
    fn at(&mut self, pos: u64, n: u64) -> Option<Vec<u8>> {
        if n > MAX || pos.checked_add(n)? > self.size {
            return None;
        }
        let mut b = vec![0; n as usize];
        self.f.seek(SeekFrom::Start(pos)).ok()?;
        self.f.read_exact(&mut b).ok()?;
        Some(b)
    }

    /// The boxes between `a` and `b`: type, start and end of their bodies.
    fn boxes(&mut self, mut a: u64, b: u64) -> Vec<([u8; 4], u64, u64)> {
        let mut v = vec![];
        while a + 8 <= b && v.len() < 65_536 {
            let Some(h) = self.at(a, 16.min(b - a)) else { break };
            let (mut len, mut hdr) = (u32::from_be_bytes(h[..4].try_into().unwrap()) as u64, 8);
            if len == 1 && h.len() == 16 {
                (len, hdr) = (u64::from_be_bytes(h[8..16].try_into().unwrap()), 16);
            } else if len == 0 {
                len = b - a;
            }
            let Some(end) = a.checked_add(len).filter(|e| len >= hdr && *e <= b) else { break };
            v.push((h[4..8].try_into().unwrap(), a + hdr, end));
            a = end;
        }
        v
    }

    /// The body of the first box reached by `path` inside `a..b`.
    fn find(&mut self, (mut a, mut b): (u64, u64), path: &[&[u8; 4]]) -> Option<(u64, u64)> {
        for p in path {
            (a, b) = self.boxes(a, b).into_iter().find(|x| x.0 == **p).map(|x| (x.1, x.2))?;
        }
        Some((a, b))
    }

    fn body(&mut self, at: (u64, u64), path: &[&[u8; 4]]) -> Option<Vec<u8>> {
        let (a, b) = self.find(at, path)?;
        self.at(a, b - a)
    }
}

// ------------------------------------------------------------------ MP4

fn mp4(r: &mut Rd) -> Vec<Stream> {
    let Some(moov) = r.find((0, r.size), &[b"moov"]) else { return vec![] };
    let traks: Vec<(u64, u64)> = r.boxes(moov.0, moov.1).into_iter().filter(|b| &b.0 == b"trak").map(|b| (b.1, b.2)).collect();
    // The text tracks that hold another track's chapters.
    let mut chapters: Vec<u64> = vec![];
    for &t in &traks {
        if let Some(c) = r.body(t, &[b"tref", b"chap"]) {
            chapters.extend(c.chunks_exact(4).map(|x| u32::from_be_bytes(x.try_into().unwrap()) as u64));
        }
    }
    let mut out: Vec<Stream> = traks.iter().filter_map(|&t| trak(r, t, &chapters)).collect();
    if let Some(codec) = cover_atom(r, moov) {
        out.push(Stream { kind: 'v', codec: codec.into(), cover: true, ..Default::default() });
    }
    out
}

fn trak(r: &mut Rd, t: (u64, u64), chapters: &[u64]) -> Option<Stream> {
    let be32 = |b: &[u8], p: usize| b.get(p..p + 4).map_or(0, |x| u32::from_be_bytes(x.try_into().unwrap()) as u64);
    let tkhd = r.body(t, &[b"tkhd"])?;
    let mut s = Stream { id: be32(&tkhd, if tkhd[0] == 1 { 20 } else { 12 }), default: tkhd.get(3)? & 1 != 0, ..Default::default() };
    if let Some(m) = r.body(t, &[b"mdia", b"mdhd"]) {
        let p = if m.first() == Some(&1) { 32 } else { 20 };
        let l = m.get(p..p + 2).map_or(0, |x| u16::from_be_bytes(x.try_into().unwrap()));
        let l: String = [10, 5, 0].map(|k| ((l >> k & 31) as u8 + 0x60) as char).iter().collect();
        s.language = Some(l).filter(|l| l != "und" && l.bytes().all(|b| b.is_ascii_lowercase()));
    }
    let hdlr = r.body(t, &[b"mdia", b"hdlr"])?;
    let kind: [u8; 4] = hdlr.get(8..12)?.try_into().ok()?;
    // A C string in MP4, a counted one in QuickTime.
    let name = hdlr.get(24..).unwrap_or(&[]);
    let name = if !name.is_empty() && name[0] as usize == name.len() - 1 { &name[1..] } else { name };
    s.handler = Some(text(name)).filter(|n| !n.is_empty());
    let stsd = r.find(t, &[b"mdia", b"minf", b"stbl", b"stsd"]);
    let entry = stsd.and_then(|(a, b)| r.at(a + 8, 36.min(b.saturating_sub(a + 8)))).unwrap_or_default();
    let fourcc: [u8; 4] = entry.get(4..8).and_then(|f| f.try_into().ok()).unwrap_or_default();
    let be16 = |p: usize| entry.get(p..p + 2).map_or(0, |x| u16::from_be_bytes(x.try_into().unwrap()) as u64);
    s.codec = String::from_utf8_lossy(&fourcc).trim().to_string();
    s.kind = match &kind {
        b"vide" => {
            (s.width, s.height) = (be16(32), be16(34));
            'v'
        }
        b"soun" => {
            s.channels = be16(24);
            'a'
        }
        b"text" if chapters.contains(&s.id) => 'd',
        b"sbtl" | b"subt" | b"subp" | b"text" | b"clcp" => 's',
        _ => 'd',
    };
    match &fourcc {
        b"tx3g" | b"text" => s.codec = "mov_text".into(),
        b"wvtt" => s.codec = "webvtt".into(),
        b"stpp" => s.codec = "ttml".into(),
        b"c608" => s.codec = "eia_608".into(),
        b"mp4s" => s.codec = "dvd_subtitle".into(),
        b"avc1" | b"avc3" => s.codec = "h264".into(),
        b"hvc1" | b"hev1" => s.codec = "hevc".into(),
        b"vp08" => s.codec = "vp8".into(),
        b"vp09" => s.codec = "vp9".into(),
        b"av01" => s.codec = "av1".into(),
        b"mp4a" => s.codec = "aac".into(),
        b"Opus" => s.codec = "opus".into(),
        b"fLaC" => s.codec = "flac".into(),
        _ => {}
    }
    if s.kind == 'd' && s.codec == "mov_text" {
        s.codec = "chapters".into();
    }
    Some(s)
}

/// The cover of an iTunes-style file (`covr`), by its codec.
fn cover_atom(r: &mut Rd, moov: (u64, u64)) -> Option<&'static str> {
    let (a, b) = r.find(moov, &[b"udta", b"meta"])?;
    // A full box: 4 bytes of version before its children.
    let skip = if r.at(a, 8)?.get(4..) == Some(b"hdlr") { 0 } else { 4 };
    let (a, b) = r.find((a + skip, b), &[b"ilst", b"covr", b"data"])?;
    picture(&r.at(a + 8, 8.min(b.checked_sub(a + 8)?))?)
}

fn picture(b: &[u8]) -> Option<&'static str> {
    match b {
        [0xFF, 0xD8, ..] => Some("mjpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("png"),
        [b'G', b'I', b'F', ..] => Some("gif"),
        [b'B', b'M', ..] => Some("bmp"),
        [] => None,
        _ => Some("picture"),
    }
}

// ------------------------------------------------------------------ Matroska

fn matroska(r: &mut Rd) -> Vec<Stream> {
    let (mut tracks, mut attached): (Vec<(u64, Stream)>, _) = (vec![], vec![]);
    let mut tags: Vec<(u64, String, String)> = vec![];
    let mut pos = 0u64;
    let mut segment = false;
    while pos < r.size {
        let Some(h) = r.at(pos, 12.min(r.size - pos)) else { break };
        let Some((id, a, n)) = super::tags::element(&h, 0) else { break };
        let body = pos + a as u64;
        if id == 0x18538067 && !segment {
            segment = true;
            pos = body;
            continue;
        }
        let Some(n) = n else { break };
        if id == 0x1654AE6B {
            let b = r.at(body, n).unwrap_or_default();
            tracks.extend(elements(&b).into_iter().filter(|e| e.0 == 0xAE).map(|e| entry(e.1)));
        }
        if id == 0x1254C367 {
            for (_, tag) in elements(&r.at(body, n).unwrap_or_default()).into_iter().filter(|e| e.0 == 0x7373) {
                let parts = elements(tag);
                let target = parts.iter().filter(|e| e.0 == 0x63C0).flat_map(|e| elements(e.1)).find(|e| e.0 == 0x63C5);
                let Some(uid) = target.map(|e| uint(e.1)).filter(|u| *u != 0) else { continue };
                for (_, s) in parts.iter().filter(|e| e.0 == 0x67C8) {
                    let s = elements(s);
                    let get = |id: u32| s.iter().find(|e| e.0 == id).map(|e| text(e.1));
                    if let (Some(k), Some(v)) = (get(0x45A3), get(0x4487)) {
                        tags.push((uid, k, v));
                    }
                }
            }
        }
        // The files themselves may be large: their names and types are read one by one.
        if id == 0x1941A469 {
            attachments(r, body, body.saturating_add(n).min(r.size), &mut attached);
        }
        let Some(next) = body.checked_add(n) else { break };
        pos = next;
    }
    // What describes the old track, not its contents.
    let old = |k: &str| matches!(k.to_ascii_uppercase().as_str(), "DURATION" | "ENCODER") || k.starts_with("_STATISTICS") || is_statistic(k);
    for (uid, k, v) in tags.into_iter().filter(|t| !old(&t.1)) {
        if let Some((_, s)) = tracks.iter_mut().find(|t| t.0 == uid) {
            s.tags.push((k, v));
        }
    }
    tracks.into_iter().map(|t| t.1).chain(attached).collect()
}

/// mkvmerge's statistics: false for a track that was encoded again.
fn is_statistic(k: &str) -> bool {
    matches!(k.split('-').next(), Some("BPS" | "NUMBER_OF_FRAMES" | "NUMBER_OF_BYTES" | "SOURCE_ID"))
}

fn uint(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0, |v, &x| v << 8 | x as u64)
}

fn attachments(r: &mut Rd, mut p: u64, end: u64, out: &mut Vec<Stream>) {
    let mut s = Stream::default();
    while p < end {
        let Some(h) = r.at(p, 12.min(end - p)) else { break };
        let Some((id, a, Some(n))) = super::tags::element(&h, 0) else { break };
        let body = p + a as u64;
        match id {
            // AttachedFile: go into it.
            0x61A7 => {
                s = Stream { kind: 't', ..Default::default() };
                p = body;
                continue;
            }
            0x466E => s.tags.push(("filename".into(), r.at(body, n).map(|b| text(&b)).unwrap_or_default())),
            0x4660 => s.tags.push(("mimetype".into(), r.at(body, n).map(|b| text(&b)).unwrap_or_default())),
            0x465C => {
                let mime = s.tags.iter().find(|t| t.0 == "mimetype").map_or(String::new(), |t| t.1.clone());
                if let Some(c) = mime.strip_prefix("image/").map(|c| if c == "jpeg" { "mjpeg" } else { c }.to_string()) {
                    (s.kind, s.codec, s.cover) = ('v', c, true);
                }
                out.push(std::mem::take(&mut s));
            }
            _ => {}
        }
        let Some(next) = body.checked_add(n) else { break };
        p = next;
    }
}

/// A track entry: its UID and what it says.
fn entry(b: &[u8]) -> (u64, Stream) {
    let mut uid = 0;
    // FlagDefault is 1 and the language English when they are not written (the specification).
    let mut s = Stream { kind: 'd', default: true, language: Some("eng".into()), ..Default::default() };
    for (id, b) in elements(b) {
        match id {
            0xD7 => s.id = uint(b),
            0x73C5 => uid = uint(b),
            0x83 => {
                s.kind = match uint(b) {
                    1 => 'v',
                    2 => 'a',
                    0x11 => 's',
                    _ => 'd',
                }
            }
            0x86 => s.codec = text(b),
            0x88 => s.default = uint(b) != 0,
            0x22B59C => s.language = Some(text(b)),
            0x536E => s.title = Some(text(b)).filter(|t| !t.is_empty()),
            0xE0 => {
                for (id, b) in elements(b) {
                    match id {
                        0xB0 => s.width = uint(b),
                        0xBA => s.height = uint(b),
                        _ => {}
                    }
                }
            }
            0xE1 => s.channels = elements(b).iter().find(|e| e.0 == 0x9F).map_or(1, |e| uint(e.1)),
            _ => {}
        }
    }
    s.language = s.language.filter(|l| l != "und" && !l.is_empty());
    let name = match s.codec.as_str() {
        "S_TEXT/UTF8" | "S_TEXT/ASCII" => "subrip",
        "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => "ass",
        "S_TEXT/WEBVTT" | "D_WEBVTT/SUBTITLES" | "D_WEBVTT/CAPTIONS" => "webvtt",
        "S_HDMV/PGS" => "hdmv_pgs_subtitle",
        "S_HDMV/TEXTST" => "hdmv_text_subtitle",
        "S_VOBSUB" => "dvd_subtitle",
        "S_DVBSUB" => "dvb_subtitle",
        "V_MPEG4/ISO/AVC" => "h264",
        "V_MPEGH/ISO/HEVC" => "hevc",
        "V_VP8" => "vp8",
        "V_VP9" => "vp9",
        "V_AV1" => "av1",
        "A_OPUS" => "opus",
        "A_VORBIS" => "vorbis",
        "A_FLAC" => "flac",
        "A_AC3" => "ac3",
        "A_EAC3" => "eac3",
        "A_DTS" => "dts",
        "A_MPEG/L3" => "mp3",
        c if c.starts_with("A_AAC") => "aac",
        c if c.starts_with("A_PCM") => "pcm",
        c => c,
    };
    if name != s.codec && !s.codec.starts_with(['V', 'A']) {
        s.kind = 's';
    }
    s.codec = name.to_string();
    (uid, s)
}

// ------------------------------------------------------------------ MP3, FLAC, Ogg

/// The sound, and its cover picture if it has one.
fn sound(r: &mut Rd, head: &[u8]) -> Vec<Stream> {
    let mut out = vec![Stream { kind: 'a', ..Default::default() }];
    let cover = match head[0] {
        b'I' => id3_cover(r),
        b'f' => flac_cover(r),
        _ => {
            let b = ogg_comments(r);
            let key = b"METADATA_BLOCK_PICTURE=";
            let mut tags = super::tags::comments(b.strip_prefix(b"OpusTags").or(b.strip_prefix(b"\x03vorbis")).unwrap_or(&[]));
            let mut take = |k: &str| tags.iter().position(|t| t.0.eq_ignore_ascii_case(k)).map(|i| tags.remove(i).1);
            take("encoder");
            (out[0].language, out[0].title) = (take("language"), take("title"));
            out[0].tags = tags;
            b.windows(key.len()).any(|w| w.eq_ignore_ascii_case(key)).then_some("picture")
        }
    };
    out.extend(cover.map(|c| Stream { kind: 'v', codec: c.into(), cover: true, ..Default::default() }));
    out
}

/// The second packet of an Ogg file: its comments. Read to at most 1 MiB.
fn ogg_comments(r: &mut Rd) -> Vec<u8> {
    let b = r.at(0, r.size.min(MAX)).unwrap_or_default();
    let (mut p, mut packet, mut done) = (0, vec![], 0);
    while let Some(h) = b.get(p..p + 27).filter(|h| h.starts_with(b"OggS")) {
        let Some(lacing) = b.get(p + 27..p + 27 + h[26] as usize) else { break };
        p += 27 + lacing.len();
        for &n in lacing {
            packet.extend(b.get(p..(p + n as usize).min(b.len())).unwrap_or(&[]));
            p += n as usize;
            if n < 255 {
                done += 1;
                if done == 2 {
                    return packet;
                }
                packet.clear();
            }
        }
    }
    packet
}

fn flac_cover(r: &mut Rd) -> Option<&'static str> {
    let mut p = 4;
    loop {
        let h = r.at(p, 4)?;
        let n = u32::from_be_bytes([0, h[1], h[2], h[3]]) as u64;
        if h[0] & 0x7F == 6 {
            return Some(match r.at(p + 4, n.min(64)) {
                Some(b) if b.windows(9).any(|w| w == b"image/png") => "png",
                Some(b) if b.windows(8).any(|w| w == b"image/jp") => "mjpeg",
                _ => "picture",
            });
        }
        if h[0] & 0x80 != 0 {
            return None;
        }
        p += 4 + n;
    }
}

/// The `APIC` (`PIC` in version 2.2) frame of an ID3v2 tag.
fn id3_cover(r: &mut Rd) -> Option<&'static str> {
    let h = r.at(0, 10)?;
    let safe = |b: &[u8]| b.iter().fold(0u64, |v, &x| v << 7 | (x & 0x7F) as u64);
    let (version, end) = (h[3], 10 + safe(&h[6..10]));
    let mut p = 10;
    while p + 10 < end {
        let h = r.at(p, 10)?;
        let (name, n, head) = match version {
            2 => (&h[..3], u32::from_be_bytes([0, h[3], h[4], h[5]]) as u64, 6),
            3 => (&h[..4], u32::from_be_bytes(h[4..8].try_into().unwrap()) as u64, 10),
            _ => (&h[..4], safe(&h[4..8]), 10),
        };
        if matches!(name, b"APIC" | b"PIC") {
            let b = r.at(p + head, n.min(64))?;
            return Some(if b.windows(3).any(|w| w.eq_ignore_ascii_case(b"png")) { "png" } else { "mjpeg" });
        }
        if h[0] == 0 {
            return None;
        }
        p += head + n;
    }
    None
}
