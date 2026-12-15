//! A file's own tags (title, artist, comment, date...): read from MP4/MOV (`ilst`, `mdta`),
//! Matroska (`Title`, `Tags`), MP3 (ID3), FLAC (Vorbis comments) and WAV (`LIST INFO`), under
//! FFmpeg's names, and written for WAV, FLAC and Ogg. [`super::mux::udta`] and
//! [`super::mkvmux`] write the others.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// The largest tag element read; covers inside are skipped, text is far smaller.
const MAX: u64 = 16 << 20;

/// The global tags of `path`, in file order; empty when it has none. An Ogg file's are its
/// stream's ([`super::streams`]), as in FFmpeg.
/// Damage is not an error here: the tags that can be read are returned.
pub fn global(path: &Path) -> Vec<(String, String)> {
    let mut tags = all(path);
    // What describes the old file, not its contents.
    tags.retain(|(k, _)| {
        let k = k.to_ascii_lowercase();
        !matches!(k.as_str(), "encoder" | "encoding_tool" | "major_brand" | "minor_version" | "compatible_brands" | "duration" | "creation_time")
    });
    for t in &mut tags {
        t.0 = if t.0.chars().any(|c| c.is_ascii_lowercase()) { std::mem::take(&mut t.0) } else { t.0.to_ascii_lowercase() };
    }
    tags
}

/// Every global tag, with what the file says of itself (brands, date, writer): what ffprobe
/// lists.
pub fn all(path: &Path) -> Vec<(String, String)> {
    let Ok(mut f) = File::open(path) else { return vec![] };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut head = [0u8; 8];
    if f.read_exact(&mut head).is_err() {
        return vec![];
    }
    match &head[..4] {
        [0x1A, 0x45, 0xDF, 0xA3] => matroska(&mut f, size),
        [b'I', b'D', b'3', _] => id3(&mut f),
        b"fLaC" => flac(&mut f, size),
        b"RIFF" => wav(&mut f, size),
        b"OggS" => vec![],
        // An MP3 without ID3v2 may end in the old 128-byte tag.
        [0xFF, ..] => id3v1(&mut f, size),
        _ => {
            let mut out = vec![];
            // `ftyp`: the brand, its version and the compatible ones.
            let n = u32::from_be_bytes(head[..4].try_into().unwrap()) as u64;
            if let Some(b) = (&head[4..] == b"ftyp" && (16..4096).contains(&n)).then(|| at(&mut f, 8, n - 8)).flatten() {
                let s = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
                out.push(("major_brand".into(), s(&b[..4])));
                out.push(("minor_version".into(), u32::from_be_bytes(b[4..8].try_into().unwrap()).to_string()));
                out.push(("compatible_brands".into(), s(&b[8..])));
            }
            out.extend(mp4(&mut f, size));
            out
        }
    }
}

fn at(f: &mut File, pos: u64, n: u64) -> Option<Vec<u8>> {
    if n > MAX {
        return None;
    }
    let mut b = vec![0; n as usize];
    f.seek(SeekFrom::Start(pos)).ok()?;
    f.read_exact(&mut b).ok()?;
    Some(b)
}

// ------------------------------------------------------------------ MP4

/// The child box `name` of `b` (a box body): its body.
fn child<'a>(b: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    super::mp4::children(b).into_iter().find(|(n, _)| n == name).map(|(_, b)| b)
}

fn mp4(f: &mut File, size: u64) -> Vec<(String, String)> {
    // The top-level boxes: only `moov` matters.
    let mut pos = 0u64;
    while pos + 8 <= size {
        let Some(h) = at(f, pos, 16.min(size - pos)) else { return vec![] };
        let (mut len, mut hdr) = (u32::from_be_bytes(h[..4].try_into().unwrap()) as u64, 8);
        if len == 1 && h.len() == 16 {
            len = u64::from_be_bytes(h[8..16].try_into().unwrap());
            hdr = 16;
        } else if len == 0 {
            len = size - pos;
        }
        if len < hdr || pos.checked_add(len).is_none_or(|e| e > size) {
            return vec![];
        }
        if &h[4..8] == b"moov" {
            return at(f, pos + hdr, len - hdr).map(|m| moov_tags(&m)).unwrap_or_default();
        }
        pos += len;
    }
    vec![]
}

