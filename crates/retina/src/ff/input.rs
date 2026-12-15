//! Inputs: containers (MP4/MOV/WebM/MKV), audio files (WAV/MP3/FLAC/OGG), images and image
//! sequences (`%03d`), the concat demuxer and a few `lavfi` sources. Each stream is decoded
//! on its own thread into a bounded channel of frames in presentation order.

use super::args::{unsupported, Input};
use super::filter::*;
use crate::media::decode::Video;
use crate::media::frame::Yuv;
use crate::media::mp4::Mp4;
use crate::media::streams::Stream;
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender};

/// Facts about an input stream, for the graph, the banner and `probe`.
#[derive(Clone, Debug)]
pub struct InStream {
    pub media: Media,
    pub info: PadInfo,
    pub codec: String,
    /// Index of the stream in its file (FFmpeg's `#0:1`).
    pub index: usize,
    /// Where it starts on the file's timeline.
    pub start: f64,
    /// Seconds of the stream (for the banner).
    pub duration: f64,
    pub frames: usize,
}

pub enum Kind {
    Container {
        path: PathBuf,
    },
    AudioFile {
        path: PathBuf,
    },
    /// Pictures in order, one frame each, at `rate`.
    Images {
        files: Vec<PathBuf>,
        rate: Q,
        looped: bool,
    },
    Concat {
        files: Vec<PathBuf>,
    },
    /// `-stream_loop`: a file played again and again, `times` times more (None: without end).
    Loop {
        file: Box<Kind>,
        times: Option<u64>,
    },
    Lavfi {
        spec: String,
    },
    /// Concatenated PNG/JPEG pictures on a stream (`-f image2pipe -i -`).
    Pipe {
        reader: std::sync::Mutex<Box<dyn std::io::Read + Send>>,
        first: std::sync::Mutex<Option<Img>>,
        rate: Q,
    },
    /// Raw pictures of a known size and pixel format (`-f rawvideo -pix_fmt rgba -s WxH -i -`).
    Raw {
        reader: std::sync::Mutex<Box<dyn std::io::Read + Send>>,
        pix: RawPix,
        rate: Q,
    },
}

/// Pixel formats of rawvideo input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RawPix {
    Rgba,
    Bgra,
    Argb,
    Rgb24,
    Bgr24,
    Gray,
    Yuv420p,
}

impl RawPix {
    fn parse(s: &str) -> Option<RawPix> {
        Some(match s {
            "rgba" => RawPix::Rgba,
            "bgra" => RawPix::Bgra,
            "argb" => RawPix::Argb,
            "rgb24" => RawPix::Rgb24,
            "bgr24" => RawPix::Bgr24,
            "gray" | "gray8" => RawPix::Gray,
            "yuv420p" | "yuvj420p" => RawPix::Yuv420p,
            _ => return None,
        })
    }
    fn frame_bytes(&self, w: usize, h: usize) -> usize {
        match self {
            RawPix::Rgba | RawPix::Bgra | RawPix::Argb => w * h * 4,
            RawPix::Rgb24 | RawPix::Bgr24 => w * h * 3,
            RawPix::Gray => w * h,
            RawPix::Yuv420p => w * h + 2 * w.div_ceil(2) * h.div_ceil(2),
        }
    }
    fn pix(&self) -> Pix {
        match self {
            RawPix::Rgba | RawPix::Bgra | RawPix::Argb => Pix::Rgba,
            RawPix::Rgb24 | RawPix::Bgr24 => Pix::Rgb24,
            RawPix::Gray => Pix::Gray,
            RawPix::Yuv420p => Pix::Yuv420p,
        }
    }
    fn image(&self, w: usize, h: usize, mut d: Vec<u8>) -> Img {
        match self {
            RawPix::Bgra => d.chunks_exact_mut(4).for_each(|p| p.swap(0, 2)),
            RawPix::Argb => d.chunks_exact_mut(4).for_each(|p| p.rotate_left(1)),
            RawPix::Bgr24 => d.chunks_exact_mut(3).for_each(|p| p.swap(0, 2)),
            _ => {}
        }
        if *self == RawPix::Yuv420p {
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            let v = d.split_off(w * h + cw * ch);
            let u = d.split_off(w * h);
            return Img::Yuv(Yuv { w, h, y: d, u, v });
        }
        Img::Packed { pix: self.pix(), w, h, data: d }
    }
}

fn open_stream(path: &str) -> Result<Box<dyn std::io::Read + Send>> {
    if matches!(path, "-" | "pipe:" | "pipe:0" | "/dev/stdin") {
        return Ok(Box::new(std::io::BufReader::with_capacity(1 << 20, std::io::stdin())));
    }
    let f = std::fs::File::open(path).with_context(|| format!("{path}: No such file or directory"))?;
    Ok(Box::new(std::io::BufReader::with_capacity(1 << 20, f)))
}

pub fn is_stdin(path: &str) -> bool {
    matches!(path, "-" | "pipe:" | "pipe:0" | "/dev/stdin")
}

/// The most that is kept of a file read from standard input.
const MAX_SPOOL: u64 = 16 << 30;

/// `-i -` with a whole file on standard input: it is kept in a temporary file, because reading
/// one means going back and forth in it. Pictures, raw samples and lists are read as they come
/// (None).
pub fn spool(spec: &Input) -> Result<Option<super::stage::Staged>> {
    use std::io::{BufRead, Read};
    if !is_stdin(&spec.path) || spec.format.as_deref().is_some_and(|f| f.ends_with("pipe") || matches!(f, "rawvideo" | "concat" | "lavfi" | "image2")) {
        return Ok(None);
    }
    let mut stdin = std::io::stdin().lock();
    let head = stdin.fill_buf()?;
    let end = match head {
        [] => bail!("{}: standard input is empty", spec.path),
        [0x89, b'P', b'N', b'G', ..] | [0xFF, 0xD8, ..] => return Ok(None),
        [b'R', b'I', b'F', b'F', ..] => "wav",
        [b'I', b'D', b'3', ..] | [0xFF, ..] => "mp3",
        [b'f', b'L', b'a', b'C', ..] => "flac",
        [b'O', b'g', b'g', b'S', ..] => "ogg",
        [0x1A, 0x45, 0xDF, 0xA3, ..] => "mkv",
        _ => "mp4",
    };
    let kept = super::stage::Staged::spool(end)?;
    let mut f = std::fs::File::create(kept.path())?;
    if std::io::copy(&mut (&mut stdin).take(MAX_SPOOL + 1), &mut f)? > MAX_SPOOL {
        return Err(unsupported(format!("{}: more than {} GiB on standard input; give the file by its name", spec.path, MAX_SPOOL >> 30)));
    }
    Ok(Some(kept))
}

/// Read exactly `n` bytes, or None at a clean end of stream.
fn read_exact_or_end(r: &mut dyn std::io::Read, buf: &mut [u8]) -> Result<bool> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    if got == 0 {
        return Ok(false);
    }
    if got < buf.len() {
        bail!("truncated picture at the end of the stream ({got} of {} bytes)", buf.len());
    }
    Ok(true)
}

/// The next PNG or JPEG file of a concatenated stream (image2pipe), or None at its end.
fn next_picture(r: &mut dyn std::io::Read) -> Result<Option<Vec<u8>>> {
    let mut head = [0u8; 2];
    if !read_exact_or_end(r, &mut head)? {
        return Ok(None);
    }
    let mut out = head.to_vec();
    let mut take = |out: &mut Vec<u8>, n: usize| -> Result<()> {
        let at = out.len();
        out.resize(at + n, 0);
        if !read_exact_or_end(r, &mut out[at..])? {
            bail!("truncated picture in the stream");
        }
        Ok(())
    };
    if head == [0x89, b'P'] {
        take(&mut out, 6)?;
        loop {
            let at = out.len();
            take(&mut out, 8)?;
            let len = u32::from_be_bytes(out[at..at + 4].try_into().unwrap()) as usize;
            let ty = out[at + 4..at + 8].to_vec();
            if len > 1 << 30 {
                bail!("PNG chunk too large in the stream");
            }
            take(&mut out, len + 4)?;
            if ty == b"IEND" {
                return Ok(Some(out));
            }
        }
    }
    if head == [0xFF, 0xD8] {
        // Marker segments up to the scan, then entropy-coded data up to EOI. A marker may be
        // preceded by any number of 0xFF fill bytes.
        loop {
            let at = out.len();
            take(&mut out, 1)?;
            if out[at] != 0xFF {
                bail!("bad JPEG marker in the stream");
            }
            let mut m = 0xFF;
            while m == 0xFF {
                let at = out.len();
                take(&mut out, 1)?;
                m = out[at];
            }
            match m {
                0xD9 => return Ok(Some(out)),
                0x01 | 0xD0..=0xD7 => continue,
                _ => {}
            }
            let at = out.len();
            take(&mut out, 2)?;
            let len = u16::from_be_bytes([out[at], out[at + 1]]) as usize;
            take(&mut out, len.saturating_sub(2))?;
            if m == 0xDA {
                // Scan data: stop at a marker that is not a stuffed byte or a restart.
                let mut prev = 0u8;
                loop {
                    let at = out.len();
                    take(&mut out, 1)?;
                    let b = out[at];
                    if prev == 0xFF && b == 0xFF {
                        // Fill bytes before a marker.
                        continue;
                    }
                    if prev == 0xFF && b != 0 && !(0xD0..=0xD7).contains(&b) {
                        if b == 0xD9 {
                            return Ok(Some(out));
                        }
                        // Another segment (progressive JPEG): back to marker parsing.
                        let m2 = b;
                        let at = out.len();
                        take(&mut out, 2)?;
                        let len = u16::from_be_bytes([out[at], out[at + 1]]) as usize;
                        take(&mut out, len.saturating_sub(2))?;
                        let _ = m2;
                        prev = 0;
                        continue;
                    }
                    prev = b;
                }
            }
        }
    }
    Err(unsupported("image2pipe: the stream holds a picture that is not PNG or JPEG"))
}

