//! ISOBMFF (MP4 / MOV / M4A) demuxer: tracks, sample tables, edit lists, fragments.
//!
//! Only the index is parsed; sample bytes are read on demand with positional reads, so one
//! [`Mp4`] can be shared by several decoding threads.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};

/// Largest index box (`moov`, or all `moof` boxes together) read into memory. A two-hour
/// 60 fps file needs under 10 MiB; anything near this is a damaged or hostile file.
const MAX_INDEX_BYTES: u64 = 256 << 20;
/// Samples one file may list, all its tracks together (an index of fixed-size samples expands
/// from a few bytes, even on a sparse file: this bounds the memory the index takes, 40 bytes a
/// sample, to 640 MiB). 77 hours of 60 fps video, or 99 hours of AAC audio; PCM audio listed
/// frame by frame is grouped first (see `sample_table`) and counts far less.
pub const MAX_SAMPLES: u64 = 1 << 24;
/// Largest sample read into memory. A compressed video frame is a few megabytes at most.
pub const MAX_SAMPLE_BYTES: u32 = 256 << 20;
/// Edit list entries one track may have (real files have one to a few hundred).
pub const MAX_EDITS: u32 = 1 << 16;
/// Track boxes one file may declare (real files have a handful).
pub const MAX_TRACKS: usize = 256;
/// Sample descriptions one track may list in `stsd` (real files have one, rarely a few).
pub const MAX_STSD_ENTRIES: usize = 256;
/// Movie fragments (`moof` boxes) one file may have: 4.8 hours at one fragment per frame at
/// 60 fps; real files have one per second or per group of pictures.
pub const MAX_FRAGMENTS: usize = 1 << 20;
/// What each `moof` is charged against [`MAX_INDEX_BYTES`] besides its body: its header and
/// the record kept for it, so that empty fragments are not free.
const FRAGMENT_OVERHEAD: u64 = 64;

/// A structured "this file cannot be handled natively" error. The CLI prints it as JSON with
/// the detected codec or container so that an agent can react without parsing prose.
#[derive(Debug, Clone)]
pub struct Unsupported {
    pub what: &'static str,
    pub detected: String,
    pub path: PathBuf,
}

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.what {
            "container" if is_sound(&self.detected) => write!(
                f,
                "{} is a sound file ({}): there is no video in it. `retina audio`, `retina probe` and `retina -i` read it",
                self.path.display(),
                self.detected
            ),
            "container" | "audio file" => write!(
                f,
                "unsupported container `{}` in {}: retina reads MP4, MOV, M4V, WebM, MKV, NUT, WAV, MP3, FLAC and Ogg files, PNG and JPEG images as -i inputs, and standalone PNG images with probe",
                self.detected,
                self.path.display()
            ),
            _ => write!(
                f,
                "unsupported {} codec `{}` in {}: this build decodes H.264, HEVC, VP8, VP9, AV1 and FFV1 video and AAC, MP3, Opus, Vorbis, FLAC, ALAC and PCM audio",
                self.what,
                self.detected,
                self.path.display()
            ),
        }
    }
}

impl std::error::Error for Unsupported {}

impl Unsupported {
    /// What the file is was recognised: Retina lacks it. Otherwise the file may be no media file.
    pub fn known(&self) -> bool {
        !matches!(self.detected.as_str(), "unknown" | "empty file" | "")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Other,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub offset: u64,
    pub size: u32,
    /// Decode time, media timescale.
    pub dts: i64,
    /// Composition (presentation) time before the edit list, media timescale.
    pub cts: i64,
    pub duration: u32,
    pub sync: bool,
    /// 1-based sample description index.
    pub sdi: u32,
    /// Decoded but never shown (a Matroska invisible frame, a VP8 alt-ref frame).
    pub hidden: bool,
}

/// One edit-list entry, in the movie timescale (duration) and the media timescale (start).
#[derive(Clone, Copy, Debug)]
pub struct Edit {
    pub duration: u64,
    /// -1 is an empty edit (a delay).
    pub media_time: i64,
    pub rate: f64,
}

/// The sample description, parsed enough to pick a decoder, plus its raw bytes for remuxing.
#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub fourcc: [u8; 4],
    /// The whole sample entry box, header included.
    pub raw: Vec<u8>,
    /// Canonical codec name: h264, hevc, vp9, av1, aac, mp3, opus, flac, alac, pcm_s16le, ...
    pub codec: String,
    pub width: u16,
    pub height: u16,
    pub channels: u16,
    /// Speaker positions in WAVE bit order, zero when unknown.
    pub channel_mask: u32,
    pub sample_size: u16,
    pub sample_rate: u32,
    /// avcC body, AudioSpecificConfig, dOps body, dfLa body or ALAC magic cookie.
    pub config: Vec<u8>,
    /// MPEG-4 object type indication from `esds`.
    pub oti: u8,
    /// Sample (pixel) aspect ratio from `pasp`, else from the H.264 SPS; (0, 0) when unknown.
    pub sar: (u32, u32),
    /// Chroma siting from the Matroska Colour element: Some(true) for left (FFmpeg's
    /// `chroma_location=left`), None when the container does not say.
    pub chroma_left: Option<bool>,
    /// Matroska AlphaMode 1: the VP8/VP9 frames carry an alpha plane in BlockAdditions.
    pub alpha: bool,
}

impl Entry {
    /// The sample aspect ratio in lowest terms, 1:1 when unknown or invalid. A ratio whose
    /// terms do not fit 16 bits (`pasp` holds 32, the H.264 VUI 16) is the closest fraction
    /// whose terms both do, so the container and the stream state the same shape.
    pub fn pixel_aspect(&self) -> (u32, u32) {
        match self.sar {
            (n, d) if n > 0 && d > 0 => bounded_ratio(n, d, 65_535),
            _ => (1, 1),
        }
    }
    /// Width of the picture as displayed (before any rotation): the coded width scaled by the
    /// sample aspect ratio.
    pub fn display_width(&self) -> u32 {
        let (n, d) = self.pixel_aspect();
        ((self.width as u64 * n as u64 + d as u64 / 2) / d as u64).max(1) as u32
    }
}

/// `n / d` in lowest terms when both fit `max`. Otherwise the simplest fraction within a
/// relative 2^-15 of it (under half a pixel at any width a picture can have; 80000:40001
/// becomes 2:1, what the source's own SPS usually says), and failing that the fraction with
/// both terms at most `max` closest to it (continued fractions: the best of the last
/// convergent and the largest semiconvergent that fit).
pub fn bounded_ratio(n: u32, d: u32, max: u32) -> (u32, u32) {
    let g = gcd(n, d);
    let (n, d) = (n / g, d / g);
    if n <= max && d <= max {
        return (n, d);
    }
    let x = n as f64 / d as f64;
    let tol = x / 32_768.;
    if let Some((p, q)) = simplest_between(x - tol, x + tol, 64).filter(|&(p, q)| p >= 1 && q >= 1 && p <= max as u64 && q <= max as u64) {
        return (p as u32, q as u32);
    }
    let (max, x) = (max as u64, n as f64 / d as f64);
    let (mut p0, mut q0, mut p1, mut q1) = (0u64, 1u64, 1u64, 0u64);
    let (mut a_n, mut a_d) = (n as u64, d as u64);
    let mut best = (1u64, 1u64);
    while a_d != 0 {
        let a = a_n / a_d;
        let (p2, q2) = (a * p1 + p0, a * q1 + q0);
        if p2 > max || q2 > max {
            // The largest semiconvergent between the last two convergents that still fits.
            let room = |limit_from: u64, step: u64| if step == 0 { u64::MAX } else { (max - limit_from) / step };
            let k = room(p0, p1).min(room(q0, q1));
            let semi = (k * p1 + p0, k * q1 + q0);
            // A term of 0 is no ratio.
            let err = |(p, q): (u64, u64)| if p == 0 || q == 0 { f64::INFINITY } else { (p as f64 / q as f64 - x).abs() };
            best = if k > 0 && semi.1 > 0 && err(semi) < err((p1, q1)) { semi } else { (p1, q1) };
            break;
        }
        (p0, q0, p1, q1) = (p1, q1, p2, q2);
        best = (p1, q1);
        (a_n, a_d) = (a_d, a_n - a * a_d);
    }
    (best.0.max(1) as u32, best.1.max(1) as u32)
}