fn moov_tags(moov: &[u8]) -> Vec<(String, String)> {
    // `moov/udta/meta/ilst` (iTunes) or `moov/meta` (mdta: names in `keys`).
    let metas = [child(moov, b"udta").and_then(|u| child(u, b"meta")), child(moov, b"meta")];
    let mut out = vec![];
    for meta in metas.into_iter().flatten() {
        // A full box in MP4 (4 bytes of version first), a plain one in QuickTime.
        let meta = if meta.get(4..8) == Some(b"hdlr") { meta } else { meta.get(4..).unwrap_or(&[]) };
        let Some(ilst) = child(meta, b"ilst") else { continue };
        let keys: Vec<String> = child(meta, b"keys")
            .and_then(|k| k.get(8..))
            .map(|k| super::mp4::children(k).into_iter().map(|(_, b)| String::from_utf8_lossy(b).into_owned()).collect())
            .unwrap_or_default();
        for (name, item) in super::mp4::children(ilst) {
            let key = if keys.is_empty() {
                match itunes(&name) {
                    Some(k) => k.to_string(),
                    None => continue,
                }
            } else {
                match keys.get((u32::from_be_bytes(name) as usize).wrapping_sub(1)) {
                    Some(k) => k.clone(),
                    None => continue,
                }
            };
            // `data`: type (1: UTF-8), locale, value.
            let body = child(item, b"data").filter(|d| d.len() > 8);
            if let Some(v) = body.and_then(|d| number(&name, &d[8..])) {
                out.push((key, v));
                continue;
            }
            if let Some(d) = child(item, b"data").filter(|d| d.len() >= 8 && d[..4] == [0, 0, 0, 1]) {
                out.push((key, String::from_utf8_lossy(&d[8..]).into_owned()));
            }
        }
    }
    out
}

/// FFmpeg's name of an iTunes atom ([`super::mux::udta`] writes the same ones).
fn itunes(n: &[u8; 4]) -> Option<&'static str> {
    Some(match n {
        b"\xa9nam" => "title",
        b"\xa9ART" => "artist",
        b"aART" => "album_artist",
        b"\xa9alb" => "album",
        b"\xa9cmt" => "comment",
        b"\xa9day" => "date",
        b"\xa9gen" => "genre",
        b"\xa9wrt" => "composer",
        b"cprt" => "copyright",
        b"desc" => "description",
        b"ldes" => "synopsis",
        b"\xa9grp" => "grouping",
        b"\xa9lyr" => "lyrics",
        b"\xa9too" => "encoder",
        b"tvsh" => "show",
        b"keyw" => "keywords",
        b"trkn" => "track",
        b"disk" => "disc",
        b"tvnn" => "network",
        b"tven" => "episode_id",
        b"cpil" => "compilation",
        b"pgap" => "gapless_playback",
        b"hdvd" => "hd_video",
        b"stik" => "media_type",
        b"tvsn" => "season_number",
        b"tves" => "episode_sort",
        _ => return None,
    })
}

/// The atoms that hold numbers: `3/9` for a track of a disc, a whole number for the others.
fn number(name: &[u8; 4], v: &[u8]) -> Option<String> {
    match name {
        b"trkn" | b"disk" => {
            let at = |p: usize| v.get(p..p + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]));
            Some(if at(4) > 0 { format!("{}/{}", at(2), at(4)) } else { at(2).to_string() })
        }
        b"cpil" | b"pgap" | b"hdvd" | b"stik" | b"tvsn" | b"tves" => Some(v.iter().take(8).fold(0u64, |n, &b| n << 8 | b as u64).to_string()),
        _ => None,
    }
}

// ------------------------------------------------------------------ dates