/// Decode a PNG or JPEG held in memory.
pub fn decode_image(bytes: &[u8], name: &str) -> Result<Img> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
        // Palettes, 1 to 4 bits a sample and a transparent colour become whole samples.
        dec.set_transformations(png::Transformations::EXPAND);
        let mut r = dec.read_info()?;
        // FFmpeg's picture size rule, from the header, before the picture is allocated.
        super::filter::check_picture_size(r.info().width as usize, r.info().height as usize)?;
        let mut buf = vec![0; r.output_buffer_size()];
        let info = r.next_frame(&mut buf)?;
        buf.truncate(info.buffer_size());
        let (w, h) = (info.width as usize, info.height as usize);
        let data8: Vec<u8> = if info.bit_depth == png::BitDepth::Sixteen { buf.chunks_exact(2).map(|c| c[0]).collect() } else { buf };
        return Ok(match info.color_type {
            png::ColorType::Rgb => Img::Packed { pix: Pix::Rgb24, w, h, data: data8 },
            png::ColorType::Rgba => Img::Packed { pix: Pix::Rgba, w, h, data: data8 },
            png::ColorType::Grayscale => Img::Packed { pix: Pix::Gray, w, h, data: data8 },
            png::ColorType::GrayscaleAlpha => {
                Img::Packed { pix: Pix::Rgba, w, h, data: data8.chunks_exact(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect() }
            }
            png::ColorType::Indexed => bail!("{name}: the palette was not applied"),
        });
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut d = zune_jpeg::JpegDecoder::new(zune_jpeg::zune_core::bytestream::ZCursor::new(bytes));
        d.decode_headers().map_err(|e| anyhow!("{name}: {e:?}"))?;
        if let Some((w, h)) = d.dimensions() {
            super::filter::check_picture_size(w, h)?;
        }
        let px = d.decode().map_err(|e| anyhow!("{name}: {e:?}"))?;
        let (w, h) = d.dimensions().ok_or_else(|| anyhow!("{name}: no JPEG dimensions"))?;
        let pix = match px.len() / (w * h).max(1) {
            1 => Pix::Gray,
            4 => Pix::Rgba,
            _ => Pix::Rgb24,
        };
        let (w, h, data) = upright(jpeg_orientation(bytes), w, h, px);
        return Ok(Img::Packed { pix, w, h, data });
    }
    Err(unsupported(format!("{name}: this image format is not supported (PNG and JPEG are)")))
}

/// The orientation a camera wrote into a JPEG (Exif, tag 0x0112): 1 to 8, 1 is upright.
fn jpeg_orientation(b: &[u8]) -> u16 {
    let mut p = 2;
    while p + 4 <= b.len() && b[p] == 0xFF && b[p + 1] != 0xDA {
        let len = u16::from_be_bytes([b[p + 2], b[p + 3]]) as usize;
        let body = b.get(p + 4..p + 2 + len).unwrap_or(&[]);
        if let (0xE1, Some(tiff)) = (b[p + 1], body.strip_prefix(b"Exif\0\0")) {
            return exif_orientation(tiff).unwrap_or(1);
        }
        p += if b[p + 1] == 0xFF { 1 } else { 2 + len };
    }
    1
}