/// The fraction with the smallest terms in `[lo, hi]` (0 < lo < hi), by continued fractions.
fn simplest_between(lo: f64, hi: f64, depth: u32) -> Option<(u64, u64)> {
    if !(lo > 0. && lo < hi && hi < 1e12) || depth == 0 {
        return None;
    }
    let up = lo.ceil();
    if up <= hi {
        return Some((up as u64, 1));
    }
    let whole = lo.floor();
    // Both ends lie in (whole, whole + 1): the reciprocal of the fractional parts.
    let (p, q) = simplest_between(1. / (hi - whole), 1. / (lo - whole), depth - 1)?;
    Some((whole as u64 * p + q, p))
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 {
        a.max(1)
    } else {
        gcd(b, a % b)
    }
}

#[derive(Clone, Debug)]
pub struct Track {
    pub id: u32,
    pub kind: Kind,
    pub handler: [u8; 4],
    pub timescale: u32,
    pub entries: Vec<Entry>,
    /// Decode order.
    pub samples: Vec<Sample>,
    pub edits: Vec<Edit>,
    /// End of the last visible Matroska block, before synthesizing decode deltas.
    pub display_end: Option<i64>,
    /// Display rotation from the track matrix, degrees clockwise (0, 90, 180, 270).
    pub rotation: i32,
    /// The matrix mirrors the picture (negative determinant): it is flipped left to right,
    /// then turned by `rotation`.
    pub mirror: bool,
    pub tkhd_w: f64,
    pub tkhd_h: f64,
    pub language: [u8; 3],
    /// The first jump of more than 0.1 s in an audio track's timestamps beyond the stated length
    /// of the packet before it (a recorder whose sound stopped while its picture went on): where
    /// it starts (a presentation time, the clock of the video's `pts`) and how long it is, in
    /// seconds. Matroska only (an MP4
    /// sample lasts until the next one: there is no gap to find).
    pub timestamp_jump: Option<(f64, f64)>,
    /// Matroska BlockAdditional of id 1 per sample (the alpha channel of VP8/VP9): offset and
    /// size, size 0 for none. Empty when no sample has one.
    pub adds: Vec<(u64, u32)>,
    /// Matroska video only: the file's own clock, which `timescale` (1/90000) rounds. For reports
    /// that must show the stored timestamps (`retina motion`); nothing else reads it.
    pub native: Option<NativeClock>,
}

/// A Matroska track's clock as stored: TimestampScale (nanoseconds per tick) and, per sample in
/// decode order, its block timestamp and its duration in those ticks.
#[derive(Clone, Debug, PartialEq)]
pub struct NativeClock {
    pub ns_per_tick: u64,
    /// Block timestamps (cluster timestamp plus the block's offset), ticks.
    pub pts: Vec<i64>,
    /// BlockDuration or DefaultDuration, else the time to the next frame, rounded to ticks.
    pub dur: Vec<i64>,
    /// The track's DefaultDuration, nanoseconds, when it has one (stored rounded to the
    /// nanosecond, sometimes to the tick).
    pub default_ns: Option<u64>,
}

impl Track {
    /// The final decode delta may describe the last displayed picture,
    /// even when the packet holding that picture decodes earlier.
    pub(crate) fn media_end(&self) -> i64 {
        if let Some(end) = self.display_end {
            return end;
        }
        let end = self.samples.iter().map(|s| s.cts.saturating_add(s.duration as i64)).max().unwrap_or(0);
        if self.kind != Kind::Video || self.edits.is_empty() {
            return end;
        }
        let last = self.samples.iter().filter(|s| !s.hidden).map(|s| s.cts).max().unwrap_or(0);
        end.max(last.saturating_add(self.samples.last().map_or(0, |s| s.duration as i64)))
    }

    pub fn entry(&self) -> &Entry {
        &self.entries[0]
    }
    pub fn codec(&self) -> &str {
        self.entries.first().map(|e| e.codec.as_str()).unwrap_or("unknown")
    }
    /// Media duration in seconds (sum of sample durations).
    pub fn media_duration_s(&self) -> f64 {
        let d: u64 = self.samples.iter().map(|s| s.duration as u64).sum();
        d as f64 / self.timescale.max(1) as f64
    }
}

pub struct Mp4 {
    pub path: PathBuf,
    file: File,
    pub movie_timescale: u32,
    pub movie_duration: u64,
    pub tracks: Vec<Track>,
    pub major_brand: [u8; 4],
    pub size: u64,
    /// "mp4" (ISO BMFF: MP4, MOV, M4A) or the Matroska doc type ("webm", "matroska").
    pub container: String,
    /// Matroska only: the data ends inside an element.
    pub truncated: bool,
    /// Running count of samples indexed across all tracks (O(1) budget check).
    total_samples: u64,
}

impl Mp4 {
    pub fn open(path: &Path) -> Result<Mp4> {
        if !path.exists() {
            bail!("no such file: {}", path.display());
        }
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let size = file.metadata()?.len();
        if size == 0 {
            bail!("{} is empty", path.display());
        }
        let mut head = [0u8; 12];
        let n = super::read_at(&file, &mut head, 0).unwrap_or(0);
        if super::mkv::is_ebml(&head[..n]) {
            let p = super::mkv::parse(&file, size, path)?;
            let movie_duration = (p.duration_s * 1000.0).round().max(0.0) as u64;
            let total_samples = p.tracks.iter().map(|t| t.samples.len() as u64).sum();
            return Ok(Mp4 {
                path: path.to_path_buf(),
                file,
                movie_timescale: 1000,
                movie_duration,
                tracks: p.tracks,
                major_brand: *b"    ",
                size,
                container: p.doc_type,
                truncated: p.truncated,
                total_samples,
            });
        }
        if n < 8 || !is_isobmff(&head[..n]) {
            let detected = sniff(&head[..n]).to_string();
            if is_sound(&detected) {
                // A damaged sound file is reported as damaged.
                super::audio::open_sound(path)?;
            }
            return Err(Unsupported { what: "container", detected, path: path.to_path_buf() }.into());
        }
        let mut m = Mp4 {
            path: path.to_path_buf(),
            file,
            movie_timescale: 1000,
            movie_duration: 0,
            tracks: vec![],
            major_brand: *b"    ",
            size,
            container: "mp4".into(),
            truncated: false,
            total_samples: 0,
        };
        let mut trex: HashMap<u32, (u32, u32, u32, u32)> = HashMap::new();
        let mut trak_count = 0usize;
        let mut trex_count = 0usize;
        let mut pos = 0u64;
        let mut moofs: Vec<(u64, Vec<u8>)> = vec![];
        let mut moof_bytes = 0u64;
        while pos.checked_add(8).is_some_and(|e| e <= size) {
            let (typ, hdr, len) = m.box_at(pos, size)?;
            match &typ {
                b"ftyp" => {
                    let b = m.read(pos + hdr, 4)?;
                    m.major_brand.copy_from_slice(&b);
                }
                b"moov" => {
                    m.check_index("moov", len - hdr)?;
                    let body = m.read(pos + hdr, (len - hdr) as usize)?;
                    m.parse_moov(&body, &mut trex, &mut trak_count, &mut trex_count)?;
                }
                b"moof" => {
                    if moofs.len() >= MAX_FRAGMENTS {
                        bail!("{} has more than {MAX_FRAGMENTS} movie fragments (`moof` boxes): the file is damaged", path.display());
                    }
                    moof_bytes = moof_bytes.saturating_add(len - hdr).saturating_add(FRAGMENT_OVERHEAD);
                    m.check_index("moof", moof_bytes)?;
                    moofs.push((pos, m.read(pos + hdr, (len - hdr) as usize)?));
                }
                _ => {}
            }
            if len == 0 {
                break;
            }
            let Some(next) = pos.checked_add(len) else { break };
            pos = next;
        }
        if m.tracks.is_empty() && moofs.is_empty() {
            bail!("{} has no `moov` box: the file is truncated or still being written", path.display());
        }
        let mut track_index: HashMap<u32, usize> = HashMap::with_capacity(m.tracks.len());
        for (i, t) in m.tracks.iter().enumerate() {
            track_index.entry(t.id).or_insert(i);
        }
        for (at, body) in &moofs {
            m.parse_moof(*at, body, &trex, &track_index)?;
        }
        for t in &m.tracks {
            check_edits(t, m.movie_timescale).with_context(|| format!("{}: track {}", path.display(), t.id))?;
        }
        Ok(m)
    }