/// Seconds between 1904 (MP4) and 1970.
pub(super) const MAC_EPOCH: u64 = 2_082_844_800;
/// Seconds between 1970 and 2001 (Matroska).
pub(super) const MKV_EPOCH: i64 = 978_307_200;

/// The Unix time of a `creation_time`: `YYYY-MM-DD[T ]HH:MM:SS[.frac][Z]`, or a date alone.
pub fn parse_date(v: &str) -> Option<i64> {
    let v = v.trim().trim_end_matches(['Z', 'z']);
    let (d, t) = v.split_once(['T', 't', ' ']).unwrap_or((v, "00:00:00"));
    let d: Vec<i64> = d.split('-').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let t: Vec<f64> = t.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let (&[y, m, d], &[hh, mm, ss]) = (&d[..], &t[..]) else { return None };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || !(0.0..24.0).contains(&hh) || !(0.0..60.0).contains(&mm) || !(0.0..61.0).contains(&ss) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + (hh * 3600.0 + mm * 60.0 + ss) as i64)
}

// ------------------------------------------------------------------ ID3

/// The text frames of an ID3v2 tag, by FFmpeg's names (measured by writing them with it).
fn id3(f: &mut File) -> Vec<(String, String)> {
    let Some(h) = at(f, 0, 10) else { return vec![] };
    let safe = |b: &[u8]| b.iter().fold(0u64, |v, &x| v << 7 | (x & 0x7F) as u64);
    let Some(b) = at(f, 10, safe(&h[6..10])) else { return vec![] };
    let version = h[3];
    let mut out: Vec<(String, String)> = vec![];
    let mut p = 0usize;
    while p + 10 <= b.len() && b[p] != 0 {
        let (name, n, head) = match version {
            2 => (&b[p..p + 3], u32::from_be_bytes([0, b[p + 3], b[p + 4], b[p + 5]]) as usize, 6),
            3 => (&b[p..p + 4], u32::from_be_bytes(b[p + 4..p + 8].try_into().unwrap()) as usize, 10),
            _ => (&b[p..p + 4], safe(&b[p + 4..p + 8]) as usize, 10),
        };
        let Some(body) = b.get(p + head..(p + head).saturating_add(n)) else { break };
        p += head + n;
        let Some((&enc, body)) = body.split_first() else { continue };
        let key = match name {
            b"TIT2" | b"TT2" => "title",
            b"TPE1" | b"TP1" => "artist",
            b"TPE2" | b"TP2" => "album_artist",
            b"TALB" | b"TAL" => "album",
            b"TCOM" | b"TCM" => "composer",
            b"TCON" | b"TCO" => "genre",
            b"TCOP" | b"TCR" => "copyright",
            b"TRCK" | b"TRK" => "track",
            b"TPOS" | b"TPA" => "disc",
            b"TDRC" | b"TYER" | b"TYE" | b"TDRL" => "date",
            b"TENC" | b"TEN" => "encoded_by",
            b"TPUB" | b"TPB" => "publisher",
            b"TLAN" | b"TLA" => "language",
            b"TPE3" => "performer",
            b"COMM" | b"COM" | b"USLT" | b"ULT" | b"TXXX" | b"TXX" => "",
            _ => continue,
        };
        let parts = |b: &[u8]| id3_text(enc, b);
        let (k, v) = match name {
            b"TXXX" | b"TXX" => {
                let mut t = parts(body).into_iter();
                let (Some(k), Some(v)) = (t.next(), t.next()) else { continue };
                (if k == "USLT" { "lyrics".into() } else { k }, v)
            }
            b"COMM" | b"COM" | b"USLT" | b"ULT" => {
                // A language, a description, the text. Players' own comments have a description.
                let t = parts(body.get(3..).unwrap_or(&[]));
                let Some(v) = t.get(1).or(t.first()).cloned() else { continue };
                if name[0] == b'C' && t.len() > 1 && !t[0].is_empty() {
                    continue;
                }
                (if name[0] == b'C' { "comment" } else { "lyrics" }.to_string(), v)
            }
            _ => (key.to_string(), parts(body).into_iter().next().unwrap_or_default()),
        };
        let v = if k == "genre" { id3_genre(&v) } else { v };
        if !v.is_empty() && !out.iter().any(|t| t.0 == k) {
            out.push((k, v));
        }
    }
    out
}