/// The orientation tag of the first directory of a TIFF header.
fn exif_orientation(t: &[u8]) -> Option<u16> {
    let little = t.starts_with(b"II");
    let u16_at = |p: usize| t.get(p..p + 2).map(|b| if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let u32_at = |p: usize| {
        let (a, b) = (u32::from(u16_at(p)?), u32::from(u16_at(p + 2)?));
        Some(if little { b << 16 | a } else { a << 16 | b })
    };
    let dir = u32_at(4)? as usize;
    (0..u16_at(dir)? as usize).map(|i| dir + 2 + 12 * i).find(|&e| u16_at(e) == Some(0x0112)).and_then(|e| u16_at(e + 8)).filter(|o| (1..=8).contains(o))
}

/// A packed picture turned upright from its Exif orientation.
fn upright(orientation: u16, w: usize, h: usize, px: Vec<u8>) -> (usize, usize, Vec<u8>) {
    if orientation == 1 || w == 0 || h == 0 {
        return (w, h, px);
    }
    let n = px.len() / (w * h);
    let (ow, oh) = if orientation >= 5 { (h, w) } else { (w, h) };
    let mut out = Vec::with_capacity(px.len());
    for y in 0..oh {
        for x in 0..ow {
            let (sx, sy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            let s = (sy * w + sx) * n;
            out.extend_from_slice(&px[s..s + n]);
        }
    }
    (ow, oh, out)
}

/// What FFmpeg's decoder gives for a picture, where Retina holds it in another way: its pixel
/// format and bits a sample (a palette, 16 bits, gray with alpha, the planes of a JPEG).
fn picture_format(b: &[u8], held: Pix) -> (Option<(&'static str, Pix)>, u32) {
    let name = if b.starts_with(&[0x89, b'P', b'N', b'G']) && b.len() > 26 {
        // Bit depth and colour type of IHDR.
        match (b[25], b[24]) {
            (0, 1) => "monob",
            // Gray with a transparent value.
            (0, 2..=8) if held == Pix::Rgba => "ya8",
            (0, 16) => "gray16be",
            (2, 16) => "rgb48be",
            (3, _) => "pal8",
            (4, 8) => "ya8",
            (4, 16) => "ya16be",
            (6, 16) => "rgba64be",
            _ => held.name(),
        }
    } else {
        jpeg_format(b).unwrap_or(held.name())
    };
    ((name != held.name()).then_some((name, held)), if name.contains("16") || name.contains("48") || name.contains("64") { 16 } else { 8 })
}

/// The planes of a JPEG, from its frame header (ITU-T T.81, B.2.2).
fn jpeg_format(b: &[u8]) -> Option<&'static str> {
    let mut p = 2;
    while p + 4 <= b.len() && b[p] == 0xFF {
        let (m, len) = (b[p + 1], u16::from_be_bytes([b[p + 2], b[p + 3]]) as usize);
        if matches!(m, 0xC0..=0xC3) {
            // A component is its number, its samples across and down (4 bits each), its table.
            let luma = *b.get(p + 11)?;
            if *b.get(p + 9)? == 1 {
                return Some("gray");
            }
            let chroma = *b.get(p + 14)?;
            let times = |shift: u8| ((luma >> shift) & 15) / ((chroma >> shift) & 15).max(1);
            return Some(match (times(4), times(0)) {
                (2, 2) => "yuvj420p",
                (2, 1) => "yuvj422p",
                (1, 2) => "yuvj440p",
                _ => "yuvj444p",
            });
        }
        p += if m == 0xFF { 1 } else { 2 + len };
    }
    None
}

/// `-pattern_type glob`: the files matching `*`, `?` and `[...]` in the last path part, sorted.
fn glob_files(pattern: &str) -> Result<Vec<PathBuf>> {
    let p = Path::new(pattern);
    let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let pat = p.file_name().and_then(|f| f.to_str()).ok_or_else(|| anyhow!("invalid glob '{pattern}'"))?;
    fn matches(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => matches(&p[1..], s) || (!s.is_empty() && matches(p, &s[1..])),
            (Some(b'?'), Some(_)) => matches(&p[1..], &s[1..]),
            (Some(b'['), Some(&c)) => {
                let Some(end) = p.iter().skip(1).position(|&x| x == b']').map(|e| e + 1) else { return false };
                let set = &p[1..end];
                let (neg, set) = if set.first() == Some(&b'!') || set.first() == Some(&b'^') { (true, &set[1..]) } else { (false, set) };
                let mut hit = false;
                let mut i = 0;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == b'-' {
                        hit |= (set[i]..=set[i + 2]).contains(&c);
                        i += 3;
                    } else {
                        hit |= set[i] == c;
                        i += 1;
                    }
                }
                hit != neg && matches(&p[end + 1..], &s[1..])
            }
            (Some(&a), Some(&b)) => a == b && matches(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("{}: No such file or directory", dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_str().is_some_and(|n| matches(pat.as_bytes(), n.as_bytes())))
        .map(|e| if dir == Path::new(".") && p.parent().is_none_or(|d| d.as_os_str().is_empty()) { PathBuf::from(e.file_name()) } else { e.path() })
        .collect();
    v.sort();
    if v.is_empty() {
        bail!("{pattern}: No such file or directory");
    }
    Ok(v)
}

pub struct InFile {
    pub spec: Input,
    pub kind: Kind,
    /// What is decoded: the first picture and the first sound.
    pub streams: Vec<InStream>,
    /// Every stream of the file; [`InStream::index`] is a place in this list.
    pub rows: Vec<Stream>,
    /// FFmpeg's container name for the banner ("matroska,webm", "mov,mp4,m4a,3gp,3g2,mj2", ...).
    pub format: String,
    pub duration: f64,
    pub start_time: f64,
    pub size: u64,
}

fn is_image(p: &str) -> bool {
    let e = p.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(e.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif" | "tif" | "tiff" | "ppm" | "pgm")
}

/// Expand an image2 pattern (`%d`, `%03d`) from `start` (or the first existing number).
fn sequence(pattern: &str, start: Option<i64>) -> Result<Vec<PathBuf>> {
    if !super::output::is_pattern(pattern) {
        return Ok(vec![PathBuf::from(pattern)]);
    }
    let name = |n: i64| PathBuf::from(super::output::expand(pattern, n.max(0) as u64).unwrap_or_default());
    // FFmpeg looks for the first number in 0..=4 unless -start_number is given.
    let first = match start {
        Some(s) => s,
        None => (0..=4).find(|&n| name(n).exists()).ok_or_else(|| anyhow!("Could find no file with path '{pattern}' and index in the range 0-4"))?,
    };
    let mut v = vec![];
    let mut n = first;
    while name(n).exists() {
        v.push(name(n));
        n += 1;
    }
    if v.is_empty() {
        bail!("Could find no file with path '{pattern}' and index {first}");
    }
    Ok(v)
}

pub fn read_image(p: &Path) -> Result<Img> {
    decode_image(&read_bytes(p)?, &p.display().to_string())
}

fn read_bytes(p: &Path) -> Result<Vec<u8>> {
    crate::media::read_limited(p, 1 << 30).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow!("{}: No such file or directory", p.display())
        } else {
            anyhow!("{}: {e}", p.display())
        }
    })
}

fn ffmpeg_format_name(m: &Mp4) -> String {
    if m.container == "mp4" {
        "mov,mp4,m4a,3gp,3g2,mj2".into()
    } else {
        "matroska,webm".into()
    }
}

/// Open an input and describe its streams.
pub fn open(spec: &Input) -> Result<InFile> {
    let mut f = open_unchecked(spec)?;
    f.rows = rows(&f, spec);
    if spec.stream_loop != 0 {
        f.kind = looped(f.kind, spec)?;
    }
    // -protocol_whitelist / -format_whitelist, as FFmpeg applies them when it opens the input.
    super::caps::check_protocols(spec.protocol_whitelist.as_deref(), &spec.path)?;
    let demuxer = match (spec.format.as_deref(), &f.kind) {
        (Some(forced), _) => forced.to_string(),
        (None, Kind::Container { .. }) => f.format.clone(),
        (None, Kind::AudioFile { .. }) => super::caps::demuxer_of_ext(&spec.path).to_string(),
        (None, Kind::Pipe { .. }) => "image2pipe".into(),
        (None, _) => super::caps::demuxer_of_ext(&spec.path).to_string(),
    };
    super::caps::check_format(spec.format_whitelist.as_deref(), &demuxer, &spec.path)?;
    Ok(f)
}

/// A container whose streams cannot be decoded, for a stream copy: what it holds, with
/// placeholders for the formats.
pub fn listed(spec: &Input) -> Option<InFile> {
    if spec.format.is_some() {
        return None;
    }
    let path = PathBuf::from(&spec.path);
    let m = Mp4::open(&path).ok()?;
    let rows_of = crate::media::streams::list(&path);
    let mut streams: Vec<InStream> = vec![];
    for (media, t) in [(Media::Video, m.video()), (Media::Audio, m.audio())] {
        let Some(t) = t else { continue };
        let e = t.entry();
        let info = if media == Media::Video {
            let (w, h) = (e.width as usize, e.height as usize);
            PadInfo::V(VInfo {
                w,
                h,
                pix: Pix::Yuv420p,
                tb: Q::new(1, t.timescale.max(1) as i64),
                fps: Q::new(0, 1),
                sar: Q::new(1, 1),
                full_range: false,
                matrix: 1,
                chroma_left: true,
                yuva: false,
                named: None,
                depth: 8,
                chroma: 1,
                negotiable: false,
                prim_trc: (None, None),
            })
        } else {
            PadInfo::A(AInfo {
                rate: e.sample_rate.max(1),
                channels: (e.channels as usize).max(1),
                tb: Q::new(1, e.sample_rate.max(1) as i64),
                fmt: SampleFmt::Flt,
            })
        };
        let index = rows_of.iter().position(|r| r.id == t.id as u64)?;
        streams.push(InStream { media, info, codec: t.codec().to_string(), index, start: 0.0, duration: t.media_duration_s(), frames: t.samples.len() });
    }
    let mut f = InFile {
        spec: spec.clone(),
        rows: vec![],
        kind: Kind::Container { path },
        streams,
        format: ffmpeg_format_name(&m),
        duration: m.duration_s(),
        start_time: 0.0,
        size: m.size,
    };
    f.rows = rows(&f, spec);
    if spec.stream_loop != 0 {
        f.kind = looped(f.kind, spec).ok()?;
    }
    Some(f)
}

/// Every stream of an open file. What [`crate::media::streams`] does not read has the decoded
/// streams only.
fn rows(f: &InFile, spec: &Input) -> Vec<Stream> {
    let mut v = match &f.kind {
        Kind::Container { path } | Kind::AudioFile { path } => crate::media::streams::list(path),
        Kind::Concat { files } => crate::media::streams::list(&files[0]),
        _ => vec![],
    };
    let kind = |s: &InStream| if s.media == Media::Video { 'v' } else { 'a' };
    if f.streams.iter().any(|s| v.get(s.index).is_none_or(|r| r.kind != kind(s))) {
        v = (0..=f.streams.iter().map(|s| s.index).max().unwrap_or(0)).map(|_| Stream { kind: 'd', skip: true, ..Default::default() }).collect();
        f.streams.iter().for_each(|s| v[s.index] = Stream { kind: kind(s), ..Default::default() });
    }
    for s in &f.streams {
        let r = &mut v[s.index];
        match &s.info {
            PadInfo::V(i) => (r.width, r.height) = (i.w as u64, i.h as u64),
            PadInfo::A(i) => r.channels = i.channels as u64,
        }
        r.codec = s.codec.clone();
    }
    let read = |i: usize| f.streams.iter().any(|s| s.index == i);
    let full = |id: u64| match &f.kind {
        Kind::Container { path } => Mp4::open(path).is_ok_and(|m| m.tracks.iter().any(|t| t.id as u64 == id && !t.samples.is_empty())),
        _ => true,
    };
    for (i, r) in v.iter_mut().enumerate() {
        r.skip |= match r.kind {
            'v' => spec.vn || (!read(i) && !r.cover && !full(r.id)),
            'a' => spec.an || (!read(i) && !full(r.id)),
            's' => spec.sn,
            'd' => spec.dn,
            _ => false,
        };
    }
    v
}

/// `-stream_loop N` (-1: for ever) on an open file.
fn looped(kind: Kind, spec: &Input) -> Result<Kind> {
    let times = u64::try_from(spec.stream_loop).ok();
    Ok(match kind {
        // One picture is one frame: the list is repeated.
        Kind::Images { files, rate, looped } => match times {
            Some(n) if n.saturating_mul(files.len() as u64) < 10_000_000 => {
                Kind::Images { files: std::iter::repeat_n(files, n as usize + 1).flatten().collect(), rate, looped }
            }
            _ => return Err(unsupported(format!("-stream_loop {} on pictures is not supported (one picture: -loop 1)", spec.stream_loop))),
        },
        k @ (Kind::Container { .. } | Kind::AudioFile { .. }) => Kind::Loop { file: Box::new(k), times },
        _ => return Err(unsupported(format!("-stream_loop {} {}: only a file can be read again", spec.stream_loop, spec.path))),
    })
}

/// How long one turn of a looped file lasts: from the first start to the last end of the streams
/// that are used, as FFmpeg counts it (measured).
pub fn turn(f: &InFile, used: &[usize]) -> f64 {
    let s = || used.iter().map(|&i| &f.streams[i]);
    (s().map(|s| s.start + s.duration).fold(0.0, f64::max) - s().map(|s| s.start).fold(f64::INFINITY, f64::min)).max(1e-3)
}

/// FFmpeg's libvpx decoders (`-c:v libvpx-vp9`, `-c:v libvpx`) return the alpha channel of a
/// Matroska VP8/VP9 track with AlphaMode 1 (yuva420p); its native decoders ignore it. Retina
/// then decodes the BlockAdditional stream too and hands over RGBA pictures.
fn decodes_alpha(spec: &Input, v: &Video) -> bool {
    matches!(spec.vdecoder.as_deref(), Some("libvpx-vp9" | "libvpx" | "libvpx-vp8"))
        && matches!(v.codec, crate::media::codec::Codec::Vp9 | crate::media::codec::Codec::Vp8)
        && v.track().entry().alpha
        && !v.track().adds.is_empty()
}

/// FFmpeg's concat `safe=1` rule (measured): a relative path whose components are made of
/// ASCII letters, digits, `_`, `-` and `.`, none empty and none starting with `.`.
fn safe_concat_name(f: &str) -> bool {
    !f.starts_with('/')
        && f.split('/').all(|c| !c.is_empty() && !c.starts_with('.') && c.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')))
}

fn open_unchecked(spec: &Input) -> Result<InFile> {
    let path = spec.path.clone();
    if spec.format.as_deref() == Some("lavfi") {
        return open_lavfi(spec);
    }
    if spec.format.as_deref() == Some("concat") {
        // A list on standard input names its files from the current directory.
        let list = if is_stdin(&path) { Path::new("/dev/stdin") } else { Path::new(&path) };
        let text = crate::media::read_text(list, 64 << 20).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow!("{path}: No such file or directory")
            } else {
                anyhow!("{path}: {e}")
            }
        })?;
        let base = Path::new(&path).parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let mut files = vec![];
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            if let Some(f) = l.strip_prefix("file ") {
                let f = f.trim().trim_matches('\'').trim_matches('"');
                let f = &super::args::file_name(f);
                if spec.safe != Some(false) && !safe_concat_name(f) {
                    bail!("Unsafe file name '{f}' in {path}: the concat demuxer's default -safe 1 allows only relative names of letters, digits, '_', '-' and '.' (add -safe 0 before -i to allow it)");
                }
                let p = PathBuf::from(f);
                files.push(if p.is_absolute() { p } else { base.join(p) });
            } else if l.starts_with("ffconcat") {
            } else {
                return Err(unsupported(format!("concat list directive not supported: {l}")));
            }
        }
        if files.is_empty() {
            bail!("{path}: the concat list names no file");
        }
        let first = open(&Input { path: files[0].to_string_lossy().into_owned(), ..Default::default() })?;
        // The other clips are opened when their turn comes (a list of 1,000 took 6 s to start);
        // here only a missing one is reported. FFmpeg stops there with a short file and
        // status 0.
        if let Some(f) = files.iter().find(|f| !f.exists()) {
            bail!("{}: No such file or directory", f.display());
        }
        return Ok(InFile {
            spec: spec.clone(),
            rows: vec![],
            kind: Kind::Concat { files },
            streams: first.streams,
            format: "concat".into(),
            // Unknown until every clip was read, as in FFmpeg's banner.
            duration: f64::INFINITY,
            start_time: 0.0,
            size: 0,
        });
    }
    let rate = spec.framerate.or(spec.r).unwrap_or(Q::new(25, 1));
    if spec.format.as_deref() == Some("rawvideo") {
        let (w, h) = spec.size.ok_or_else(|| anyhow!("rawvideo input needs its size: -s WxH (or -video_size) before -i"))?;
        super::filter::check_picture_size(w, h)?;
        let name = spec.pix_fmt.as_deref().unwrap_or("yuv420p");
        let pix = RawPix::parse(name)
            .ok_or_else(|| unsupported(format!("rawvideo input pixel format '{name}' is not supported (rgba, bgra, argb, rgb24, bgr24, gray, yuv420p are)")))?;
        let size = if matches!(path.as_str(), "-" | "pipe:" | "pipe:0" | "/dev/stdin") { 0 } else { std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) };
        let n = size as usize / pix.frame_bytes(w, h).max(1);
        let info = VInfo {
            w,
            h,
            pix: pix.pix(),
            tb: rate.inv(),
            fps: rate,
            sar: Q::new(1, 1),
            full_range: pix != RawPix::Yuv420p || name == "yuvj420p",
            matrix: 6,
            chroma_left: false,
            yuva: false,
            named: None,
            depth: 8,
            chroma: 1,
            negotiable: false,
            prim_trc: (None, None),
        };
        let dur = if n > 0 { n as f64 / rate.f() } else { 0.0 };
        return Ok(InFile {
            spec: spec.clone(),
            rows: vec![],
            kind: Kind::Raw { reader: std::sync::Mutex::new(open_stream(&path)?), pix, rate },
            streams: vec![InStream { media: Media::Video, info: PadInfo::V(info), codec: "rawvideo".into(), index: 0, start: 0.0, duration: dur, frames: n }],
            format: "rawvideo".into(),
            duration: dur,
            start_time: 0.0,
            size,
        });
    }
    let stdin = matches!(path.as_str(), "-" | "pipe:" | "pipe:0" | "/dev/stdin");
    if spec.format.as_deref() == Some("image2pipe") || (stdin && spec.format.as_deref().is_none_or(|f| f.ends_with("_pipe"))) {
        let mut reader = open_stream(&path)?;
        let bytes = next_picture(&mut *reader)?.ok_or_else(|| anyhow!("{path}: the stream holds no picture"))?;
        let first = decode_image(&bytes, &path)?;
        let (named, depth) = picture_format(&bytes, first.pix());
        let codec = if bytes.starts_with(&[0x89]) { "png" } else { "mjpeg" };
        let info = VInfo {
            w: first.w(),
            h: first.h(),
            pix: first.pix(),
            tb: rate.inv(),
            fps: rate,
            sar: Q::new(1, 1),
            full_range: false,
            matrix: 6,
            chroma_left: false,
            yuva: false,
            named,
            depth,
            chroma: 1,
            negotiable: false,
            prim_trc: (None, None),
        };
        return Ok(InFile {
            spec: spec.clone(),
            rows: vec![],
            kind: Kind::Pipe { reader: std::sync::Mutex::new(reader), first: std::sync::Mutex::new(Some(first)), rate },
            streams: vec![InStream { media: Media::Video, info: PadInfo::V(info), codec: codec.into(), index: 0, start: 0.0, duration: 0.0, frames: 0 }],
            format: "image2pipe".into(),
            duration: 0.0,
            start_time: 0.0,
            size: 0,
        });
    }
    let image2 = spec.format.as_deref() == Some("image2")
        || spec.glob
        || (super::output::is_pattern(&path) && is_image(&path))
        || (is_image(&path) && !path.ends_with(".gif") && !path.ends_with(".webp"));
    if image2 {
        let files = if spec.glob { glob_files(&path)? } else { sequence(&path, spec.start_number)? };
        let bytes = read_bytes(&files[0])?;
        let first = decode_image(&bytes, &files[0].display().to_string())?;
        let (named, depth) = picture_format(&bytes, first.pix());
        let info = VInfo {
            w: first.w(),
            h: first.h(),
            pix: first.pix(),
            tb: rate.inv(),
            fps: rate,
            sar: Q::new(1, 1),
            full_range: false,
            matrix: 6,
            chroma_left: false,
            yuva: false,
            named,
            depth,
            chroma: 1,
            negotiable: false,
            prim_trc: (None, None),
        };
        let codec = if files[0].extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) { "png" } else { "mjpeg" };
        let n = files.len();
        return Ok(InFile {
            spec: spec.clone(),
            rows: vec![],
            kind: Kind::Images { files, rate, looped: spec.loop_image },
            streams: vec![InStream {
                media: Media::Video,
                info: PadInfo::V(info),
                codec: codec.into(),
                index: 0,
                start: 0.0,
                duration: n as f64 / rate.f(),
                frames: n,
            }],
            format: if super::output::is_pattern(&path) || spec.glob { "image2".into() } else { format!("{codec}_pipe") },
            duration: n as f64 / rate.f(),
            start_time: 0.0,
            size: 0,
        });
    }
    let p = PathBuf::from(&path);
    if !p.exists() {
        bail!("{path}: No such file or directory");
    }
    match Mp4::open(&p) {
        Ok(m) => {
            let mut streams = vec![];
            let rows = crate::media::streams::list(&p);
            let place = |id: u32, i: usize| rows.iter().position(|r| r.id == id as u64).unwrap_or(i);
            let size = m.size;
            let format = ffmpeg_format_name(&m);
            let mut duration = 0f64;
            let mut start = f64::INFINITY;
            let vt = m.video().map(|t| t.id);
            drop(m);
            let m = Mp4::open(&p)?;
            for (i, t) in m.tracks.iter().enumerate() {
                if t.samples.is_empty() {
                    continue;
                }
                match t.kind {
                    crate::media::mp4::Kind::Video if Some(t.id) == vt => {
                        let v = Video::open(&p)?;
                        let (src, _) = crate::video::source_of(&v, &p);
                        // Matroska timestamps are in milliseconds (FFmpeg's 1/1000); MP4 in the
                        // track's timescale.
                        let tb = if m.container == "mp4" { Q::new(1, v.track().timescale.max(1) as i64) } else { Q::new(1, 1000) };
                        let fps = Q::from_f64(src.fps, 1001);
                        let (n, d) = v.track().entry().pixel_aspect();
                        let first = v.pts[0];
                        start = start.min(first);
                        let dur = src.end_s.unwrap_or(src.frames() as f64 / src.fps);
                        duration = duration.max(first + dur);
                        streams.push(InStream {
                            media: Media::Video,
                            info: PadInfo::V(VInfo {
                                w: v.width as usize,
                                h: v.height as usize,
                                pix: if decodes_alpha(spec, &v) { Pix::Rgba } else { Pix::Yuv420p },
                                tb,
                                fps,
                                sar: Q::new(n as i64, d as i64),
                                full_range: v.info.full_range,
                                matrix: v.info.matrix,
                                chroma_left: v
                                    .track()
                                    .entry()
                                    .chroma_left
                                    .unwrap_or(matches!(v.codec, crate::media::codec::Codec::H264 | crate::media::codec::Codec::Hevc)),
                                yuva: decodes_alpha(spec, &v),
                                named: None,
                                depth: v.info.bit_depth,
                                chroma: v.info.chroma as u8,
                                negotiable: false,
                                prim_trc: (None, None),
                            }),
                            codec: v.codec.name().to_string(),
                            index: place(t.id, i),
                            start: first,
                            duration: dur,
                            frames: v.frames(),
                        });
                    }
                    crate::media::mp4::Kind::Audio => {
                        if streams.iter().any(|s| s.media == Media::Audio) {
                            continue;
                        }
                        let e = t.entry();
                        let rate = e.sample_rate.max(1);
                        let ch = (e.channels as usize).max(1);
                        let pres = crate::media::mp4::presentation(t, m.movie_timescale);
                        let a0 = pres.iter().flatten().fold(f64::INFINITY, |a, b| a.min(*b));
                        if a0.is_finite() {
                            start = start.min(a0);
                        }
                        let dur = t.media_duration_s();
                        duration = duration.max(a0.max(0.0) + dur);
                        let (rate, ch) = if t.codec() == "opus" { (48000, ch) } else { (rate, ch) };
                        streams.push(InStream {
                            media: Media::Audio,
                            info: PadInfo::A(AInfo {
                                rate,
                                channels: ch,
                                tb: Q::new(1, rate as i64),
                                fmt: SampleFmt::of_codec(t.codec(), t.entry().sample_size as u32),
                            }),
                            codec: t.codec().to_string(),
                            index: place(t.id, i),
                            start: if a0.is_finite() { a0 } else { 0.0 },
                            duration: dur,
                            frames: t.samples.len(),
                        });
                    }
                    _ => {}
                }
            }
            // -vn / -an before -i: those streams are not read at all.
            streams.retain(|st| !(spec.vn && st.media == Media::Video) && !(spec.an && st.media == Media::Audio));
            if streams.is_empty() {
                bail!("{path}: no video or audio stream");
            }
            // FFmpeg's start_time is the earliest track start on its timeline: a Matroska Opus
            // track starts its pre-skip before its first block, earlier than its first sample.
            if let Some(s) = super::probe::file_start_s(&m) {
                start = s;
            }
            let start = if start.is_finite() { start } else { 0.0 };
            Ok(InFile {
                spec: spec.clone(),
                rows: vec![],
                kind: Kind::Container { path: p },
                streams,
                format,
                duration: duration - start.min(duration),
                start_time: start,
                size,
            })
        }
        Err(e) if e.downcast_ref::<crate::media::mp4::Unsupported>().is_some_and(|u| !u.known() || crate::media::mp4::is_sound(&u.detected)) => {
            // An audio file (WAV, MP3, FLAC, OGG): decoded once here to learn its layout.
            let (pcm, st) = crate::media::audio::decode_file_stream(&p)?.ok_or_else(|| anyhow!("{path}: no audio stream"))?;
            let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let fmt = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            let bits = flac_bits(&p);
            Ok(InFile {
                spec: spec.clone(),
                rows: vec![],
                kind: Kind::AudioFile { path: p },
                streams: vec![InStream {
                    media: Media::Audio,
                    info: PadInfo::A(AInfo {
                        rate: pcm.rate,
                        channels: pcm.channels,
                        tb: Q::new(1, pcm.rate as i64),
                        fmt: SampleFmt::of_codec(&st.codec, bits),
                    }),
                    codec: st.codec.clone(),
                    index: 0,
                    start: 0.0,
                    duration: pcm.duration_s(),
                    frames: 0,
                }],
                format: fmt,
                duration: pcm.duration_s(),
                start_time: 0.0,
                size,
            })
        }
        Err(e) => Err(e),
    }
}