    fn check_index(&self, what: &str, bytes: u64) -> Result<()> {
        if bytes > MAX_INDEX_BYTES {
            bail!("{}: the `{what}` index is {bytes} bytes, more than the {} MiB limit: the file is damaged", self.path.display(), MAX_INDEX_BYTES >> 20);
        }
        Ok(())
    }

    fn box_at(&self, pos: u64, end: u64) -> Result<([u8; 4], u64, u64)> {
        let h = self.read(pos, 16.min((end - pos) as usize))?;
        let len32 = u32::from_be_bytes(h[0..4].try_into().unwrap()) as u64;
        let typ: [u8; 4] = h[4..8].try_into().unwrap();
        let (hdr, len) = match len32 {
            1 if h.len() >= 16 => (16, u64::from_be_bytes(h[8..16].try_into().unwrap())),
            0 => (8, end - pos),
            n => (8, n),
        };
        // A box is at least its header. One that runs past the end of the file is the last,
        // truncated box; its body is read (and checked) only when it is an index box.
        if len < hdr {
            bail!("{}: broken box header at byte {pos} (size {len} is smaller than the header)", self.path.display());
        }
        Ok((typ, hdr, len))
    }

    /// `len` bytes at `offset`. Sizes and offsets come from the file, so they are checked
    /// against its size before anything is allocated.
    pub fn read(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if offset.checked_add(len as u64).is_none_or(|e| e > self.size) {
            bail!("{}: {len} bytes at byte {offset} lie past the end of the file ({} bytes): the file is truncated or damaged", self.path.display(), self.size);
        }
        let mut buf = vec![0u8; len];
        super::read_exact_at(&self.file, &mut buf, offset)
            .with_context(|| format!("{}: read {len} bytes at {offset}: the file is truncated", self.path.display()))?;
        Ok(buf)
    }

    pub fn read_sample(&self, s: &Sample) -> Result<Vec<u8>> {
        if s.size > MAX_SAMPLE_BYTES {
            bail!(
                "{}: a sample of {} bytes is larger than the {} MiB a frame can be: the index is damaged",
                self.path.display(),
                s.size,
                MAX_SAMPLE_BYTES >> 20
            );
        }
        self.read(s.offset, s.size as usize)
    }