/// The strings of a frame: Latin-1, UTF-16 with a mark, UTF-16BE or UTF-8, each ended by zero.
fn id3_text(enc: u8, b: &[u8]) -> Vec<String> {
    match enc {
        1 | 2 => {
            let mut out = vec![];
            let mut le = false;
            let mut cur: Vec<u16> = vec![];
            for c in b.chunks_exact(2) {
                match if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) } {
                    0 => out.push(String::from_utf16_lossy(&std::mem::take(&mut cur))),
                    0xFEFF => {}
                    0xFFFE => le = !le,
                    x => cur.push(x),
                }
            }
            if !cur.is_empty() {
                out.push(String::from_utf16_lossy(&cur));
            }
            out
        }
        _ => {
            let b = b.strip_suffix(&[0]).unwrap_or(b);
            b.split(|&x| x == 0).map(|s| if enc == 0 { s.iter().map(|&c| c as char).collect() } else { String::from_utf8_lossy(s).into_owned() }).collect()
        }
    }
}

/// `(17)` and `17` are numbers of the ID3v1 list; names stay as they are.
fn id3_genre(v: &str) -> String {
    let n = v.trim_start_matches('(').split(')').next().unwrap_or(v);
    n.parse::<usize>().ok().and_then(|i| GENRES.get(i)).map_or(v.to_string(), |g| g.to_string())
}

/// The genres of ID3v1's own list.
const GENRES: [&str; 80] = [
    "Blues",
    "Classic Rock",
    "Country",
    "Dance",
    "Disco",
    "Funk",
    "Grunge",
    "Hip-Hop",
    "Jazz",
    "Metal",
    "New Age",
    "Oldies",
    "Other",
    "Pop",
    "R&B",
    "Rap",
    "Reggae",
    "Rock",
    "Techno",
    "Industrial",
    "Alternative",
    "Ska",
    "Death Metal",
    "Pranks",
    "Soundtrack",
    "Euro-Techno",
    "Ambient",
    "Trip-Hop",
    "Vocal",
    "Jazz+Funk",
    "Fusion",
    "Trance",
    "Classical",
    "Instrumental",
    "Acid",
    "House",
    "Game",
    "Sound Clip",
    "Gospel",
    "Noise",
    "AlternRock",
    "Bass",
    "Soul",
    "Punk",
    "Space",
    "Meditative",
    "Instrumental Pop",
    "Instrumental Rock",
    "Ethnic",
    "Gothic",
    "Darkwave",
    "Techno-Industrial",
    "Electronic",
    "Pop-Folk",
    "Eurodance",
    "Dream",
    "Southern Rock",
    "Comedy",
    "Cult",
    "Gangsta",
    "Top 40",
    "Christian Rap",
    "Pop/Funk",
    "Jungle",
    "Native American",
    "Cabaret",
    "New Wave",
    "Psychadelic",
    "Rave",
    "Showtunes",
    "Trailer",
    "Lo-Fi",
    "Tribal",
    "Acid Punk",
    "Acid Jazz",
    "Polka",
    "Retro",
    "Musical",
    "Rock & Roll",
    "Hard Rock",
];

fn id3v1(f: &mut File, size: u64) -> Vec<(String, String)> {
    let Some(b) = size.checked_sub(128).and_then(|p| at(f, p, 128)).filter(|b| b.starts_with(b"TAG")) else { return vec![] };
    let mut out = vec![];
    for (k, r) in [("title", 3..33), ("artist", 33..63), ("album", 63..93), ("date", 93..97), ("comment", 97..127)] {
        let v: String = b[r].iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
        if !v.trim().is_empty() {
            out.push((k.to_string(), v.trim_end().to_string()));
        }
    }
    if b[125] == 0 && b[126] != 0 {
        out.push(("track".into(), b[126].to_string()));
    }
    out.extend(GENRES.get(b[127] as usize).map(|g| ("genre".to_string(), g.to_string())));
    out
}