/// The positional names and the options of a `-f lavfi` source.
fn lavfi_options(name: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match name {
        "color" => (&["color", "size", "rate", "duration", "sar"], &["color", "c", "size", "s", "rate", "r", "duration", "d", "sar"]),
        "testsrc" | "testsrc2" | "smptebars" | "rgbtestsrc" => (&["size", "rate", "duration", "sar"], &["size", "s", "rate", "r", "duration", "d", "sar"]),
        "anullsrc" => (
            &["channel_layout", "sample_rate", "nb_samples", "duration"],
            // nb_samples only cuts the silence into frames.
            &["channel_layout", "cl", "sample_rate", "r", "nb_samples", "n", "duration", "d"],
        ),
        "sine" => (&["frequency"], &["frequency", "f", "sample_rate", "r", "duration", "d"]),
        _ => return None,
    })
}

/// The one source of a `-f lavfi` input with its options, all of them known.
fn lavfi_parse(text: &str) -> Result<(String, super::graph::Opts)> {
    let g = super::graph::parse(text)?;
    let f = g.chains.first().and_then(|c| c.first()).ok_or_else(|| anyhow!("empty lavfi source"))?;
    let Some((shorthand, options)) = lavfi_options(&f.name) else {
        return Err(unsupported(format!("lavfi source '{}' is not supported (color, testsrc, anullsrc, sine are)", f.name)));
    };
    if g.chains.len() > 1 || g.chains[0].len() > 1 {
        return Err(unsupported("a -f lavfi input takes one source without filters: put the filters in -vf, -af or -filter_complex"));
    }
    let o = super::graph::Opts::parse(f.args.as_deref(), shorthand)?;
    if let Some(k) = o.keys().find(|k| !options.contains(k)) {
        return Err(unsupported(format!("lavfi source {}: option '{k}' is not supported (supported: {})", f.name, options.join(", "))));
    }
    Ok((f.name.clone(), o))
}