    pub fn video(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == Kind::Video && !t.samples.is_empty())
    }
    pub fn audio(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == Kind::Audio && !t.samples.is_empty())
    }

    /// Samples listed by all tracks, in O(1).
    fn sample_count(&self) -> u64 {
        self.total_samples
    }

    pub fn duration_s(&self) -> f64 {
        self.movie_duration as f64 / self.movie_timescale.max(1) as f64
    }

    fn parse_moov(&mut self, body: &[u8], trex: &mut HashMap<u32, (u32, u32, u32, u32)>, trak_count: &mut usize, trex_count: &mut usize) -> Result<()> {
        for (typ, b) in iter_children(body) {
            match &typ {
                b"mvhd" => {
                    let mut r = Reader::new(b);
                    let v = r.u8()?;
                    r.skip(3)?;
                    if v == 1 {
                        r.skip(16)?;
                        self.movie_timescale = r.u32()?;
                        self.movie_duration = r.u64()?;
                    } else {
                        r.skip(8)?;
                        self.movie_timescale = r.u32()?;
                        self.movie_duration = r.u32()? as u64;
                    }
                    // Edit list durations are in this timescale: 0 would make every one of them
                    // meaningless.
                    if self.movie_timescale == 0 {
                        bail!("{}: the movie timescale (`mvhd`) is 0: the file is damaged", self.path.display());
                    }
                }
                b"trak" => {
                    if *trak_count >= MAX_TRACKS {
                        bail!("{}: more than {MAX_TRACKS} track boxes: the file is damaged", self.path.display());
                    }
                    *trak_count += 1;
                    let mut budget = MAX_SAMPLES.saturating_sub(self.sample_count());
                    if let Some(t) = parse_trak(b, self.size, &mut budget).with_context(|| format!("{}: bad track", self.path.display()))? {
                        self.total_samples = self.total_samples.saturating_add(t.samples.len() as u64);
                        self.tracks.push(t);
                    }
                }
                b"mvex" => {
                    for (t, x) in iter_children(b) {
                        if &t == b"trex" {
                            if *trex_count >= MAX_TRACKS {
                                bail!("{}: more than {MAX_TRACKS} `trex` entries: the file is damaged", self.path.display());
                            }
                            *trex_count += 1;
                            let mut r = Reader::new(x);
                            r.skip(4)?;
                            let tid = r.u32()?;
                            let defaults = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                            trex.entry(tid).or_insert(defaults);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Append the samples of one movie fragment.
    fn parse_moof(&mut self, moof_at: u64, body: &[u8], trex: &HashMap<u32, (u32, u32, u32, u32)>, track_index: &HashMap<u32, usize>) -> Result<()> {
        for (typ, traf) in iter_children(body) {
            if &typ != b"traf" {
                continue;
            }
            let mut tid = 0;
            let (mut base, mut sdi, mut ddur, mut dsize, mut dflags) = (moof_at, 1u32, 0u32, 0u32, 0u32);
            let mut tfdt: Option<i64> = None;
            for (t, x) in iter_children(traf) {
                let mut r = Reader::new(x);
                match &t {
                    b"tfhd" => {
                        let flags = r.u32()? & 0xFF_FFFF;
                        tid = r.u32()?;
                        if let Some(&d) = trex.get(&tid) {
                            (sdi, ddur, dsize, dflags) = d;
                        }
                        if flags & 1 != 0 {
                            base = r.u64()?;
                        }
                        if flags & 2 != 0 {
                            sdi = r.u32()?;
                        }
                        if flags & 8 != 0 {
                            ddur = r.u32()?;
                        }
                        if flags & 0x10 != 0 {
                            dsize = r.u32()?;
                        }
                        if flags & 0x20 != 0 {
                            dflags = r.u32()?;
                        }
                    }
                    b"tfdt" => {
                        let v = r.u8()?;
                        r.skip(3)?;
                        tfdt = Some(if v == 1 { r.u64()? as i64 } else { r.u32()? as i64 });
                    }
                    b"trun" => {
                        let all_samples = self.sample_count();
                        let Some(&ti) = track_index.get(&tid) else { continue };
                        let track = &mut self.tracks[ti];
                        let vf = r.u32()?;
                        let (version, flags) = (vf >> 24, vf & 0xFF_FFFF);
                        let n = r.u32()? as u64;
                        let data_offset = if flags & 1 != 0 { r.u32()? as i32 as i64 } else { 0 };
                        let first_flags = if flags & 4 != 0 { Some(r.u32()?) } else { None };
                        // The count comes from the file: with per-sample fields it is bounded
                        // by the bytes that follow, without them by the data it describes.
                        let per_sample = 4 * (flags & 0xF00).count_ones() as u64;
                        let fits =
                            if per_sample > 0 { n.saturating_mul(per_sample) <= r.left() as u64 } else { n.saturating_mul(dsize.max(1) as u64) <= self.size };
                        let total = (track.samples.len() as u64).saturating_add(n);
                        if !fits || total > self.size || all_samples.saturating_add(n) > MAX_SAMPLES {
                            bail!("{}: a `trun` box says {n} samples, more than the file holds", self.path.display());
                        }
                        let Some(mut off) = base.checked_add_signed(data_offset) else {
                            bail!("{}: a `trun` data offset points before the start of the file", self.path.display());
                        };
                        let mut dts = match tfdt.take() {
                            Some(t) => t,
                            None => track.samples.last().map(|s| s.dts.saturating_add(s.duration as i64)).unwrap_or(0),
                        };
                        for i in 0..n {
                            let dur = if flags & 0x100 != 0 { r.u32()? } else { ddur };
                            let size = if flags & 0x200 != 0 { r.u32()? } else { dsize };
                            if size as u64 > self.size {
                                bail!("{}: a fragment sample is {size} bytes, more than the whole file: the index is damaged", self.path.display());
                            }
                            let mut sf = if flags & 0x400 != 0 { r.u32()? } else { dflags };
                            if i == 0 {
                                if let Some(f) = first_flags {
                                    sf = f;
                                }
                            }
                            let cto = if flags & 0x800 != 0 {
                                let v = r.u32()?;
                                if version == 0 {
                                    v as i64
                                } else {
                                    v as i32 as i64
                                }
                            } else {
                                0
                            };
                            track.samples.push(Sample {
                                offset: off,
                                size,
                                dts,
                                cts: dts.saturating_add(cto),
                                duration: dur,
                                sync: sf & 0x1_0000 == 0,
                                sdi,
                                hidden: false,
                            });
                            off = off.saturating_add(size as u64);
                            dts = dts.saturating_add(dur as i64);
                        }
                        self.total_samples = self.total_samples.saturating_add(n);
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

fn is_isobmff(h: &[u8]) -> bool {
    h.len() >= 8 && matches!(&h[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"skip" | b"pnot" | b"styp")
}

/// A container (by `sniff`'s name) that Retina reads for its sound: no picture.
pub fn is_sound(detected: &str) -> bool {
    matches!(detected, "wav" | "ogg" | "flac" | "mp3")
}

/// Name a non-MP4 container from its magic bytes, for the error message.
pub fn sniff(h: &[u8]) -> &'static str {
    if h.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        "matroska/webm"
    } else if h.starts_with(b"RIFF") && h.len() >= 12 && &h[8..12] == b"AVI " {
        "avi"
    } else if h.starts_with(b"RIFF") && h.len() >= 12 && &h[8..12] != b"WAVE" {
        if &h[8..12] == b"WEBP" {
            "webp"
        } else {
            "riff"
        }
    } else if h.starts_with(b"RIFF") {
        "wav"
    } else if h.starts_with(b"fLaC") {
        "flac"
    } else if h.starts_with(b"ID3") {
        "mp3"
    } else if h.starts_with(b"OggS") {
        "ogg"
    } else if h.starts_with(b"FLV") {
        "flv"
    } else if h.starts_with(b"GIF87a") || h.starts_with(b"GIF89a") {
        // Before MPEG-TS: its sync byte, 0x47, is the letter G.
        "gif"
    } else if h.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if h.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpeg"
    } else if h.starts_with(b"BM") {
        "bmp"
    } else if h.starts_with(b"II*\0") || h.starts_with(b"MM\0*") {
        "tiff"
    } else if h.first() == Some(&0x47) {
        "mpeg-ts"
    } else if h.starts_with(&[0, 0, 1, 0xBA]) {
        "mpeg-ps"
    } else if h.starts_with(&[0, 0, 0, 1]) || h.starts_with(&[0, 0, 1]) {
        "h264 annex-b elementary stream"
    } else if h.is_empty() {
        "empty file"
    } else {
        "unknown"
    }
}

/// Lazily iterate the child boxes of a box body.
fn iter_children(body: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut p = 0usize;
    std::iter::from_fn(move || {
        if p + 8 > body.len() {
            return None;
        }
        let len32 = u32::from_be_bytes(body[p..p + 4].try_into().unwrap()) as usize;
        let typ: [u8; 4] = body[p + 4..p + 8].try_into().unwrap();
        let (hdr, len) = match len32 {
            1 if p + 16 <= body.len() => (16, usize::try_from(u64::from_be_bytes(body[p + 8..p + 16].try_into().unwrap())).unwrap_or(usize::MAX)),
            0 => (8, body.len() - p),
            n => (8, n),
        };
        if len < hdr || p.checked_add(len).is_none_or(|e| e > body.len()) {
            p = body.len();
            return None;
        }
        let slice = &body[p + hdr..p + len];
        p += len;
        Some((typ, slice))
    })
}

/// Iterate the child boxes of a box body.
pub fn children(body: &[u8]) -> Vec<([u8; 4], &[u8])> {
    iter_children(body).collect()
}

fn child<'a>(body: &'a [u8], typ: &[u8; 4]) -> Option<&'a [u8]> {
    iter_children(body).find(|(t, _)| t == typ).map(|(_, b)| b)
}

pub struct Reader<'a> {
    b: &'a [u8],
    pub p: usize,
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Reader { b, p: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.p + n > self.b.len() {
            bail!("box ends early");
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    /// Bytes not read yet.
    pub fn left(&self) -> usize {
        self.b.len().saturating_sub(self.p)
    }
    /// A table count from the file, checked against the bytes left for its entries.
    pub fn count(&mut self, entry_bytes: usize, what: &str) -> Result<usize> {
        let n = self.u32()? as usize;
        if n.saturating_mul(entry_bytes) > self.left() {
            bail!("`{what}` says {n} entries but holds {} bytes", self.left());
        }
        Ok(n)
    }
    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.b[self.p.min(self.b.len())..];
        self.p = self.b.len();
        s
    }
}

fn parse_trak(b: &[u8], file_size: u64, budget: &mut u64) -> Result<Option<Track>> {
    let tkhd = child(b, b"tkhd").ok_or_else(|| anyhow!("no tkhd"))?;
    let mut r = Reader::new(tkhd);
    let v = r.u8()?;
    r.skip(3)?;
    let id = if v == 1 {
        r.skip(16)?;
        let id = r.u32()?;
        r.skip(4 + 8)?;
        id
    } else {
        r.skip(8)?;
        let id = r.u32()?;
        r.skip(4 + 4)?;
        id
    };
    r.skip(8 + 2 + 2 + 2 + 2)?;
    let mut mx = [0i32; 9];
    for m in mx.iter_mut() {
        *m = r.u32()? as i32;
    }
    let tkhd_w = r.u32()? as f64 / 65536.0;
    let tkhd_h = r.u32()? as f64 / 65536.0;
    // Rotation from the matrix [a b u; c d v; x y w] in 16.16 (x' = a x + c y, y' = b x + d y).
    // A negative determinant is a mirror: the matrix is a left-right flip followed by a
    // rotation, F R with F = diag(-1, 1), so R = F M = [-a -b; c d].
    let (a, bm, c, d) = (mx[0] as f64 / 65536.0, mx[1] as f64 / 65536.0, mx[3] as f64 / 65536.0, mx[4] as f64 / 65536.0);
    let mirror = a * d - bm * c < 0.0;
    let (a, bm) = if mirror { (-a, -bm) } else { (a, bm) };
    let rotation = ((bm.atan2(a).to_degrees().round() as i32).rem_euclid(360) + 360) % 360;
    let rotation = match rotation {
        r if (r - 90).abs() < 5 => 90,
        r if (r - 180).abs() < 5 => 180,
        r if (r - 270).abs() < 5 => 270,
        _ => 0,
    };

    let mut edits: Vec<Edit> = vec![];
    if let Some(elst) = child(b, b"edts").and_then(|e| child(e, b"elst")) {
        let mut r = Reader::new(elst);
        let v = r.u8()?;
        r.skip(3)?;
        let n = r.u32()?;
        if n > MAX_EDITS {
            bail!("the edit list has {n} entries, more than {MAX_EDITS}: the file is damaged");
        }
        for _ in 0..n {
            let (duration, media_time) = if v == 1 { (r.u64()?, r.u64()? as i64) } else { (r.u32()? as u64, r.u32()? as i32 as i64) };
            let rate = r.u32()? as i32 as f64 / 65536.0;
            edits.push(Edit { duration, media_time, rate });
        }
        // Empty edits of no length say nothing: such a list is no edit list.
        if edits.iter().all(|e| e.media_time < 0 && e.duration == 0) {
            edits.clear();
        }
    }

    let mdia = child(b, b"mdia").ok_or_else(|| anyhow!("no mdia"))?;
    let mdhd = child(mdia, b"mdhd").ok_or_else(|| anyhow!("no mdhd"))?;
    let mut r = Reader::new(mdhd);
    let v = r.u8()?;
    r.skip(3)?;
    let timescale = if v == 1 {
        r.skip(16)?;
        let t = r.u32()?;
        r.skip(8)?;
        t
    } else {
        r.skip(8)?;
        let t = r.u32()?;
        r.skip(4)?;
        t
    };
    if timescale == 0 {
        bail!("the track's timescale is 0: the file is damaged");
    }
    let lang = r.u16().unwrap_or(0);
    let language = [((lang >> 10) & 31) as u8 + 0x60, ((lang >> 5) & 31) as u8 + 0x60, (lang & 31) as u8 + 0x60];
    let hdlr = child(mdia, b"hdlr").ok_or_else(|| anyhow!("no hdlr"))?;
    let handler: [u8; 4] = hdlr.get(8..12).ok_or_else(|| anyhow!("short hdlr"))?.try_into().unwrap();
    let kind = match &handler {
        b"vide" => Kind::Video,
        b"soun" => Kind::Audio,
        _ => Kind::Other,
    };
    let Some(stbl) = child(mdia, b"minf").and_then(|m| child(m, b"stbl")) else { return Ok(None) };

    let mut entries = vec![];
    if let Some(stsd) = child(stbl, b"stsd") {
        let mut p = 8usize;
        while p + 8 <= stsd.len() {
            let len = u32::from_be_bytes(stsd[p..p + 4].try_into().unwrap()) as usize;
            if len < 8 || p + len > stsd.len() {
                break;
            }
            if entries.len() >= MAX_STSD_ENTRIES {
                bail!("the `stsd` box lists more than {MAX_STSD_ENTRIES} sample descriptions: the file is damaged");
            }
            entries.push(parse_entry(&stsd[p..p + len], kind)?);
            p += len;
        }
    }
    if entries.is_empty() {
        return Ok(None);
    }

    let pcm = kind == Kind::Audio && entries.iter().all(|e| e.codec.starts_with("pcm_"));
    let samples = sample_table(stbl, file_size, budget, pcm)?;
    Ok(Some(Track {
        display_end: None,
        id,
        kind,
        handler,
        timescale,
        entries,
        samples,
        edits,
        rotation,
        mirror: mirror && kind == Kind::Video,
        tkhd_w,
        tkhd_h,
        language,
        timestamp_jump: None,
        adds: vec![],
        native: None,
    }))
}

fn parse_entry(raw: &[u8], kind: Kind) -> Result<Entry> {
    let fourcc: [u8; 4] = raw[4..8].try_into().unwrap();
    let mut e = Entry { fourcc, raw: raw.to_vec(), ..Default::default() };
    let body = &raw[8..];
    let fc = std::str::from_utf8(&fourcc).unwrap_or("????").trim().to_string();
    match kind {
        Kind::Video => {
            // SampleEntry(8) + VisualSampleEntry fixed part (70) then child boxes.
            let mut r = Reader::new(body);
            r.skip(8 + 16)?;
            e.width = r.u16()?;
            e.height = r.u16()?;
            let ext = body.get(78..).unwrap_or(&[]);
            e.codec = match &fourcc {
                b"avc1" | b"avc3" => "h264",
                b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => "hevc",
                b"vp08" => "vp8",
                b"vp09" => "vp9",
                b"av01" => "av1",
                b"mp4v" => "mpeg4",
                b"jpeg" | b"mjpa" | b"mjpb" => "mjpeg",
                b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" => "prores",
                _ => "",
            }
            .to_string();
            if e.codec.is_empty() {
                e.codec = fc;
            }
            for cfg in [b"avcC", b"hvcC", b"av1C", b"vpcC"] {
                if let Some(c) = child(ext, cfg) {
                    e.config = c.to_vec();
                    break;
                }
            }
            if let Some(p) = child(ext, b"pasp").filter(|p| p.len() >= 8) {
                e.sar = (u32::from_be_bytes(p[0..4].try_into().unwrap()), u32::from_be_bytes(p[4..8].try_into().unwrap()));
            } else if e.codec == "h264" {
                if let Some(sps) = super::h264::parse_avcc(&e.config).ok().and_then(|c| c.sps.first().and_then(|s| super::h264::parse_sps(s).ok())) {
                    e.sar = sps.sar;
                }
            }
        }
        Kind::Audio => {
            let mut r = Reader::new(body);
            r.skip(8)?;
            let version = r.u16()?;
            r.skip(6)?;
            e.channels = r.u16()?;
            e.sample_size = r.u16()?;
            r.skip(4)?;
            e.sample_rate = r.u32()? >> 16;
            // QuickTime sound description versions 1 and 2 have extra fields.
            // Version 2 states the LPCM layout in flags (float, big endian, signed), with the
            // bytes of one packet and the frames it holds.
            let mut lpcm = None;
            let ext_at = match version {
                1 => 28 + 16,
                2 => {
                    let mut r2 = Reader::new(&body[28..]);
                    r2.skip(4)?;
                    let rate = f64::from_bits(r2.u64()?);
                    e.sample_rate = if rate.is_finite() && rate > 0. && rate < u32::MAX as f64 { rate.round() as u32 } else { 0 };
                    e.channels = u16::try_from(r2.u32()?).unwrap_or(u16::MAX);
                    r2.skip(4)?;
                    e.sample_size = u16::try_from(r2.u32()?).unwrap_or(u16::MAX);
                    lpcm = Some(LpcmLayout { flags: r2.u32()?, bytes_per_packet: r2.u32()?, frames_per_packet: r2.u32()? });
                    28 + 36
                }
                _ => 28,
            };
            let ext = body.get(ext_at..).unwrap_or(&[]);
            // QuickTime AudioChannelLayout: version/flags, layout tag,
            // bitmap, description count. Only map tags with known order.
            if let Some(c) = child(ext, b"chan").filter(|c| c.len() >= 16) {
                let tag = u32::from_be_bytes(c[4..8].try_into().unwrap());
                e.channel_mask = match tag {
                    0x0001_0000 => u32::from_be_bytes(c[8..12].try_into().unwrap()),
                    0x006c_0004 => 0x33, // Quadraphonic
                    0x0071_0003 => 0x7,  // MPEG 3.0 A
                    0x0075_0005 => 0x37, // MPEG 5.0 A
                    0x0079_0006 => 0x3f, // MPEG 5.1 A
                    _ => 0,
                };
            }
            e.codec = match &fourcc {
                b"mp4a" => "aac",
                b"Opus" => "opus",
                b"fLaC" => "flac",
                b"alac" => "alac",
                b".mp3" => "mp3",
                b"ac-3" => "ac3",
                b"ec-3" => "eac3",
                b"ulaw" => "pcm_mulaw",
                b"alaw" => "pcm_alaw",
                _ => "",
            }
            .to_string();
            if let Some(pcm) = pcm_codec(&fourcc, e.sample_size, e.channels, lpcm, ext) {
                e.codec = pcm;
            }
            if e.codec.is_empty() {
                e.codec = fc;
            }
            // esds can sit directly in the entry or inside a QuickTime `wave` box.
            let esds = child(ext, b"esds").or_else(|| child(ext, b"wave").and_then(|w| child(w, b"esds")));
            if let Some(esds) = esds {
                if let Some((oti, dsi)) = parse_esds(esds) {
                    e.oti = oti;
                    e.config = dsi;
                    e.codec = match oti {
                        0x40 | 0x66 | 0x67 | 0x68 => "aac",
                        0x69 | 0x6B => "mp3",
                        0xA5 => "ac3",
                        0xA6 => "eac3",
                        0xDD => "vorbis",
                        _ => "aac",
                    }
                    .to_string();
                }
            }
            // A 16.16 sample entry cannot represent 88.2 or 96 kHz. For
            // AAC-LC use the high rate in the AudioSpecificConfig (5 bits
            // object type, then 4 bits frequency index).
            if e.codec == "aac" {
                if let [a, b, ..] = e.config.as_slice() {
                    match u16::from_be_bytes([*a, *b]) >> 7 {
                        0x20 => e.sample_rate = 96000,
                        0x21 => e.sample_rate = 88200,
                        _ => {}
                    }
                }
            }
            if let Some(d) = child(ext, b"dOps") {
                e.config = d.to_vec();
            }
            if let Some(d) = child(ext, b"dfLa") {
                e.config = d.to_vec();
                // The entry states at most 65535 Hz (a division of a higher rate): STREAMINFO
                // has the real one, 20 bits after its block sizes and frame sizes.
                if let Some(si) = d.get(8..42).filter(|_| d.get(4).is_some_and(|b| b & 0x7F == 0)) {
                    let rate = (si[10] as u32) << 12 | (si[11] as u32) << 4 | (si[12] as u32) >> 4;
                    if rate > 0 {
                        e.sample_rate = rate;
                    }
                }
            }
            if let Some(d) = child(ext, b"alac") {
                e.config = d.to_vec();
            }
        }
        Kind::Other => e.codec = fc,
    }
    Ok(e)
}

/// What a version 2 QuickTime sound description says about its LPCM samples.
#[derive(Clone, Copy, Debug)]
struct LpcmLayout {
    /// kAudioFormatFlag bits: 1 float, 2 big endian, 4 signed integer, 8 packed, 0x10 aligned
    /// high, 0x20 non-interleaved.
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
}

/// The PCM decoder name (`pcm_s24le`, ...) for an uncompressed sample description, as
/// libavformat reads it: the QuickTime four-character code, the `enda` box (directly in the
/// entry or nested in its `wave` box; 1 means little endian) for `twos`, `in24`, `in32`,
/// `fl32` and `fl64`, the version 2 format flags for `lpcm`, and `pcmC` for ISO `ipcm`/`fpcm`.
/// `None`: not a PCM entry. A description Retina cannot read exactly (non-interleaved,
/// unsigned wide, odd sizes, a packet that is not one frame) is named `pcm(...)` with the
/// reason, so decoding it is a structured "unsupported codec" error, never a misread.
fn pcm_codec(fourcc: &[u8; 4], sample_size: u16, channels: u16, lpcm: Option<LpcmLayout>, ext: &[u8]) -> Option<String> {
    let enda = child(ext, b"enda").or_else(|| child(ext, b"wave").and_then(|w| child(w, b"enda")));
    // A 16-bit field (libavformat reads its low byte); a one-byte box is read as that byte.
    let little = enda.and_then(|b| if b.len() >= 2 { Some(b[1]) } else { b.first().copied() }).map(|v| v == 1);
    let unsupported = |why: String| Some(format!("pcm({why})"));
    let (float, be, signed, bits): (bool, bool, bool, u32) = match fourcc {
        // 16-bit codes with another stated sample size, as libavformat maps them.
        b"sowt" | b"twos" => {
            let be = fourcc == b"twos";
            match sample_size {
                8 => (false, false, true, 8),
                24 => (false, be, true, 24),
                32 => (false, be, true, 32),
                _ => (false, be, true, 16),
            }
        }
        b"raw " if sample_size == 16 => (false, true, true, 16),
        b"raw " => (false, false, false, 8),
        b"in24" => (false, true, true, 24),
        b"in32" => (false, true, true, 32),
        b"fl32" => (true, true, true, 32),
        b"fl64" => (true, true, true, 64),
        b"lpcm" => {
            let Some(l) = lpcm else { return unsupported("lpcm without a version 2 sound description".into()) };
            let bits = sample_size as u32;
            if l.flags & 0x20 != 0 {
                return unsupported(format!("non-interleaved lpcm, flags {:#x}", l.flags));
            }
            let frame = (bits / 8) as u64 * channels as u64;
            if bits % 8 != 0 || (l.bytes_per_packet != 0 && l.bytes_per_packet as u64 != frame) || l.frames_per_packet > 1 {
                return unsupported(format!(
                    "lpcm of {bits} bits in {} bytes per packet of {} frames, flags {:#x}",
                    l.bytes_per_packet, l.frames_per_packet, l.flags
                ));
            }
            (l.flags & 1 != 0, l.flags & 2 != 0, l.flags & 4 != 0, bits)
        }
        // ISO/IEC 23003-5: pcmC is a full box, then format flags (bit 0: little endian) and
        // the sample size.
        b"ipcm" | b"fpcm" => {
            let Some(c) = child(ext, b"pcmC").filter(|c| c.len() >= 6) else { return unsupported(format!("{} without pcmC", String::from_utf8_lossy(fourcc))) };
            let (le, bits) = (c[4] & 1 == 1, c[5] as u32);
            return Some(pcm_name(fourcc == b"fpcm", !le, true, bits).unwrap_or_else(|| format!("pcm({} of {bits} bits)", String::from_utf8_lossy(fourcc))));
        }
        _ => return None,
    };
    // `enda` 1 turns a big-endian code little endian (libavformat's set_last_stream_little_endian).
    let be = be && !(little == Some(true) && bits > 8);
    Some(pcm_name(float, be, signed, bits).unwrap_or_else(|| {
        format!(
            "pcm({} of {bits} bits)",
            if float {
                "float"
            } else if signed {
                "signed"
            } else {
                "unsigned"
            }
        )
    }))
}

/// `pcm_<s|u|f><bits><le|be>`, for the layouts the decoder reads.
fn pcm_name(float: bool, be: bool, signed: bool, bits: u32) -> Option<String> {
    let order = if be { "be" } else { "le" };
    Some(match (float, signed, bits) {
        (true, _, 32 | 64) => format!("pcm_f{bits}{order}"),
        (false, true, 8) => "pcm_s8".into(),
        (false, false, 8) => "pcm_u8".into(),
        (false, true, 16 | 24 | 32) => format!("pcm_s{bits}{order}"),
        _ => return None,
    })
}

/// `(object type, DecoderSpecificInfo)` from an `esds` body.
fn parse_esds(b: &[u8]) -> Option<(u8, Vec<u8>)> {
    fn desc(b: &[u8], p: &mut usize) -> Option<(u8, usize)> {
        let tag = *b.get(*p)?;
        *p += 1;
        let mut len = 0usize;
        for _ in 0..4 {
            let c = *b.get(*p)?;
            *p += 1;
            len = (len << 7) | (c & 0x7F) as usize;
            if c & 0x80 == 0 {
                break;
            }
        }
        Some((tag, len))
    }
    let mut p = 4; // version + flags
    let (tag, _) = desc(b, &mut p)?;
    if tag != 3 {
        return None;
    }
    p += 2;
    let flags = *b.get(p)?;
    p += 1;
    if flags & 0x80 != 0 {
        p += 2;
    }
    if flags & 0x40 != 0 {
        p += 1 + *b.get(p)? as usize;
    }
    if flags & 0x20 != 0 {
        p += 2;
    }
    let (tag, _) = desc(b, &mut p)?;
    if tag != 4 {
        return None;
    }
    let oti = *b.get(p)?;
    p += 13;
    let mut dsi = vec![];
    if let Some((5, len)) = desc(b, &mut p) {
        dsi = b.get(p..p + len)?.to_vec();
    }
    Some((oti, dsi))
}

/// Where the sample sizes come from: a fixed size, or a table read on the fly (the table is
/// never expanded before the sample count has been checked against the file's budget).
enum Sizes<'a> {
    Fixed(u32),
    /// `stsz` entries, 4 bytes each.
    Table(&'a [u8]),
    /// `stz2` entries of 4, 8 or 16 bits.
    Compact(u8, &'a [u8]),
}

impl Sizes<'_> {
    fn get(&self, i: usize) -> u32 {
        match *self {
            Sizes::Fixed(z) => z,
            Sizes::Table(b) => u32::from_be_bytes(b[4 * i..4 * i + 4].try_into().unwrap()),
            Sizes::Compact(4, b) => (if i % 2 == 0 { b[i / 2] >> 4 } else { b[i / 2] & 15 }) as u32,
            Sizes::Compact(8, b) => b[i] as u32,
            Sizes::Compact(_, b) => u16::from_be_bytes([b[2 * i], b[2 * i + 1]]) as u32,
        }
    }
}

/// Decode durations (`stts`) handed out in order. Samples past the end of the table take the
/// last duration (1 when the table is empty), as before.
struct Durations<'a> {
    r: Option<Reader<'a>>,
    /// Table entries not read yet.
    entries: usize,
    /// Samples left in the current entry.
    left: u64,
    delta: u32,
}

impl Durations<'_> {
    /// The sum of the next `k` durations.
    fn take(&mut self, mut k: u64) -> Result<u64> {
        let mut sum = 0u64;
        while k > 0 {
            if self.left == 0 {
                match self.r.as_mut().filter(|_| self.entries > 0) {
                    Some(r) => {
                        self.entries -= 1;
                        let (count, delta) = (r.u32()? as u64, r.u32()?);
                        if count > 0 {
                            (self.left, self.delta) = (count, delta);
                        }
                        continue;
                    }
                    None => {
                        self.r = None;
                        self.left = u64::MAX;
                    }
                }
            }
            let t = k.min(self.left);
            sum = sum.saturating_add(t.saturating_mul(self.delta as u64));
            self.left -= t;
            k -= t;
        }
        Ok(sum)
    }
}

/// Most bytes of PCM grouped into one sample (see [`sample_table`]).
const PCM_GROUP_BYTES: u64 = 64 << 10;

/// The samples of one track. Every count comes from the file: each is checked against the
/// bytes its table holds (or, for a fixed sample size, against the file size), and the number
/// of samples kept against `budget` (what is left of [`MAX_SAMPLES`] for the whole file),
/// before memory is reserved: a compact table cannot expand into gigabytes.
///
/// `pcm`: the track is uncompressed audio. A PCM track usually lists every audio frame as a
/// sample (48,000 a second, each of a fixed size); its frames are then grouped, chunk by chunk,
/// into samples of up to [`PCM_GROUP_BYTES`], which decode the same.
fn sample_table(stbl: &[u8], file_size: u64, budget: &mut u64, pcm: bool) -> Result<Vec<Sample>> {
    let full = |t: &[u8; 4]| child(stbl, t).map(Reader::new);
    // Sizes.
    let (sizes, n) = if let Some(mut r) = full(b"stsz") {
        r.skip(4)?;
        let fixed = r.u32()?;
        if fixed != 0 {
            let n = r.u32()? as u64;
            if n > file_size / fixed as u64 {
                bail!("`stsz` says {n} samples of {fixed} bytes: more than the file holds ({file_size} bytes)");
            }
            (Sizes::Fixed(fixed), n)
        } else {
            let n = r.count(4, "stsz")?;
            (Sizes::Table(r.rest()), n as u64)
        }
    } else if let Some(mut r) = full(b"stz2") {
        r.skip(4 + 3)?;
        let bits = r.u8()?;
        let n = r.u32()? as u64;
        let have = match bits {
            4 => r.left() as u64 * 2,
            8 => r.left() as u64,
            16 => r.left() as u64 / 2,
            _ => bail!("`stz2` has {bits}-bit sizes (4, 8 or 16 are valid)"),
        };
        if n > have {
            bail!("`stz2` says {n} samples but holds {have}");
        }
        (Sizes::Compact(bits, r.rest()), n)
    } else {
        (Sizes::Fixed(0), 0)
    };
    if n == 0 {
        return Ok(vec![]);
    }
    // Chunk offsets.
    let mut chunks: Vec<u64> = vec![];
    if let Some(mut r) = full(b"stco") {
        r.skip(4)?;
        let k = r.count(4, "stco")?;
        chunks.reserve(k);
        for _ in 0..k {
            chunks.push(r.u32()? as u64);
        }
    } else if let Some(mut r) = full(b"co64") {
        r.skip(4)?;
        let k = r.count(8, "co64")?;
        chunks.reserve(k);
        for _ in 0..k {
            chunks.push(r.u64()?);
        }
    }
    // Sample to chunk: runs of chunks from `first` (1-based, strictly increasing) with `per`
    // samples each (at least one). Anything else could revisit chunks without placing a
    // sample, and the walk below would spin.
    let mut stsc: Vec<(u32, u32, u32)> = vec![];
    if let Some(mut r) = full(b"stsc") {
        r.skip(4)?;
        let k = r.count(12, "stsc")?;
        stsc.reserve(k);
        for i in 0..k {
            let (first, per, sdi) = (r.u32()?, r.u32()?, r.u32()?);
            if first == 0 || per == 0 || stsc.last().is_some_and(|l| first <= l.0) {
                bail!("`stsc` entry {} is invalid (first chunk {first}, {per} samples a chunk): the file is damaged", i + 1);
            }
            stsc.push((first, per, sdi));
        }
    }
    // Grouped PCM frames: fixed-size frames, all of them sync samples at their decode times.
    let group = match sizes {
        Sizes::Fixed(z) if pcm && z <= 512 && full(b"ctts").is_none() && full(b"stss").is_none() => (PCM_GROUP_BYTES / z as u64).max(1),
        _ => 1,
    };
    // How many samples are kept, counted before anything is allocated. The walk visits each
    // chunk at most once.
    let runs = |f: &mut dyn FnMut(usize, u64, u32) -> bool| {
        let mut placed = 0u64;
        for (k, &(first, per, sdi)) in stsc.iter().enumerate() {
            let last = stsc.get(k + 1).map(|x| x.0 as usize - 1).unwrap_or(chunks.len()).min(chunks.len());
            for c in (first as usize - 1)..last {
                if placed >= n {
                    return;
                }
                let here = (per as u64).min(n - placed);
                if !f(c, here, sdi) {
                    return;
                }
                placed += here;
            }
        }
    };
    let mut kept = 0u64;
    let mut placed = 0u64;
    runs(&mut |_, here, _| {
        kept += here.div_ceil(group);
        placed += here;
        kept <= *budget
    });
    if kept > *budget {
        bail!("the file lists more than {MAX_SAMPLES} samples in all: the index is damaged or the file is too long to read");
    }
    if placed < n {
        bail!("sample table: {} chunks hold {placed} of {n} samples", chunks.len());
    }
    *budget -= kept;
    let mut out: Vec<Sample> = Vec::with_capacity(kept as usize);
    let mut durs = Durations { r: None, entries: 0, left: 0, delta: 1 };
    if let Some(mut r) = full(b"stts") {
        r.skip(4)?;
        durs.entries = r.count(8, "stts")?;
        durs.r = Some(r);
    }
    let mut s = 0usize;
    let mut err: Option<anyhow::Error> = None;
    runs(&mut |c, here, sdi| {
        let mut off = chunks[c];
        let mut left = here;
        while left > 0 {
            let g = left.min(group);
            let size = if group > 1 {
                g * sizes.get(s) as u64
            } else {
                let z = sizes.get(s) as u64;
                // No sample is larger than the file (even a truncated one): such a size is
                // damage, and reading it would allocate that much.
                if z > file_size {
                    err = Some(anyhow!("sample {} is {z} bytes, more than the whole file ({file_size} bytes): the index is damaged", s + 1));
                    return false;
                }
                z
            };
            let duration = match durs.take(g) {
                Ok(d) => d.min(u32::MAX as u64) as u32,
                Err(e) => {
                    err = Some(e);
                    return false;
                }
            };
            out.push(Sample { offset: off, size: size as u32, dts: 0, cts: 0, duration, sync: true, sdi, hidden: false });
            off = off.saturating_add(size);
            s += g as usize;
            left -= g;
        }
        true
    });
    if let Some(e) = err {
        return Err(e);
    }
    if group == 1 {
        // Composition offsets, kept in `cts` until the decode times are known.
        if let Some(mut r) = full(b"ctts") {
            let v = r.u8()?;
            r.skip(3)?;
            let mut i = 0usize;
            let k = r.count(8, "ctts")?;
            for _ in 0..k {
                let (count, off) = (r.u32()?, r.u32()?);
                let off = if v == 0 && off <= i32::MAX as u32 { off as i64 } else { off as i32 as i64 };
                let take = (count as usize).min(out.len() - i);
                out[i..i + take].iter_mut().for_each(|x| x.cts = off);
                i += take;
                if i >= out.len() {
                    break;
                }
            }
        }
        // Sync samples: no stss means every sample is a sync sample.
        if let Some(mut r) = full(b"stss") {
            out.iter_mut().for_each(|x| x.sync = false);
            r.skip(4)?;
            let k = r.count(4, "stss")?;
            for _ in 0..k {
                let k = r.u32()? as usize;
                if k >= 1 && k <= out.len() {
                    out[k - 1].sync = true;
                }
            }
        }
    }
    let mut dts = 0i64;
    for x in out.iter_mut() {
        x.dts = dts;
        x.cts = dts.saturating_add(x.cts);
        dts = dts.saturating_add(x.duration as i64);
    }
    Ok(out)
}

/// Presentation timeline of a track after its edit list: for every sample in decode order,
/// its presentation time in seconds, or `None` when the edit list hides it.
/// The media edits of a track's edit list: (media start, media end, presentation start), media
/// timescale / seconds, in list order.
fn edit_ranges(track: &Track, movie_timescale: u32) -> Vec<(i64, i64, f64)> {
    let ts = track.timescale.max(1) as f64;
    if track.edits.is_empty() {
        return Vec::new();
    }
    segments(track, movie_timescale)
        .into_iter()
        .filter_map(|sg| {
            let start = sg.media?;
            Some((start, start.saturating_add((sg.dur * ts).round() as i64), sg.start))
        })
        .collect()
}

/// Edit lists are played as written only when they show media at its normal rate, each
/// stretch of media once. Anything else (a dwell or a slowed edit, a stretch of media played
/// twice) is refused rather than shown wrongly: the timeline would have frames in the wrong
/// places, and repeated audio could be made to last for days.
fn check_edits(t: &Track, movie_timescale: u32) -> Result<()> {
    if let Some((i, e)) = t.edits.iter().enumerate().find(|(_, e)| e.media_time >= 0 && e.rate != 1.0) {
        bail!("edit {} plays its media at rate {}; only edits at rate 1 are supported", i + 1, e.rate);
    }
    let mut ranges = edit_ranges(t, movie_timescale);
    ranges.sort_by_key(|r| r.0);
    // Edits that join end to start can overlap by a rounding step: up to a millisecond.
    let slack = (t.timescale / 1000).max(1) as i64;
    let mut max_end = i64::MIN;
    for &(a, b, _) in &ranges {
        if max_end != i64::MIN && a < max_end.saturating_sub(slack) {
            let ts = t.timescale.max(1) as f64;
            bail!(
                "two edits play the same media (from {:.3} s, to {:.3} s): an edit list that repeats media is not supported",
                a as f64 / ts,
                max_end.min(b) as f64 / ts
            );
        }
        max_end = max_end.max(b);
    }
    Ok(())
}

pub fn presentation(track: &Track, movie_timescale: u32) -> Vec<Option<f64>> {
    let ts = track.timescale.max(1) as f64;
    if track.edits.is_empty() {
        // No edit list: times are composition times as they are.
        return track.samples.iter().map(|s| (!s.hidden).then(|| s.cts as f64 / ts)).collect();
    }
    let ranges = edit_ranges(track, movie_timescale);
    if ranges.is_empty() {
        // Only empty edits: the track shows nothing.
        return vec![None; track.samples.len()];
    }
    // Each sample takes the first edit (in list order) whose media range holds it. One sweep
    // over the samples in composition order with the ranges open at that time keeps this
    // O((samples + edits) log edits), whatever the edit list looks like.
    let mut events: Vec<(i64, bool, usize)> = Vec::with_capacity(ranges.len() * 2);
    for (i, &(a, b, _)) in ranges.iter().enumerate() {
        events.push((a, false, i));
        events.push((b, true, i));
    }
    // Opening before closing at the same time: an empty range opens and closes.
    events.sort_unstable();
    let mut by_cts: Vec<usize> = (0..track.samples.len()).filter(|&i| !track.samples[i].hidden).collect();
    by_cts.sort_by_key(|&i| track.samples[i].cts);
    let mut open = std::collections::BTreeSet::new();
    let mut e = 0;
    let mut out = vec![None; track.samples.len()];
    for i in by_cts {
        let c = track.samples[i].cts;
        while e < events.len() && events[e].0 <= c {
            let (_, close, k) = events[e];
            if close {
                open.remove(&k);
            } else {
                open.insert(k);
            }
            e += 1;
        }
        if let Some(&k) = open.first() {
            let (a, _, p) = ranges[k];
            out[i] = Some(p + c.saturating_sub(a) as f64 / ts);
        }
    }
    out
}

/// One stretch of a track's presentation timeline: `dur` seconds from `start` that show the
/// media from `media` (track timescale) on, or nothing (`None`: an empty edit, a delay).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub dur: f64,
    pub media: Option<i64>,
}

/// The presentation timeline of a track as contiguous segments from time 0: its edit list, or
/// for a track without one, its composition times as they are (a delay when the first sample
/// is not at 0). The last media segment never runs past the media.
pub fn segments(t: &Track, movie_timescale: u32) -> Vec<Segment> {
    let ts = t.timescale.max(1) as f64;
    let mts = movie_timescale.max(1) as f64;
    let media_end = t.media_end();
    let mut out = vec![];
    if t.edits.is_empty() {
        let first = t.samples.iter().map(|s| s.cts).min().unwrap_or(0).max(0);
        if first > 0 {
            out.push(Segment { start: 0.0, dur: first as f64 / ts, media: None });
        }
        out.push(Segment { start: first as f64 / ts, dur: media_end.saturating_sub(first).max(0) as f64 / ts, media: Some(first) });
        return out;
    }
    // Keep edit origins on the integer movie clock. Adding seconds can
    // put a picture on the wrong side of an inclusive sampling boundary.
    let mut movie_ticks = 0u128;
    let mut open_ticks = 0u128;
    for e in &t.edits {
        let at = movie_ticks as f64 / mts + open_ticks as f64 / ts;
        let media = (e.media_time >= 0).then_some(e.media_time);
        // A zero duration means "to the end of the media" (fragmented files).
        let dur = match media {
            Some(m) if e.duration == 0 => {
                let span = media_end.saturating_sub(m).max(0);
                open_ticks += span as u128;
                span as f64 / ts
            }
            _ => e.duration as f64 / mts,
        };
        out.push(Segment { start: at, dur, media });
        movie_ticks += e.duration as u128;
    }
    out
}

/// Where a track's media starts on its presentation timeline (after its leading delay).
pub fn media_start(t: &Track, movie_timescale: u32) -> Option<f64> {
    segments(t, movie_timescale).iter().find(|s| s.media.is_some()).map(|s| s.start)
}

/// The product's time 0 on a file's presentation timeline: its first displayed video frame;
/// for a file without video, where its audio starts. Every time Retina reports or writes
/// (frames, audio analysis, edited files) counts from here.
pub fn origin(m: &Mp4) -> f64 {
    if let Some(v) = m.video() {
        let first = presentation(v, m.movie_timescale).into_iter().flatten().fold(f64::INFINITY, f64::min);
        if first.is_finite() {
            return first;
        }
    }
    m.audio().and_then(|a| media_start(a, m.movie_timescale)).unwrap_or(0.0)
}

#[cfg(test)]
mod ratio_tests {
    use super::bounded_ratio;

    #[test]
    fn bounded_ratio_keeps_the_shape() {
        assert_eq!(bounded_ratio(64, 45, 65_535), (64, 45));
        assert_eq!(bounded_ratio(128, 90, 65_535), (64, 45));
        // Within 2^-15: the simplest fraction there.
        assert_eq!(bounded_ratio(80_000, 40_001, 65_535), (2, 1));
        assert_eq!(bounded_ratio(40_001, 80_000, 65_535), (1, 2));
        assert_eq!(bounded_ratio(65_536, 65_535, 65_535), (1, 1));
        for (n, d) in [
            (80_000u32, 40_001u32),
            (65_536, 65_535),
            (1_000_000, 3),
            (3, 1_000_000),
            (40_001, 80_000),
            (u32::MAX, 1),
            (1, u32::MAX),
            (100_000, 70_711),
            (123_457, 98_765),
        ] {
            let (a, b) = bounded_ratio(n, d, 65_535);
            assert!((1..=65_535).contains(&a) && (1..=65_535).contains(&b), "{n}:{d} -> {a}:{b}");
            let x = n as f64 / d as f64;
            let err = (a as f64 / b as f64 - x).abs();
            if err > x / 32_768. {
                // Nothing in range is that close: no fraction with terms in range is closer
                // (checked against every denominator).
                for q in 1..=65_535u64 {
                    let p = ((x * q as f64).round() as u64).clamp(1, 65_535);
                    assert!((p as f64 / q as f64 - x).abs() >= err - 1e-15, "{n}:{d}: {p}/{q} beats {a}/{b}");
                }
            } else {
                // Close enough, and no fraction with a smaller denominator is.
                for q in 1..b as u64 {
                    let p = ((x * q as f64).round() as u64).max(1);
                    assert!((p as f64 / q as f64 - x).abs() > x / 32_768., "{n}:{d}: {p}/{q} is simpler than {a}/{b}");
                }
            }
        }
    }
}