// ------------------------------------------------------------------ Vorbis comments (FLAC, Ogg)

/// FFmpeg's names of the comments that have another one.
const VORBIS: [(&str, &str); 4] = [("album_artist", "ALBUMARTIST"), ("comment", "DESCRIPTION"), ("track", "TRACKNUMBER"), ("disc", "DISCNUMBER")];

/// The `KEY=value` list of a comment header: a vendor string, a count, the comments.
pub(super) fn comments(b: &[u8]) -> Vec<(String, String)> {
    fn one<'a>(b: &mut &'a [u8]) -> Option<&'a [u8]> {
        let n = u32::from_le_bytes(b.get(..4)?.try_into().ok()?) as usize;
        let v = b.get(4..4usize.checked_add(n)?)?;
        *b = &b[4 + n..];
        Some(v)
    }
    let mut b = b;
    let mut out: Vec<(String, String)> = vec![];
    let Some(n) = one(&mut b).and_then(|_| b.get(..4)).map(|n| u32::from_le_bytes(n.try_into().unwrap())) else { return out };
    b = &b[4..];
    for _ in 0..n.min(65_536) {
        let Some(c) = one(&mut b) else { break };
        let c = String::from_utf8_lossy(c).into_owned();
        let Some((k, v)) = c.split_once('=') else { continue };
        if k.eq_ignore_ascii_case("METADATA_BLOCK_PICTURE") {
            continue;
        }
        let k = VORBIS.iter().find(|x| x.1.eq_ignore_ascii_case(k)).map_or(k, |x| x.0);
        match out.iter_mut().find(|t| t.0.eq_ignore_ascii_case(k)) {
            Some(t) => t.1 += &format!(";{v}"),
            None => out.push((k.to_string(), v.to_string())),
        }
    }
    out
}

fn flac(f: &mut File, size: u64) -> Vec<(String, String)> {
    let mut p = 4u64;
    while p + 4 <= size {
        let Some(h) = at(f, p, 4) else { break };
        let n = u32::from_be_bytes([0, h[1], h[2], h[3]]) as u64;
        if h[0] & 0x7F == 4 {
            return at(f, p + 4, n).map(|b| comments(&b)).unwrap_or_default();
        }
        if h[0] & 0x80 != 0 {
            break;
        }
        p += 4 + n;
    }
    vec![]
}

/// A comment header with `tags`. `first`: comments written before them.
pub fn vorbis(vendor: &str, first: &[(&str, &str)], tags: &[(String, String)]) -> Vec<u8> {
    let mut b = (vendor.len() as u32).to_le_bytes().to_vec();
    b.extend(vendor.as_bytes());
    let all: Vec<String> = first
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .chain(tags.iter().map(|(k, v)| format!("{}={v}", VORBIS.iter().find(|x| x.0.eq_ignore_ascii_case(k)).map_or(k.as_str(), |x| x.1))))
        .collect();
    b.extend((all.len() as u32).to_le_bytes());
    for c in all {
        b.extend((c.len() as u32).to_le_bytes());
        b.extend(c.as_bytes());
    }
    b
}

// ------------------------------------------------------------------ WAV

/// The `LIST INFO` chunks FFmpeg writes and reads, in its order.
const INFO: [(&str, &[u8; 4]); 12] = [
    ("artist", b"IART"),
    ("comment", b"ICMT"),
    ("copyright", b"ICOP"),
    ("date", b"ICRD"),
    ("genre", b"IGNR"),
    ("language", b"ILNG"),
    ("title", b"INAM"),
    ("album", b"IPRD"),
    ("track", b"IPRT"),
    ("encoder", b"ISFT"),
    ("timecode", b"ISMP"),
    ("encoded_by", b"ITCH"),
];