fn open_lavfi(spec: &Input) -> Result<InFile> {
    let (name, o) = lavfi_parse(&spec.path)?;
    let dur = o.any(&["d", "duration"]).map(super::args::parse_time).transpose()?.unwrap_or(f64::INFINITY);
    let (media, info, codec) = match name.as_str() {
        "color" | "testsrc" | "testsrc2" | "smptebars" | "rgbtestsrc" => {
            let (w, h) = super::filters::video::size(o.any(&["s", "size"]).unwrap_or("320x240"))?;
            super::filter::check_picture_size(w, h)?;
            let rate = super::args::parse_rate(o.any(&["r", "rate"]).unwrap_or("25"))?;
            (
                Media::Video,
                PadInfo::V(VInfo {
                    w,
                    h,
                    pix: Pix::Yuv420p,
                    tb: rate.inv(),
                    fps: rate,
                    sar: o.get("sar").map(super::args::parse_rate).transpose()?.unwrap_or(Q::new(1, 1)),
                    full_range: false,
                    matrix: 6,
                    chroma_left: false,
                    yuva: false,
                    named: None,
                    depth: 8,
                    chroma: 1,
                    negotiable: false,
                    prim_trc: (None, None),
                }),
                "rawvideo",
            )
        }
        "anullsrc" | "sine" => {
            let rate: u32 = o.any(&["r", "sample_rate"]).map(|v| v.parse()).transpose()?.unwrap_or(44100);
            let ch = super::filters::audio::layout_channels(o.any(&["cl", "channel_layout"]).unwrap_or(if name == "sine" { "mono" } else { "stereo" }))?;
            (Media::Audio, PadInfo::A(AInfo { rate, channels: ch, tb: Q::new(1, rate as i64), fmt: SampleFmt::Flt }), "pcm_f32le")
        }
        _ => unreachable!("lavfi_parse knows the names"),
    };
    Ok(InFile {
        spec: spec.clone(),
        rows: vec![],
        kind: Kind::Lavfi { spec: spec.path.clone() },
        streams: vec![InStream { media, info, codec: codec.into(), index: 0, start: 0.0, duration: dur, frames: 0 }],
        format: "lavfi".into(),
        duration: dur,
        start_time: 0.0,
        size: 0,
    })
}

/// What a source thread sends.
pub enum Msg {
    F(Frame),
    /// When the stream ends (its time base), sent before the frames by a source that may
    /// leave the last ones out (plan-time pushdown).
    Until(i64),
    End(Result<()>),
}

/// A per-frame transform run on the decoder's threads (hoisted leading filters).
pub type Head = Vec<Box<dyn Filter>>;

/// The time window an input reads, in seconds of the file's own timeline (after start_time).
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub from: f64,
    pub to: f64,
    /// Seconds subtracted from every timestamp (FFmpeg's ts_offset: start_time + ss unless -copyts).
    pub shift: f64,
}

pub fn window(f: &InFile, copyts: bool) -> Window {
    let s = &f.spec;
    let mut from = s.ss.unwrap_or(0.0);
    if let Some(e) = s.sseof {
        from = (f.duration + e).max(0.0);
    }
    // As on the output side, -t takes precedence over -to.
    let to = s.t.map(|t| from + t).or(s.to).unwrap_or(f64::INFINITY);
    let shift = match (copyts, s.start_at_zero) {
        (true, false) => 0.0,
        (true, true) => f.start_time,
        _ => from + f.start_time,
    };
    Window { from, to, shift }
}

/// Spawn the decoder of one stream. Frames come out in presentation order with timestamps in
/// the stream's time base, shifted as FFmpeg shifts them.
/// `prescale`: a size (displayed orientation) the first pixel filter scales to, which a
/// hardware decoder may scale to on the GPU first (see [`crate::media::hwdec::prescale`]).
/// `head_bytes`: the size of a frame after the hoisted filters (0: the decoded size).
/// `scene`: score scene changes beside the decoder ([`VFrame::mafd`]) for a first filter that
/// asked for it ([`Filter::scene_from_source`]).
#[allow(clippy::too_many_arguments)]
pub fn spawn<'s>(
    scope: &'s std::thread::Scope<'s, '_>,
    f: &'s InFile,
    stream: usize,
    win: Window,
    head: Head,
    head_bytes: usize,
    keep: Option<Vec<bool>>,
    prescale: Option<(usize, usize)>,
    scene: bool,
    turn: f64,
    tx: SyncSender<Msg>,
) {
    let st = f.streams[stream].clone();
    scope.spawn(move || {
        let res = match (&f.kind, st.media) {
            (Kind::Container { path }, Media::Video) => {
                video_source(path, &f.spec, &st, win, f.start_time, &head, head_bytes, keep.as_deref(), prescale, scene, &tx)
            }
            (Kind::Container { path }, Media::Audio) => audio_source(path, &st, win, f.start_time, &tx, true, f.spec.ss.is_some()),
            (Kind::AudioFile { path }, _) => audio_source(path, &st, win, 0.0, &tx, false, f.spec.ss.is_some()),
            (Kind::Images { files, rate, looped }, _) => image_source(files, *rate, *looped, win, &head, &tx),
            (Kind::Loop { file, times }, _) => loop_source(file, *times, turn, f, &st, win, &head, &tx),
            (Kind::Concat { files }, m) => concat_source(files, m, &st.info, &head, &tx),
            (Kind::Lavfi { spec }, _) => lavfi_source(spec, &st, &head, &tx),
            (Kind::Pipe { reader, first, rate }, _) => pipe_source(reader, first, *rate, win, &head, &tx),
            (Kind::Raw { reader, pix, rate }, _) => {
                let PadInfo::V(v) = &st.info else { unreachable!() };
                raw_source(reader, *pix, v.w, v.h, *rate, win, &head, &tx)
            }
        };
        let _ = tx.send(Msg::End(res));
    });
}

/// Scene scores beside the decoder, for a first filter that asked for them: each delivered
/// picture's luma against the one delivered before it, as FFmpeg's select reads the decoded
/// samples (8 bits, or 16-bit samples of `depth` bits whose sum it divides by 2^(depth-8)).
/// - 8-bit pictures: scored in display order on the thread that hands the frames on, beside
///   the decoder's runs (whose thread is a VP9 decode's critical path).
/// - High bit depth pictures (their frames carry rounded 8-bit copies): scored on the
///   decoder's mapping threads, by whichever of two neighbours is mapped second, while the
///   decoded luma is at hand. Frames are mapped out of order; positions in `want` pair them.
struct SceneProbe {
    want: Vec<usize>,
    hi: std::sync::Mutex<HiPairs>,
    /// Buffers of lumas no pair needs any more, for the next copies (a fresh 16 MB buffer per
    /// 4K picture costs its page faults again).
    spare: std::sync::Mutex<Vec<Vec<u16>>>,
}

#[derive(Default)]
struct HiPairs {
    /// Lumas by position, until both of their pairs are scored.
    luma: std::collections::HashMap<usize, std::sync::Arc<HiLuma>>,
    /// Positions k whose pair (k - 1, k) is scored.
    paired: std::collections::HashSet<usize>,
    /// Scores by position, until handed on.
    mafd: std::collections::HashMap<usize, f64>,
}

struct HiLuma {
    w: usize,
    h: usize,
    depth: u32,
    y: Vec<u16>,
}

/// Rows per band when the probe's work is split over threads.
const PROBE_ROWS: usize = 64;

impl HiLuma {
    /// `bands`: split the sum over the thread pool (a hardware decoder's thread, which waits on
    /// this; the CPU decoders' mapping threads score serially). The sum is exact either way.
    fn mafd(prev: &HiLuma, cur: &HiLuma, bands: bool) -> f64 {
        use rayon::prelude::*;
        if (prev.w, prev.h, prev.depth) != (cur.w, cur.h, cur.depth) {
            return f64::NAN;
        }
        let count = (cur.w * cur.h).max(1) as f64;
        let n = (cur.w * PROBE_ROWS).max(1);
        let sad = if bands {
            prev.y.par_chunks(n).zip(cur.y.par_chunks(n)).map(|(a, b)| super::filters::sad::sad16(a, b)).sum()
        } else {
            super::filters::sad::sad16(&prev.y, &cur.y)
        };
        sad as f64 / count / (1u64 << (cur.depth - 8)) as f64
    }
}

impl SceneProbe {
    fn new(want: &[usize]) -> SceneProbe {
        SceneProbe { want: want.to_vec(), hi: Default::default(), spare: Default::default() }
    }

    /// On a decoder's mapping thread: score high bit depth picture `d` against its neighbours
    /// that are already mapped.
    fn add(&self, d: usize, p: &crate::media::frame::Planes) {
        use rayon::prelude::*;
        let Some(hi) = &p.hi else { return };
        let Ok(k) = self.want.binary_search(&d) else { return };
        let bands = !crate::ff::scale::serial();
        let mut y = self.spare.lock().unwrap().pop().unwrap_or_default();
        let n = p.w * p.h;
        y.clear();
        y.reserve(n);
        let copy = |(i, band): (usize, &mut [std::mem::MaybeUninit<u16>])| {
            for (k, row) in band.chunks_mut(p.w.max(1)).enumerate() {
                let r = i * PROBE_ROWS + k;
                let src = &hi.y[r * hi.sy..r * hi.sy + p.w];
                // SAFETY: `row` holds `p.w` samples, `src` as many.
                unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), row.as_mut_ptr() as *mut u16, p.w) };
            }
        };
        let dst = &mut y.spare_capacity_mut()[..n];
        if bands {
            dst.par_chunks_mut((p.w * PROBE_ROWS).max(1)).enumerate().for_each(copy);
        } else {
            dst.chunks_mut((p.w * PROBE_ROWS).max(1)).enumerate().for_each(copy);
        }
        // SAFETY: every row of the first `n` samples was written.
        unsafe { y.set_len(n) };
        let cur = std::sync::Arc::new(HiLuma { w: p.w, h: p.h, depth: hi.depth, y });
        let (prev, next) = {
            let mut st = self.hi.lock().unwrap();
            st.luma.insert(k, cur.clone());
            if k == 0 {
                st.paired.insert(0);
                st.mafd.insert(0, f64::NAN);
            }
            (k.checked_sub(1).and_then(|j| st.luma.get(&j).cloned()), st.luma.get(&(k + 1)).cloned())
        };
        let a = prev.as_ref().map(|l| HiLuma::mafd(l, &cur, bands));
        let b = next.as_ref().map(|l| HiLuma::mafd(&cur, l, bands));
        drop((prev, next, cur));
        let last = self.want.len() - 1;
        let mut freed = vec![];
        {
            let mut st = self.hi.lock().unwrap();
            if let Some(m) = a {
                st.paired.insert(k);
                st.mafd.insert(k, m);
            }
            if let Some(m) = b {
                st.paired.insert(k + 1);
                st.mafd.insert(k + 1, m);
            }
            for j in [k.saturating_sub(1), k, k + 1] {
                if st.paired.contains(&j) && (j >= last || st.paired.contains(&(j + 1))) {
                    if let Some(l) = st.luma.remove(&j) {
                        freed.push(l);
                    }
                }
            }
        }
        for l in freed {
            if let Ok(l) = std::sync::Arc::try_unwrap(l) {
                self.spare.lock().unwrap().push(l.y);
            }
        }
    }
}