fn wav(f: &mut File, size: u64) -> Vec<(String, String)> {
    let mut out = vec![];
    let mut p = 12u64;
    while p + 8 <= size {
        let Some(h) = at(f, p, 8) else { break };
        let n = u32::from_le_bytes(h[4..].try_into().unwrap()) as u64;
        if &h[..4] == b"LIST" {
            let b = at(f, p + 8, n.min(size - p - 8)).unwrap_or_default();
            let mut b = b.strip_prefix(b"INFO").unwrap_or(&[]);
            while b.len() >= 8 {
                let n = u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize;
                let Some(v) = b.get(8..8usize.saturating_add(n)) else { break };
                if let Some((k, _)) = INFO.iter().find(|x| x.1 == &b[..4]) {
                    out.push((k.to_string(), text(v)));
                }
                b = b.get(8 + n + n % 2..).unwrap_or(&[]);
            }
        }
        p += 8 + n + n % 2;
    }
    out
}

/// The `LIST INFO` chunk of `tags`; nothing when no key of theirs has a place in it (FFmpeg
/// leaves the others out too).
pub fn riff_info(tags: &[(String, String)]) -> Vec<u8> {
    let mut b = vec![];
    for (k, id) in INFO.iter().filter(|x| x.0 != "encoder") {
        if let Some((_, v)) = tags.iter().rev().find(|t| t.0.eq_ignore_ascii_case(k)) {
            b.extend(*id);
            b.extend((v.len() as u32 + 1).to_le_bytes());
            b.extend(v.as_bytes());
            b.push(0);
            b.resize(b.len() + b.len() % 2, 0);
        }
    }
    if b.is_empty() {
        return b;
    }
    [b"LIST", &(b.len() as u32 + 4).to_le_bytes()[..], b"INFO", &b].concat()
}

// ------------------------------------------------------------------ Matroska

/// An element at `pos` of `b`: id, start of its body, its size (None: unknown).
pub(super) fn element(b: &[u8], pos: usize) -> Option<(u32, usize, Option<u64>)> {
    let first = *b.get(pos)?;
    let n = first.leading_zeros() as usize + 1;
    if n > 4 {
        return None;
    }
    let id = b.get(pos..pos + n)?.iter().fold(0u32, |v, &x| v << 8 | x as u32);
    let p = pos + n;
    let l = *b.get(p)?;
    let m = l.leading_zeros() as usize + 1;
    if m > 8 {
        return None;
    }
    let raw = b.get(p..p + m)?;
    let size = raw[1..].iter().fold((l as u64) & ((1u64 << (8 - m)) - 1), |v, &x| v << 8 | x as u64);
    let unknown = size == (1u64 << (7 * m)) - 1;
    Some((id, p + m, (!unknown).then_some(size)))
}

/// The children of an element's body.
pub(super) fn elements(b: &[u8]) -> Vec<(u32, &[u8])> {
    let (mut v, mut p) = (vec![], 0);
    while let Some((id, a, Some(n))) = element(b, p) {
        let Some(body) = usize::try_from(n).ok().and_then(|n| b.get(a..a.checked_add(n)?)) else { break };
        v.push((id, body));
        p = a + body.len();
    }
    v
}

pub(super) fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_end_matches('\0').to_string()
}