/// The display-order half of [`SceneProbe`]: the previous 8-bit picture's size and luma.
#[derive(Default)]
struct SceneScorer {
    prev: Option<(usize, usize, Vec<u8>)>,
}

impl SceneScorer {
    /// In display order: the mean absolute luma difference of picture `d` (the frame `f`)
    /// against the previous one, on the 8-bit scale; NaN for the first picture and after a
    /// change of size (select then scores 0).
    fn score(&mut self, probe: &SceneProbe, d: usize, f: &VFrame) -> f64 {
        if let Ok(k) = probe.want.binary_search(&d) {
            if let Some(m) = probe.hi.lock().unwrap().mafd.remove(&k) {
                self.prev = None;
                return m;
            }
        }
        let (w, h) = (f.img.w(), f.img.h());
        let converted;
        let y: &[u8] = match &f.img {
            Img::Yuv(p) => &p.y,
            Img::Packed { pix: Pix::Gray, data, .. } => data,
            // A picture with alpha (RGBA): its luma as select converts it.
            other => {
                converted = super::filters::to_yuv(other, false, 1).y;
                &converted
            }
        };
        let m = match &self.prev {
            Some((pw, ph, py)) if (*pw, *ph) == (w, h) => super::filters::sad::sad(py, y) as f64 / (w * h).max(1) as f64,
            _ => f64::NAN,
        };
        // The copy for the next score reuses the previous buffer.
        let mut buf = self.prev.take().map(|p| p.2).unwrap_or_default();
        buf.clear();
        buf.extend_from_slice(y);
        self.prev = Some((w, h, buf));
        m
    }
}

fn apply_head(head: &[&dyn MapFilter], mut f: VFrame) -> Result<VFrame> {
    for h in head {
        f = h.map(f)?;
    }
    Ok(f)
}

/// `-skip_frame nokey` as FFmpeg 8 applies it: its native VP9 decoder ignores the option (every
/// frame comes out), the other decoders return key frames only.
fn skip_nokey(asked: bool, v: &Video) -> bool {
    asked && !matches!(v.codec, crate::media::codec::Codec::Vp9)
}

/// The frames of a container's video stream inside the window, as display indices.
fn window_frames(v: &Video, tb: Q, win: Window, start_time: f64, nokey: bool) -> Vec<usize> {
    let rel: Vec<f64> = v.pts.iter().map(|p| p - start_time).collect();
    // Accurate seeking: the frames from `from` (a frame that starts within half a tick counts).
    let eps = 0.5 / tb.den.max(1) as f64 * tb.num as f64;
    let from: Vec<usize> = (0..v.frames()).filter(|&i| rel[i] >= win.from - eps && (!nokey || v.key[i])).collect();
    // -t / -to: FFmpeg's input trim counts the duration from the first frame it keeps (trim's
    // duration), in the stream's ticks, not up to `from + t` on the file's timeline.
    let span = win.to - win.from;
    let Some(&first) = from.first() else { return from };
    if !span.is_finite() {
        return from;
    }
    let ticks = |s: f64| (s / tb.f()).round() as i64;
    let dur = ticks(span);
    from.into_iter().filter(|&i| ticks(rel[i] - rel[first]) < dur).collect()
}

/// Keep the indexed null path and decoded frames on the same timeline.
fn frame_timing(v: &Video, info: &VInfo, win: Window, i: usize) -> (i64, i64) {
    let tb = info.tb;
    let fps = info.fps.f();
    let pts_of = |i: usize| -> i64 { ((v.pts[i] - win.shift) / tb.f()).round() as i64 };
    // Matroska frames last the track's DefaultDuration cut to whole milliseconds in FFmpeg
    // (the output frame sync uses it): 41 ms at 23.976 fps, not 41 or 42 by timestamps.
    let mkv_ms = (v.mp4.container.contains("matroska") || v.mp4.container == "webm") && tb == Q::new(1, 1000) && fps > 0.0;
    let dur = {
        let nominal = (1000.0 / fps.max(1e-9) + 1e-6).floor() as i64;
        // Only where the frames are regular (a variable-rate track keeps its own spacing).
        let regular = i + 1 >= v.pts.len() || (pts_of(i + 1) - pts_of(i) - nominal).abs() <= 1;
        if mkv_ms && regular {
            nominal
        } else if i + 1 < v.pts.len() {
            pts_of(i + 1) - pts_of(i)
        } else if fps > 0.0 {
            (1.0 / fps / tb.f()).round() as i64
        } else {
            0
        }
    };
    (pts_of(i), dur)
}

/// Number of indexed frames, number delivered under the limit, and their end time.
pub fn null_video_stats(f: &InFile, stream: usize, win: Window, limit: Option<u64>) -> Option<(usize, u64, f64)> {
    let (Kind::Container { path }, PadInfo::V(info)) = (&f.kind, &f.streams[stream].info) else { return None };
    let v = Video::open(path).ok()?;
    let frames = window_frames(&v, info.tb, win, f.start_time, skip_nokey(f.spec.skip_nokey, &v));
    let n = limit.unwrap_or(u64::MAX).min(frames.len() as u64);
    let end = frames
        .iter()
        .take(n as usize)
        .map(|&i| {
            let (pts, dur) = frame_timing(&v, info, win, i);
            (pts + dur) as f64 * info.tb.f()
        })
        .fold(0.0, f64::max);
    Some((frames.len(), n, end))
}

/// Timestamps (stream time base, shifted as delivered) and key flags of the frames a video
/// stream will deliver, for plan-time pushdown. None when the input is not indexed.
pub fn frame_index(f: &InFile, stream: usize, win: Window) -> Option<Vec<(i64, bool)>> {
    let st = &f.streams[stream];
    let (Kind::Container { path }, PadInfo::V(info)) = (&f.kind, &st.info) else { return None };
    let v = Video::open(path).ok()?;
    let tb = info.tb;
    Some(
        window_frames(&v, tb, win, f.start_time, skip_nokey(f.spec.skip_nokey, &v))
            .into_iter()
            .map(|i| (((v.pts[i] - win.shift) / tb.f()).round() as i64, v.key[i]))
            .collect(),
    )
}

#[allow(clippy::too_many_arguments)]
fn video_source(
    path: &Path,
    spec: &Input,
    st: &InStream,
    win: Window,
    start_time: f64,
    head: &Head,
    head_bytes: usize,
    keep: Option<&[bool]>,
    prescale: Option<(usize, usize)>,
    scene: bool,
    tx: &SyncSender<Msg>,
) -> Result<()> {
    let nokey_asked = spec.skip_nokey;
    let mut v = Video::open(path)?;
    v.hwaccel = crate::media::hwdec::Request::parse(spec.hwaccel.as_deref(), spec.hwaccel_device.as_deref())?;
    if spec.hwaccel.is_none() && spec.hwaccel_device.is_none() {
        // No -hwaccel: RETINA_HWDEC, or auto.
        v.hwaccel = crate::media::hwdec::Request::from_env();
    }
    v.hw_out = prescale.and_then(|(w, h)| crate::media::hwdec::prescale(v.width, v.height, w as u32, h as u32));
    let alpha = decodes_alpha(spec, &v);
    v.set_alpha(alpha);
    // The first filter (scale) reads 10-bit pictures straight from the decoder, as FFmpeg's
    // scale does; anything else gets them as 8 bits (`Yuv::from_planes`).
    v.hi_ok = true;
    // The scene score reads a 10-bit picture's samples on any decoder (rounded 8-bit copies
    // give scores off in the fifth decimal).
    v.hi_hw = scene;
    if v.alpha {
        v.hw_out = None;
    }
    let nokey = skip_nokey(nokey_asked, &v);
    let PadInfo::V(info) = &st.info else { unreachable!() };
    let tb = info.tb;
    let mut want = window_frames(&v, tb, win, start_time, nokey);
    let whole_end = want.last().copied();
    // Plan-time pushdown: only the frames the graph will use (the decoder skips the rest).
    if let Some(k) = keep.filter(|k| k.len() == want.len()) {
        want = want.into_iter().zip(k).filter(|(_, k)| **k).map(|(i, _)| i).collect();
    }
    if want.is_empty() {
        return Ok(());
    }
    let maps: Vec<&dyn MapFilter> = head.iter().map(|h| h.as_map().expect("hoisted filters map")).collect();
    let probe = scene.then(|| SceneProbe::new(&want));
    let probe = probe.as_ref();
    let mut scorer = SceneScorer::default();
    if let Some(i) = whole_end {
        // A window cut by -t or -to ends at the first frame it leaves out.
        let cut = win.to.is_finite() && !nokey && i + 1 < v.pts.len();
        let (pts, dur) = frame_timing(&v, info, win, i);
        let _ = tx.send(Msg::Until(if cut { frame_timing(&v, info, win, i + 1).0 } else { pts + dur.max(1) }));
    }
    let err: std::sync::Mutex<Option<anyhow::Error>> = Default::default();
    let want_sei = crate::ff::filter::WANT_SEI.load(std::sync::atomic::Ordering::Relaxed);
    // The filters after the first run on the shared worker threads, several frames at once,
    // while the decoder goes on (FFmpeg overlaps its decoder and filter threads the same way);
    // the first one reads the decoder's planes in its thread. Frames come back in order.
    enum Pend {
        Ready(Option<VFrame>),
        Later(std::sync::mpsc::Receiver<Result<VFrame>>),
    }
    // The decoder converts only the planes the first map reads (all without one).
    let reads = maps.first().map_or(3, |m| {
        let (l, c) = m.reads();
        l as u8 | (c as u8) << 1
    });
    v.reads.store(reads, std::sync::atomic::Ordering::Relaxed);
    let n = rayon::in_place_scope(|sc| {
        v.decode_until(
            &want,
            if head_bytes > 0 { head_bytes } else { info.w * info.h * 3 / 2 },
            |d, p| {
                if let Some(sp) = probe {
                    sp.add(d, p);
                }
                // The first hoisted filter may read the decoder's planes directly.
                let alpha_img = p.a.map(|a| {
                    let rgb = crate::ff::scale::yuv_to_rgb(&Yuv::from_planes(p), info.full_range, info.matrix);
                    let mut data = vec![0u8; p.w * p.h * 4];
                    for (r, (o, s)) in data.chunks_exact_mut(p.w * 4).zip(rgb.chunks_exact(p.w * 3)).enumerate() {
                        for (x, (o, s)) in o.chunks_exact_mut(4).zip(s.chunks_exact(3)).enumerate() {
                            o.copy_from_slice(&[s[0], s[1], s[2], a[r * p.sy + x]]);
                        }
                    }
                    Img::Packed { pix: Pix::Rgba, w: p.w, h: p.h, data }
                });
                let (img, rest) = match alpha_img.map(Ok).or_else(|| maps.first().and_then(|m| m.map_planes(p))) {
                    Some(Ok(img)) if p.a.is_some() => (img, &maps[..]),
                    Some(Ok(img)) => (img, &maps[1..]),
                    Some(Err(e)) => {
                        *err.lock().unwrap() = Some(e);
                        return Pend::Ready(None);
                    }
                    None => (Img::Yuv(Yuv::from_planes(p)), &maps[..]),
                };
                let sei = if want_sei { v.sei_unregistered(d) } else { vec![] };
                let (pts, dur) = frame_timing(&v, info, win, d);
                let f = VFrame { pts, dur, img, key: v.key[d], meta: vec![], sei, mafd: None };
                if rest.is_empty() {
                    return Pend::Ready(Some(f));
                }
                let (ftx, frx) = std::sync::mpsc::sync_channel(1);
                sc.spawn(move |_| {
                    let _ = ftx.send(apply_head(rest, f));
                });
                Pend::Later(frx)
            },
            |d, f| {
                let f = match f {
                    Pend::Ready(f) => f,
                    Pend::Later(rx) => match rx.recv() {
                        Ok(Ok(f)) => Some(f),
                        Ok(Err(e)) => {
                            *err.lock().unwrap() = Some(e);
                            None
                        }
                        Err(_) => None,
                    },
                };
                match f {
                    Some(mut f) => {
                        if let Some(sp) = probe {
                            f.mafd = Some(scorer.score(sp, d, &f));
                        }
                        tx.send(Msg::F(Frame::V(f))).is_ok()
                    }
                    None => false,
                }
            },
        )
    });
    v.reads.store(3, std::sync::atomic::Ordering::Relaxed);
    let n = n?;
    let _ = n;
    if let Some(e) = err.into_inner().unwrap() {
        return Err(e);
    }
    Ok(())
}

/// The bits per sample a native FLAC file's STREAMINFO declares (16 when it is not FLAC).
fn flac_bits(path: &Path) -> u32 {
    use std::io::Read;
    let mut h = [0u8; 22];
    match std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut h)) {
        Ok(()) if &h[..4] == b"fLaC" && h[4] & 0x7f == 0 => ((((h[20] & 1) as u32) << 4) | (h[21] >> 4) as u32) + 1,
        _ => 16,
    }
}

/// Samples per frame as FFmpeg's demuxers and decoders deliver them: PCM in packets of about
/// 1/10 s rounded down to a power of two (`ff_pcm_default_packet_size`); other codecs one
/// frame per decoded packet (0).
fn codec_frame(codec: &str, rate: u32) -> usize {
    if codec.starts_with("pcm_") {
        let n = (rate / 10).max(1);
        1 << (31 - n.leading_zeros())
    } else {
        0
    }
}

struct ChanSink<'a> {
    tx: &'a SyncSender<Msg>,
    channels: usize,
    rate: u32,
    frame: usize,
    buf: Vec<f32>,
    pts: i64,
    /// Samples still to drop at the start, and samples left to send (window end).
    skip: usize,
    left: Option<usize>,
    stopped: bool,
    flush_dust: bool,
}

#[derive(Debug)]
struct Stop;
impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stop")
    }
}
impl std::error::Error for Stop {}

impl ChanSink<'_> {
    fn send(&mut self, data: Vec<f32>) -> Result<()> {
        let n = data.len() / self.channels;
        let f = AFrame { pts: self.pts, data, channels: self.channels, meta: vec![] };
        self.pts += n as i64;
        if self.tx.send(Msg::F(Frame::A(f))).is_err() {
            self.stopped = true;
            return Err(Stop.into());
        }
        Ok(())
    }
}

impl crate::media::audio::Sink for ChanSink<'_> {
    fn start(&mut self, rate: u32, channels: usize) {
        self.rate = rate;
        self.channels = channels.max(1);
    }
    fn keep_tail(&self) -> bool {
        true
    }
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        let c = self.channels;
        // libopus leaves numerical dust (1e-34) where FFmpeg's Opus decoder gives exact
        // silence: below -600 dB it is zero.
        let flushed: Vec<f32>;
        let samples = if self.flush_dust && samples.iter().any(|x| *x != 0.0 && x.abs() < 1e-30) {
            flushed = samples.iter().map(|&x| if x.abs() < 1e-30 { 0.0 } else { x }).collect();
            &flushed[..]
        } else {
            samples
        };
        let mut s = samples;
        if self.skip > 0 {
            let k = (self.skip * c).min(s.len());
            s = &s[k..];
            self.skip -= k / c;
        }
        if let Some(left) = self.left.as_mut() {
            let k = (*left * c).min(s.len());
            s = &s[..k];
            *left -= k / c;
        }
        if self.frame == 0 {
            // One frame per decoded packet.
            if !s.is_empty() {
                self.send(s.to_vec())?;
            }
            if self.left == Some(0) {
                return Err(Stop.into());
            }
            return Ok(());
        }
        self.buf.extend_from_slice(s);
        let k = self.frame * c;
        while self.buf.len() >= k {
            let d: Vec<f32> = self.buf.drain(..k).collect();
            self.send(d)?;
        }
        if self.left == Some(0) {
            return Err(Stop.into());
        }
        Ok(())
    }
}

/// `seek`: an input -ss was given. FFmpeg's input atrim then starts at -ss and counts -t/-to
/// from there (a track whose first sample comes later gets that much less); without it the
/// length counts from the first sample.
fn audio_source(path: &Path, st: &InStream, win: Window, start_time: f64, tx: &SyncSender<Msg>, container: bool, seek: bool) -> Result<()> {
    let PadInfo::A(a) = &st.info else { unreachable!() };
    let rate = a.rate as f64;
    let mut sink = ChanSink {
        tx,
        channels: a.channels,
        rate: a.rate,
        frame: codec_frame(&st.codec, a.rate),
        buf: vec![],
        pts: 0,
        skip: 0,
        left: None,
        stopped: false,
        flush_dust: st.codec == "opus",
    };
    let span = win.to - win.from;
    if span.is_finite() {
        sink.left = Some((span * rate).round().max(0.0) as usize);
    }
    let res = if container {
        let m = Mp4::open(path)?;
        let t = m.audio().ok_or_else(|| anyhow!("no audio track"))?;
        // Where the track's sound starts: after its empty edits (a delay), else at its first
        // presented sample. (A first packet that straddles the edit's start still plays its
        // tail, so the sample times alone would start one packet late.)
        let a0 = if t.edits.iter().any(|e| e.media_time >= 0) {
            t.edits.iter().take_while(|e| e.media_time < 0).map(|e| e.duration as f64 / m.movie_timescale.max(1) as f64).sum::<f64>()
        } else {
            let pres = crate::media::mp4::presentation(t, m.movie_timescale);
            let a0 = pres.iter().flatten().fold(f64::INFINITY, |x, y| x.min(*y));
            if a0.is_finite() {
                a0
            } else {
                start_time
            }
        };
        // The track from where it plays (no silence before a late start), or from the seek.
        let from = (start_time + win.from).max(a0);
        sink.pts = ((from - win.shift) * rate).round() as i64;
        if seek && span.is_finite() {
            let end = start_time + win.to;
            sink.left = Some(((end - from) * rate).round().max(0.0) as usize);
        }
        crate::media::audio::decode_track_at(&m, t, from, &mut sink).map(|_| ())
    } else {
        sink.skip = (win.from * rate).round() as usize;
        sink.pts = ((win.from - win.shift) * rate).round() as i64;
        crate::media::audio::decode_file_into(path, &mut sink).map(|_| ())
    };
    match res {
        Err(e) if e.downcast_ref::<Stop>().is_some() => {}
        Err(e) => return Err(e),
        Ok(()) => {}
    }
    if !sink.stopped && !sink.buf.is_empty() {
        let d = std::mem::take(&mut sink.buf);
        let _ = sink.send(d);
    }
    Ok(())
}

fn image_source(files: &[PathBuf], rate: Q, looped: bool, win: Window, head: &Head, tx: &SyncSender<Msg>) -> Result<()> {
    use rayon::prelude::*;
    let maps: Vec<&dyn MapFilter> = head.iter().map(|h| h.as_map().expect("hoisted")).collect();
    let max_frames = if win.to.is_finite() { ((win.to - win.from) * rate.f()).ceil() as usize } else { usize::MAX };
    let first = (win.from * rate.f()).round() as usize;
    if looped && files.len() == 1 {
        let img = read_image(&files[0])?;
        for k in 0..max_frames {
            let f = apply_head(&maps, VFrame { pts: k as i64, dur: 1, img: img.clone(), key: true, meta: vec![], sei: vec![], mafd: None })?;
            if tx.send(Msg::F(Frame::V(f))).is_err() {
                break;
            }
        }
        return Ok(());
    }
    let end = files.len().min(first.saturating_add(max_frames));
    if first >= end {
        return Ok(());
    }
    // Pictures decode in parallel, a batch at a time, and leave in order.
    let batch = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16) * 2;
    let mut k = first;
    while k < end {
        let hi = (k + batch).min(end);
        let frames: Vec<Result<VFrame>> = (k..hi)
            .into_par_iter()
            .map(|i| {
                apply_head(&maps, VFrame { pts: (i - first) as i64, dur: 1, img: read_image(&files[i])?, key: true, meta: vec![], sei: vec![], mafd: None })
            })
            .collect();
        for f in frames {
            if tx.send(Msg::F(Frame::V(f?))).is_err() {
                return Ok(());
            }
        }
        k = hi;
    }
    Ok(())
}