fn matroska(f: &mut File, size: u64) -> Vec<(String, String)> {
    let mut out = vec![];
    let mut pos = 0u64;
    let mut in_segment = false;
    while pos < size {
        let Some(h) = at(f, pos, 12.min(size - pos)) else { break };
        let Some((id, a, n)) = element(&h, 0) else { break };
        let body = pos + a as u64;
        match (id, n) {
            (0x18538067, _) if !in_segment => {
                in_segment = true;
                pos = body;
                continue;
            }
            (0x1549A966, Some(n)) => {
                for (id, b) in at(f, body, n).as_deref().map(elements).unwrap_or_default() {
                    if id == 0x7BA9 {
                        out.push(("title".into(), text(b)));
                    }
                }
            }
            (0x1254C367, Some(n)) => {
                for (_, tag) in at(f, body, n).as_deref().map(elements).unwrap_or_default().into_iter().filter(|e| e.0 == 0x7373) {
                    let parts = elements(tag);
                    // Tags of one track, chapter or attachment are not the file's.
                    let targeted = parts
                        .iter()
                        .filter(|e| e.0 == 0x63C0)
                        .flat_map(|e| elements(e.1))
                        .any(|(id, b)| matches!(id, 0x63C5 | 0x63C4 | 0x63C6 | 0x63C9) && b.iter().any(|&x| x != 0));
                    if targeted {
                        continue;
                    }
                    for (_, s) in parts.iter().filter(|e| e.0 == 0x67C8) {
                        let s = elements(s);
                        let get = |id: u32| s.iter().find(|e| e.0 == id).map(|e| text(e.1));
                        if let (Some(k), Some(v)) = (get(0x45A3), get(0x4487)) {
                            out.push((k, v));
                        }
                    }
                }
            }
            _ => {}
        }
        // An element of unknown size (a live stream's cluster): nothing after it can be found.
        let Some(n) = n else { break };
        let Some(next) = body.checked_add(n) else { break };
        pos = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for (t, s) in [(0, "1970-01-01T00:00:00.000000Z"), (951_782_400, "2000-02-29T00:00:00Z"), (1_577_934_245, "2020-01-02T03:04:05.000000Z")] {
            assert_eq!(parse_date(s), Some(t));
        }
        assert_eq!(parse_date("2020-01-02 03:04:05"), Some(1_577_934_245));
        assert_eq!(parse_date("2020-01-02"), Some(1_577_923_200));
        assert!(parse_date("now").is_none() && parse_date("2020-13-02").is_none());
    }

    #[test]
    fn comments_and_info_come_back_as_written() {
        let t: Vec<(String, String)> =
            [("title", "Añ"), ("track", "3/9"), ("comment", "c"), ("album_artist", "x"), ("foo", "bar")].map(|(a, b)| (a.into(), b.into())).into();
        assert_eq!(comments(&vorbis("v", &[], &t)), t);
        assert!(comments(&[255; 12]).is_empty());
        let i = riff_info(&t);
        assert_eq!(i.len() % 2, 0);
        assert_eq!(&i[..4], b"LIST");
        assert!(riff_info(&t[3..]).is_empty());
        assert_eq!(id3_text(1, b"\xff\xfea\0\0\0b\0"), ["a", "b"]);
        assert_eq!(id3_text(0, b"\xe9\0"), ["é"]);
        assert_eq!((id3_genre("(17)"), id3_genre("Pop"), id3_genre("2000")), ("Rock".into(), "Pop".into(), "2000".into()));
    }

    #[test]
    fn mp4_tags_come_back_as_written() {
        let meta: Vec<(String, String)> = [("title", "A title"), ("artist", "Añ"), ("comment", "c")].map(|(a, b)| (a.to_string(), b.to_string())).into();
        for mdta in [false, true] {
            assert_eq!(moov_tags(&crate::media::mux::udta(&meta, mdta)), meta, "mdta {mdta}");
        }
        assert!(moov_tags(&[0, 0, 0, 200, b'u', b'd', b't', b'a']).is_empty());
    }

    #[test]
    fn damaged_files_give_no_tags() {
        let d = std::env::temp_dir().join(format!("retina-tags-{}", std::process::id()));
        for b in [&b""[..], b"\0\0\0\x01moov", b"\x1A\x45\xDF\xA3\xff\xff\xff\xff\xff\xff", b"\0\0\0\x09moovx"] {
            std::fs::write(&d, b).unwrap();
            assert!(global(&d).is_empty());
        }
        std::fs::remove_file(&d).ok();
        assert!(global(Path::new("/nonexistent")).is_empty());
    }
}