fn pipe_source(
    reader: &std::sync::Mutex<Box<dyn std::io::Read + Send>>,
    first: &std::sync::Mutex<Option<Img>>,
    rate: Q,
    win: Window,
    head: &Head,
    tx: &SyncSender<Msg>,
) -> Result<()> {
    use rayon::prelude::*;
    let maps: Vec<&dyn MapFilter> = head.iter().map(|h| h.as_map().expect("hoisted")).collect();
    let max_frames = if win.to.is_finite() { ((win.to - win.from) * rate.f()).ceil() as usize } else { usize::MAX };
    let skip = (win.from * rate.f()).round() as usize;
    let mut r = reader.lock().unwrap();
    let mut n = 0usize;
    let mut sent = 0usize;
    let mut pending: Vec<Img> = first.lock().unwrap().take().into_iter().collect();
    let batch = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16) * 2;
    loop {
        // Read a batch of pictures, decode them in parallel.
        let mut raw: Vec<Vec<u8>> = vec![];
        let mut ended = false;
        while raw.len() + pending.len() < batch {
            match next_picture(&mut **r)? {
                Some(b) => raw.push(b),
                None => {
                    ended = true;
                    break;
                }
            }
        }
        let decoded: Vec<Result<Img>> = raw.par_iter().map(|b| decode_image(b, "pipe")).collect();
        for d in decoded {
            pending.push(d?);
        }
        for img in pending.drain(..) {
            n += 1;
            if n <= skip {
                continue;
            }
            if sent >= max_frames {
                return Ok(());
            }
            let f = apply_head(&maps, VFrame { pts: sent as i64, dur: 1, img, key: true, meta: vec![], sei: vec![], mafd: None })?;
            sent += 1;
            if tx.send(Msg::F(Frame::V(f))).is_err() {
                return Ok(());
            }
        }
        if ended {
            return Ok(());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn raw_source(
    reader: &std::sync::Mutex<Box<dyn std::io::Read + Send>>,
    pix: RawPix,
    w: usize,
    h: usize,
    rate: Q,
    win: Window,
    head: &Head,
    tx: &SyncSender<Msg>,
) -> Result<()> {
    let maps: Vec<&dyn MapFilter> = head.iter().map(|h| h.as_map().expect("hoisted")).collect();
    let max_frames = if win.to.is_finite() { ((win.to - win.from) * rate.f()).ceil() as usize } else { usize::MAX };
    let skip = (win.from * rate.f()).round() as usize;
    let mut r = reader.lock().unwrap();
    let size = pix.frame_bytes(w, h);
    let mut n = 0usize;
    let mut sent = 0usize;
    loop {
        let mut buf = vec![0u8; size];
        if !read_exact_or_end(&mut **r, &mut buf)? {
            return Ok(());
        }
        n += 1;
        if n <= skip {
            continue;
        }
        if sent >= max_frames {
            return Ok(());
        }
        let f = apply_head(&maps, VFrame { pts: sent as i64, dur: 1, img: pix.image(w, h, buf), key: true, meta: vec![], sei: vec![], mafd: None })?;
        sent += 1;
        if tx.send(Msg::F(Frame::V(f))).is_err() {
            return Ok(());
        }
    }
}

/// The clips in turn, each moved after the previous one's end and rescaled into the first
/// clip's time base (`target`). Audio must keep one sample rate and channel count.
fn concat_source(files: &[PathBuf], media: Media, target: &PadInfo, head: &Head, tx: &SyncSender<Msg>) -> Result<()> {
    let ttb = match target {
        PadInfo::V(v) => v.tb,
        PadInfo::A(a) => a.tb,
    };
    let maps: Vec<&dyn MapFilter> = head.iter().map(|h| h.as_map().expect("hoisted")).collect();
    let mut offset = 0f64;
    for path in files {
        let inp = open(&Input { path: path.to_string_lossy().into_owned(), ..Default::default() })?;
        let Some(si) = inp.streams.iter().position(|s| s.media == media) else { continue };
        let st = inp.streams[si].clone();
        if let (PadInfo::A(a), PadInfo::A(t)) = (&st.info, target) {
            if (a.rate, a.channels) != (t.rate, t.channels) {
                bail!(
                    "concat: {} has {} Hz {} ch audio, the first clip {} Hz {} ch: convert the clips first",
                    path.display(),
                    a.rate,
                    a.channels,
                    t.rate,
                    t.channels
                );
            }
        }
        let (tx2, rx2): (SyncSender<Msg>, Receiver<Msg>) = std::sync::mpsc::sync_channel(4);
        let win = Window { from: 0.0, to: f64::INFINITY, shift: inp.start_time };
        let tb = match &st.info {
            PadInfo::V(v) => v.tb,
            PadInfo::A(a) => a.tb,
        };
        let off_ticks = (offset / ttb.f()).round() as i64;
        let mut last_end = 0i64;
        // Whether the rest is still wanted.
        let more: bool = std::thread::scope(|s| -> Result<bool> {
            let inp_ref = &inp;
            s.spawn(move || {
                let res = match st.media {
                    Media::Video => video_source(
                        match &inp_ref.kind {
                            Kind::Container { path } => path,
                            _ => return,
                        },
                        &inp_ref.spec,
                        &st,
                        win,
                        inp_ref.start_time,
                        &vec![],
                        0,
                        None,
                        None,
                        false,
                        &tx2,
                    ),
                    Media::Audio => audio_source(
                        match &inp_ref.kind {
                            Kind::Container { path } | Kind::AudioFile { path } => path,
                            _ => return,
                        },
                        &st,
                        win,
                        inp_ref.start_time,
                        &tx2,
                        matches!(inp_ref.kind, Kind::Container { .. }),
                        false,
                    ),
                };
                let _ = tx2.send(Msg::End(res));
            });
            for m in rx2 {
                match m {
                    Msg::F(Frame::V(mut f)) => {
                        f.pts = rescale(f.pts, tb, ttb) + off_ticks;
                        f.dur = rescale(f.dur, tb, ttb);
                        last_end = f.pts + f.dur;
                        let f = apply_head(&maps, f)?;
                        if tx.send(Msg::F(Frame::V(f))).is_err() {
                            return Ok(false);
                        }
                    }
                    Msg::F(Frame::A(mut a)) => {
                        a.pts += off_ticks;
                        last_end = a.pts + a.samples() as i64;
                        if tx.send(Msg::F(Frame::A(a))).is_err() {
                            return Ok(false);
                        }
                    }
                    Msg::Until(_) => {}
                    Msg::End(r) => return r.map(|_| true),
                }
            }
            Ok(true)
        })?;
        if !more {
            return Ok(());
        }
        // The next clip starts where the longest stream of this one ends, for its picture and
        // its sound alike (each following its own end, they drifted apart clip by clip).
        offset = if inp.duration > 0.0 { offset + inp.duration } else { offset.max(last_end as f64 * ttb.f()) };
    }
    Ok(())
}

/// A file read again and again, each turn `turn` seconds after the one before.
#[allow(clippy::too_many_arguments)]
fn loop_source(file: &Kind, times: Option<u64>, turn: f64, f: &InFile, st: &InStream, win: Window, head: &Head, tx: &SyncSender<Msg>) -> Result<()> {
    let maps: Vec<&dyn MapFilter> = head.iter().map(|h| h.as_map().expect("hoisted")).collect();
    for k in 0..=times.unwrap_or(u64::MAX) {
        let at = k as f64 * turn;
        // A -ss skips the start of the first turn only.
        let win = Window { from: if k == 0 { win.from } else { 0.0 }, to: win.to - at, shift: win.shift - at };
        if win.to <= 0.0 {
            break;
        }
        let (tx2, rx2): (SyncSender<Msg>, Receiver<Msg>) = std::sync::mpsc::sync_channel(4);
        let more = std::thread::scope(|s| -> Result<bool> {
            s.spawn(|| {
                let tx2 = tx2;
                let res = match (file, st.media) {
                    (Kind::Container { path }, Media::Video) => video_source(path, &f.spec, st, win, f.start_time, &vec![], 0, None, None, false, &tx2),
                    (Kind::Container { path }, _) => audio_source(path, st, win, f.start_time, &tx2, true, win.from > 0.0),
                    (Kind::AudioFile { path }, _) => audio_source(path, st, win, 0.0, &tx2, false, win.from > 0.0),
                    _ => unreachable!("looped() takes files"),
                };
                let _ = tx2.send(Msg::End(res));
            });
            let mut any = false;
            for m in rx2 {
                let frame = match m {
                    Msg::F(Frame::V(v)) => Frame::V(apply_head(&maps, v)?),
                    Msg::F(a) => a,
                    Msg::Until(_) => continue,
                    Msg::End(r) => {
                        r?;
                        break;
                    }
                };
                any = true;
                if tx.send(Msg::F(frame)).is_err() {
                    return Ok(false);
                }
            }
            // A turn without frames would go on for ever.
            Ok(any || k == 0)
        })?;
        if !more {
            break;
        }
    }
    Ok(())
}

fn lavfi_source(spec: &str, st: &InStream, head: &Head, tx: &SyncSender<Msg>) -> Result<()> {
    // The stateless filters hoisted onto this source (scale, format, crop, ...): applied here as
    // the other sources apply them (they were dropped, so `-f lavfi -i color -vf scale=16:16`
    // wrote unscaled pictures).
    let maps: Vec<&dyn MapFilter> = head.iter().map(|h| h.as_map().expect("hoisted")).collect();
    let (name, o) = lavfi_parse(spec)?;
    let dur = st.duration;
    match &st.info {
        PadInfo::V(v) => {
            let c = super::filters::color(o.any(&["c", "color"]).unwrap_or("black"))?;
            let (yy, uu, vv) = super::filters::yuv_of(c, false);
            let n = if dur.is_finite() { (dur * v.fps.f() - 1e-9).ceil() as i64 } else { i64::MAX };
            let (cw, ch) = (v.w.div_ceil(2), v.h.div_ceil(2));
            for k in 0..n {
                let img = if name == "color" {
                    Yuv { w: v.w, h: v.h, y: vec![yy; v.w * v.h], u: vec![uu; cw * ch], v: vec![vv; cw * ch] }
                } else {
                    // A moving gradient test card (not FFmpeg's testsrc pattern).
                    let mut y = Yuv::new(v.w, v.h);
                    for r in 0..v.h {
                        for x in 0..v.w {
                            y.y[r * v.w + x] = (16 + ((x + r + k as usize * 4) % 220)) as u8;
                        }
                    }
                    y
                };
                let f = apply_head(&maps, VFrame { pts: k, dur: 1, img: Img::Yuv(img), key: true, meta: vec![], sei: vec![], mafd: None })?;
                if tx.send(Msg::F(Frame::V(f))).is_err() {
                    break;
                }
            }
        }
        PadInfo::A(a) => {
            let freq: f64 = o.any(&["f", "frequency"]).map(|v| v.parse()).transpose()?.unwrap_or(440.0);
            let n = if dur.is_finite() { (dur * a.rate as f64).round() as i64 } else { i64::MAX };
            let mut k = 0i64;
            while k < n {
                let m = 1024.min(n - k) as usize;
                let mut data = Vec::with_capacity(m * a.channels);
                for i in 0..m {
                    let t = (k + i as i64) as f64 / a.rate as f64;
                    let s = if name == "sine" { (2.0 * std::f64::consts::PI * freq * t).sin() as f32 * 0.125 } else { 0.0 };
                    for _ in 0..a.channels {
                        data.push(s);
                    }
                }
                if tx.send(Msg::F(Frame::A(AFrame { pts: k, data, channels: a.channels, meta: vec![] }))).is_err() {
                    break;
                }
                k += m as i64;
            }
        }
    }
    Ok(())
}
