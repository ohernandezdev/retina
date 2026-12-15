//! MP4 writer: progressive ("fast start") files with the index in front of the media data.
//! Sample bytes come from memory or straight from an input file, so a remux never holds a
//! whole video in memory.

use super::mp4::{Kind, Mp4, MAX_SAMPLE_BYTES};
use anyhow::{bail, Context, Result};
use std::io::{BufWriter, Write};
use std::path::Path;

pub enum Src {
    Mem(Vec<u8>),
    /// (input index, byte offset) in one of the inputs passed to [`write`].
    File(usize, u64),
}

pub struct OutSample {
    pub src: Src,
    pub size: u32,
    pub duration: u32,
    /// Composition offset (presentation minus decode time), media timescale.
    pub cto: i64,
    pub sync: bool,
}

pub struct OutTrack {
    pub kind: Kind,
    pub timescale: u32,
    /// The whole sample entry box (`avc1`, `mp4a`, `Opus`, ...).
    pub entry: Vec<u8>,
    pub samples: Vec<OutSample>,
    /// Edit list as (duration in [`MOVIE_TIMESCALE`] ticks, media time); empty: none.
    pub edits: Vec<(u64, i64)>,
    /// Presentation size for `tkhd`: the picture as displayed (sample aspect ratio applied)
    /// before the rotation of the track matrix, which readers apply to it.
    pub width: u32,
    pub height: u32,
    pub rotation: i32,
    /// Flipped left to right before the rotation (see [`super::mp4::Track::mirror`]).
    pub mirror: bool,
    pub language: [u8; 3],
}

impl OutTrack {
    pub fn media_duration(&self) -> u64 {
        self.samples.iter().map(|s| s.duration as u64).sum()
    }

    /// The track with its sample sizes and times but not their bytes.
    fn without_data(&self) -> OutTrack {
        let samples = self.samples.iter().map(|s| OutSample { src: Src::File(0, 0), size: s.size, duration: s.duration, cto: s.cto, sync: s.sync }).collect();
        OutTrack { entry: self.entry.clone(), edits: self.edits.clone(), samples, ..*self }
    }
}

/// Ticks per second of the movie timeline, the unit of every edit-list duration Retina writes.
/// 720,000 is a whole number of ticks for a 48 kHz sample (15), a millisecond (720), a 90 kHz
/// tick (8) and a frame at 24, 25, 30, 50, 60 fps and their NTSC forms (1001/24000 s is 30,030
/// ticks), so cuts and joins of ordinary material lose nothing; anything else is off by under
/// a tick (1.4 µs). A millisecond timescale could not hold a frame shorter than a millisecond
/// and dropped up to 47 samples of 48 kHz sound at every cut.
pub const MOVIE_TIMESCALE: u32 = 720_000;

/// Seconds as whole movie ticks, rounded down (a hair is allowed for floating point, so a time
/// that is a whole number of ticks stays that number).
pub fn ticks(s: f64) -> u64 {
    (s * MOVIE_TIMESCALE as f64 + 1e-3).floor().max(0.0) as u64
}

/// Movie ticks as seconds.
pub fn secs(ticks: u64) -> f64 {
    ticks as f64 / MOVIE_TIMESCALE as f64
}

fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(body.len() + 8);
    v.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    v.extend_from_slice(typ);
    v.extend_from_slice(body);
    v
}

fn full(typ: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = vec![version, (flags >> 16) as u8, (flags >> 8) as u8, flags as u8];
    b.extend_from_slice(body);
    bx(typ, &b)
}

struct W(Vec<u8>);
impl W {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }
}

fn matrix(rotation: i32, mirror: bool) -> [i32; 9] {
    let one = 0x10000;
    let (a, b, c, d) = match rotation {
        90 => (0, one, -one, 0),
        180 => (-one, 0, 0, -one),
        270 => (0, -one, one, 0),
        _ => (one, 0, 0, one),
    };
    // A mirror is a left-right flip before the rotation: F R, F = diag(-1, 1).
    let (a, b) = if mirror { (-a, -b) } else { (a, b) };
    [a, b, 0, c, d, 0, 0, 0, 0x4000_0000]
}

/// Movie-timescale duration of a track, after its edit list.
fn track_duration(t: &OutTrack) -> u64 {
    if t.edits.is_empty() {
        (t.media_duration() as f64 * MOVIE_TIMESCALE as f64 / t.timescale.max(1) as f64).round() as u64
    } else {
        t.edits.iter().map(|e| e.0).sum()
    }
}

fn moov(tracks: &[OutTrack], offsets: &[Vec<u64>], co64: bool, meta: &[u8], c: &Container) -> Vec<u8> {
    let movie_dur = tracks.iter().map(track_duration).max().unwrap_or(0);
    let made = c.meta.iter().flatten().rev().find(|t| t.0.eq_ignore_ascii_case("creation_time")).and_then(|t| super::tags::parse_date(&t.1));
    let made = made.map_or(0, |t| t.saturating_add(super::tags::MAC_EPOCH as i64).max(0) as u64);
    let mut mvhd = W(vec![]);
    mvhd.u64(made).u64(made).u32(MOVIE_TIMESCALE).u64(movie_dur).u32(0x0001_0000).u16(0x0100).u16(0).u64(0);
    for m in matrix(0, false) {
        mvhd.u32(m as u32);
    }
    mvhd.bytes(&[0; 24]).u32(tracks.len() as u32 + 1);
    let mut body = full(b"mvhd", 1, 0, &mvhd.0);
    for (i, t) in tracks.iter().enumerate() {
        body.extend(trak(t, i as u32 + 1, &offsets[i], co64, if t.kind == Kind::Video { &c.video } else { &c.audio }));
    }
    body.extend_from_slice(meta);
    bx(b"moov", &body)
}

/// The factor a track's media clock is written at. libavformat (`mov_build_index`) reads an
/// audio track whose sample table is one run of samples lasting one tick each as old-style
/// uncompressed audio, with no bytes per sample (a one-sample FLAC track came out as an empty
/// packet): such a track is written on a clock twice as fine, its one sample lasting two
/// ticks. Every other track is written as it is.
fn clock_factor(t: &OutTrack) -> u32 {
    if t.kind == Kind::Audio && !t.samples.is_empty() && t.samples.iter().all(|s| s.duration == 1) && t.timescale <= u32::MAX / 2 {
        2
    } else {
        1
    }
}

fn trak(t: &OutTrack, id: u32, offsets: &[u64], co64: bool, g: &TrackTags) -> Vec<u8> {
    let dur = track_duration(t);
    let k = clock_factor(t);
    let mut tkhd = W(vec![]);
    tkhd.u64(0).u64(0).u32(id).u32(0).u64(dur).u64(0).u16(0).u16(if t.kind == Kind::Audio { 1 } else { 0 });
    tkhd.u16(if t.kind == Kind::Audio { 0x0100 } else { 0 }).u16(0);
    for m in matrix(t.rotation, t.mirror) {
        tkhd.u32(m as u32);
    }
    // Before the matrix (ISO/IEC 14496-12 8.3.2): a reader rotates this size itself.
    let (dw, dh) = if t.kind == Kind::Video { (t.width, t.height) } else { (0, 0) };
    tkhd.u32(dw << 16).u32(dh << 16);
    let mut body = full(b"tkhd", 1, 3, &tkhd.0);
    if !t.edits.is_empty() {
        let mut e = W(vec![]);
        e.u32(t.edits.len() as u32);
        for &(d, m) in &t.edits {
            e.u64(d).u64(if m >= 0 { (m * k as i64) as u64 } else { m as u64 }).u32(0x0001_0000);
        }
        body.extend(bx(b"edts", &full(b"elst", 1, 0, &e.0)));
    }
    // mdia
    let mut mdhd = W(vec![]);
    let l = t.language;
    let lang =
        if l.iter().all(|c| c.is_ascii_lowercase()) { ((l[0] - 0x60) as u16) << 10 | ((l[1] - 0x60) as u16) << 5 | (l[2] - 0x60) as u16 } else { 0x55C4 };
    mdhd.u64(0).u64(0).u32(t.timescale * k).u64(t.media_duration() * k as u64).u16(lang).u16(0);
    let mut mdia = full(b"mdhd", 1, 0, &mdhd.0);
    let (handler, name) = if t.kind == Kind::Video { (b"vide", "VideoHandler") } else { (b"soun", "SoundHandler") };
    let mut hdlr = W(vec![]);
    hdlr.u32(0).bytes(handler).bytes(&[0; 12]).bytes(g.handler.as_deref().unwrap_or(name).as_bytes()).bytes(&[0]);
    mdia.extend(full(b"hdlr", 0, 0, &hdlr.0));
    let mut minf = if t.kind == Kind::Video { full(b"vmhd", 0, 1, &[0; 8]) } else { full(b"smhd", 0, 0, &[0; 4]) };
    minf.extend(bx(b"dinf", &full(b"dref", 0, 0, &[&1u32.to_be_bytes()[..], &full(b"url ", 0, 1, &[])].concat())));
    minf.extend(stbl(t, offsets, co64));
    mdia.extend(bx(b"minf", &minf));
    body.extend(bx(b"mdia", &mdia));
    if let Some(n) = &g.title {
        // A track's title, where FFmpeg writes it.
        body.extend(bx(b"udta", &bx(b"name", n.as_bytes())));
    }
    bx(b"trak", &body)
}

fn stbl(t: &OutTrack, offsets: &[u64], co64: bool) -> Vec<u8> {
    let k = clock_factor(t);
    let mut stsd = W(vec![]);
    stsd.u32(1).bytes(&t.entry);
    let mut b = full(b"stsd", 0, 0, &stsd.0);
    // stts, run-length coded.
    let mut runs: Vec<(u32, u32)> = vec![];
    for s in &t.samples {
        match runs.last_mut() {
            Some(r) if r.1 == s.duration * k => r.0 += 1,
            _ => runs.push((1, s.duration * k)),
        }
    }
    let mut w = W(vec![]);
    w.u32(runs.len() as u32);
    for r in &runs {
        w.u32(r.0).u32(r.1);
    }
    b.extend(full(b"stts", 0, 0, &w.0));
    if t.samples.iter().any(|s| s.cto != 0) {
        let mut runs: Vec<(u32, i64)> = vec![];
        for s in &t.samples {
            match runs.last_mut() {
                Some(r) if r.1 == s.cto * k as i64 => r.0 += 1,
                _ => runs.push((1, s.cto * k as i64)),
            }
        }
        let neg = runs.iter().any(|r| r.1 < 0);
        let mut w = W(vec![]);
        w.u32(runs.len() as u32);
        for r in &runs {
            w.u32(r.0).u32(r.1 as i32 as u32);
        }
        b.extend(full(b"ctts", if neg { 1 } else { 0 }, 0, &w.0));
    }
    if t.kind == Kind::Video && t.samples.iter().any(|s| !s.sync) {
        let keys: Vec<u32> = t.samples.iter().enumerate().filter(|(_, s)| s.sync).map(|(i, _)| i as u32 + 1).collect();
        let mut w = W(vec![]);
        w.u32(keys.len() as u32);
        for k in keys {
            w.u32(k);
        }
        b.extend(full(b"stss", 0, 0, &w.0));
    }
    let mut w = W(vec![]);
    w.u32(0).u32(t.samples.len() as u32);
    for s in &t.samples {
        w.u32(s.size);
    }
    b.extend(full(b"stsz", 0, 0, &w.0));
    // One sample per chunk: offsets are per sample.
    let mut w = W(vec![]);
    w.u32(1).u32(1).u32(1).u32(1);
    b.extend(full(b"stsc", 0, 0, &w.0));
    let mut w = W(vec![]);
    w.u32(offsets.len() as u32);
    for &o in offsets {
        if co64 {
            w.u64(o);
        } else {
            w.u32(o as u32);
        }
    }
    b.extend(full(if co64 { b"co64" } else { b"stco" }, 0, 0, &w.0));
    bx(b"stbl", &b)
}

/// Write `tracks` to `path`, through a new temporary file renamed into place (see
/// [`super::TempFile`]: an input is never truncated, and a failed write leaves nothing).
/// `tracks` are changed as [`with_container`] says. The new file is read back before the rename: one Retina cannot open never replaces what
/// was at `path`. Samples are interleaved by decode time.
pub fn write(path: &Path, tracks: &[OutTrack], inputs: &[&Mp4]) -> Result<u64> {
    write_with_meta(path, tracks, inputs, &[], false)
}

/// The `udta` box for global metadata (`-metadata key=value`), as FFmpeg's mov muxer writes
/// it: iTunes-style `ilst` atoms for the keys it knows (title, artist, comment, ...), or with
/// `mdta` (`-movflags +use_metadata_tags`) every key by name.
pub fn udta(meta: &[(String, String)], mdta: bool) -> Vec<u8> {
    if meta.is_empty() {
        return vec![];
    }
    let data = |v: &str| bx(b"data", &[&1u32.to_be_bytes()[..], &0u32.to_be_bytes(), v.as_bytes()].concat());
    let mut ilst = vec![];
    let mut keys = vec![];
    let mut n = 0u32;
    for (k, v) in meta {
        if mdta {
            n += 1;
            keys.extend(bx(b"mdta", k.as_bytes()));
            ilst.extend(bx(&n.to_be_bytes(), &data(v)));
            continue;
        }
        // The atoms that hold numbers (FFmpeg writes 0 for what is not one).
        let int = |v: &str| v.trim().parse::<i64>().unwrap_or(0);
        let item = |ty: u32, v: &[u8]| bx(b"data", &[&ty.to_be_bytes()[..], &[0; 4], v].concat());
        let numbers = match k.to_ascii_lowercase().as_str() {
            n @ ("track" | "disc") => {
                let (a, b) = v.split_once('/').unwrap_or((v, "0"));
                let (a, b) = (int(a) as u16, int(b) as u16);
                if a == 0 {
                    continue;
                }
                let body = [&[0, 0][..], &a.to_be_bytes(), &b.to_be_bytes(), &[0, 0][if n == "track" { 0 } else { 2 }..]].concat();
                Some((if n == "track" { b"trkn" } else { b"disk" }, item(0, &body)))
            }
            "compilation" => Some((b"cpil", item(21, &[int(v) as u8]))),
            "gapless_playback" => Some((b"pgap", item(21, &[int(v) as u8]))),
            "hd_video" => Some((b"hdvd", item(21, &[int(v) as u8]))),
            "media_type" => Some((b"stik", item(21, &[int(v) as u8]))),
            "season_number" => Some((b"tvsn", item(21, &(int(v) as u32).to_be_bytes()))),
            "episode_sort" => Some((b"tves", item(21, &(int(v) as u32).to_be_bytes()))),
            _ => None,
        };
        if let Some((name, body)) = numbers {
            ilst.extend(bx(name, &body));
            continue;
        }
        let tag: &[u8; 4] = match k.to_ascii_lowercase().as_str() {
            "title" => b"\xa9nam",
            "artist" | "author" => b"\xa9ART",
            "album_artist" => b"aART",
            "album" => b"\xa9alb",
            "comment" => b"\xa9cmt",
            "date" => b"\xa9day",
            "genre" => b"\xa9gen",
            "composer" => b"\xa9wrt",
            "copyright" => b"cprt",
            "description" => b"desc",
            "synopsis" => b"ldes",
            "encoder" | "encoding_tool" => b"\xa9too",
            "grouping" => b"\xa9grp",
            "lyrics" => b"\xa9lyr",
            "show" => b"tvsh",
            "keywords" => b"keyw",
            "network" => b"tvnn",
            "episode_id" => b"tven",
            _ => continue,
        };
        ilst.extend(bx(tag, &data(v)));
    }
    if ilst.is_empty() {
        return vec![];
    }
    let mut hdlr = vec![0u8; 4];
    hdlr.extend_from_slice(if mdta { b"mdta" } else { b"mdir" });
    hdlr.extend_from_slice(if mdta { &[0u8; 12] } else { b"appl\0\0\0\0\0\0\0\0" });
    hdlr.push(0);
    let mut body = full(b"hdlr", 0, 0, &hdlr);
    if mdta {
        body.extend(full(b"keys", 0, 0, &[&n.to_be_bytes()[..], &keys].concat()));
    }
    body.extend(bx(b"ilst", &ilst));
    let meta_box = full(b"meta", 0, 0, &body);
    if mdta {
        // FFmpeg puts an mdta meta box straight in moov.
        meta_box
    } else {
        bx(b"udta", &meta_box)
    }
}

/// What an FFmpeg command line says about the container, for every MP4 written while it is set
/// ([`with_container`]): the encoders, the stream copies and the cuts all end in
/// [`write_with_meta`], and each would have to pass it on.
#[derive(Clone, Debug, Default)]
pub struct Container {
    /// `-brand`: the major brand, also the first compatible one.
    pub brand: Option<[u8; 4]>,
    /// `-video_track_timescale`.
    pub video_timescale: Option<u32>,
    /// Global tags that replace the caller's.
    pub meta: Option<Vec<(String, String)>>,
    /// Per track, in file order: what `-metadata:s`, `-tag` and `-aspect` change.
    pub video: TrackTags,
    pub audio: TrackTags,
    /// The sound is the file's first track (`-map 0:a -map 0:v`). Matroska reads this too.
    pub audio_first: bool,
}

/// [`Container::audio_first`] of the file being written.
pub fn audio_first() -> bool {
    CONTAINER.with(|c| c.borrow().audio_first)
}

#[derive(Clone, Debug, Default)]
pub struct TrackTags {
    pub language: Option<[u8; 3]>,
    pub handler: Option<String>,
    pub title: Option<String>,
    /// The sample entry's name (`hvc1`, `avc3`).
    pub fourcc: Option<[u8; 4]>,
    /// The display aspect ratio of a copied picture.
    pub aspect: Option<(u32, u32)>,
}

thread_local! {
    static CONTAINER: std::cell::RefCell<Container> = std::cell::RefCell::default();
}

/// Run `f` with `c` applied to every MP4 it writes (on this thread).
pub fn with_container<T>(c: Container, f: impl FnOnce() -> T) -> T {
    struct Restore(Container);
    impl Drop for Restore {
        fn drop(&mut self) {
            CONTAINER.with(|k| *k.borrow_mut() = std::mem::take(&mut self.0));
        }
    }
    let _restore = Restore(CONTAINER.with(|k| k.replace(c)));
    f()
}

/// The codec names of a sample entry that mean the same stream: what `-tag:v` may choose.
fn same_codec(a: &[u8], b: &[u8]) -> bool {
    [&[b"avc1", b"avc3"], &[b"hvc1", b"hev1"]].iter().any(|s| s.iter().any(|n| &n[..] == a) && s.iter().any(|n| &n[..] == b))
}

/// A track with its tags changed. `None` fields stay as they are.
fn retag(t: &mut OutTrack, g: &TrackTags) -> Result<()> {
    if let Some(l) = g.language {
        t.language = l;
    }
    if let Some(cc) = g.fourcc {
        let have = t.entry.get(4..8).unwrap_or(b"????").to_vec();
        if have != cc {
            if !same_codec(&have, &cc) {
                bail!("Tag {} incompatible with output codec ({})", String::from_utf8_lossy(&cc), String::from_utf8_lossy(&have));
            }
            t.entry[4..8].copy_from_slice(&cc);
        }
    }
    if let Some((dw, dh)) = g.aspect.filter(|_| t.entry.len() >= 86) {
        // The coded size is in the visual sample entry; the pixel shape that gives the aspect
        // replaces its `pasp`.
        let (w, h) = (u16::from_be_bytes([t.entry[32], t.entry[33]]) as u64, u16::from_be_bytes([t.entry[34], t.entry[35]]) as u64);
        let (a, b) = (dw as u64 * h, dh as u64 * w);
        let k = gcd(a, b).max(1);
        let (a, b) = ((a / k).min(u32::MAX as u64) as u32, (b / k).min(u32::MAX as u64) as u32);
        let mut body = t.entry[8..86].to_vec();
        for (n, c) in super::mp4::children(&t.entry[86..]) {
            if &n != b"pasp" {
                body.extend(bx(&n, c));
            }
        }
        body.extend(bx(b"pasp", &[a.to_be_bytes(), b.to_be_bytes()].concat()));
        let name: [u8; 4] = t.entry[4..8].try_into().unwrap();
        t.entry = bx(&name, &body);
        t.width = ((h * dw as u64 + dh as u64 / 2) / (dh as u64).max(1)).max(1) as u32;
    }
    Ok(())
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// The track on a clock of `ts` ticks per second: every time is the nearest tick, so nothing
/// drifts.
fn on_clock(t: &mut OutTrack, ts: u32) {
    let (from, to) = (t.timescale.max(1) as i128, ts as i128);
    let conv = |v: i128| (2 * v * to + from).div_euclid(2 * from);
    let mut dts = 0i128;
    for s in &mut t.samples {
        let (a, b) = (conv(dts), conv(dts + s.duration as i128));
        s.cto = (conv(dts + s.cto as i128) - a) as i64;
        dts += s.duration as i128;
        s.duration = (b - a).clamp(0, u32::MAX as i128) as u32;
    }
    for e in &mut t.edits {
        if e.1 >= 0 {
            e.1 = conv(e.1 as i128) as i64;
        }
    }
    t.timescale = ts;
}

/// [`write`] with global metadata.
pub fn write_with_meta(path: &Path, tracks: &[OutTrack], inputs: &[&Mp4], meta: &[(String, String)], mdta: bool) -> Result<u64> {
    let c = CONTAINER.with(|c| c.borrow().clone());
    let mut data: Vec<&OutTrack> = tracks.iter().collect();
    if c.audio_first {
        data.sort_by_key(|t| t.kind != Kind::Audio);
    }
    // The tracks as they are described in the index: without their bytes, with their new tags.
    let mut index: Vec<OutTrack> = data.iter().map(|t| t.without_data()).collect();
    for t in index.iter_mut() {
        retag(t, if t.kind == Kind::Video { &c.video } else { &c.audio })?;
        if let Some(ts) = c.video_timescale.filter(|_| t.kind == Kind::Video) {
            on_clock(t, ts);
        }
    }
    let tracks = &index[..];
    let udta = udta(c.meta.as_deref().unwrap_or(meta), mdta);
    if tracks.is_empty() || tracks.iter().all(|t| t.samples.is_empty()) {
        bail!("nothing to write to {}", path.display());
    }
    // tkhd states the display size in 16.16 fixed point.
    if let Some(t) = tracks.iter().find(|t| t.kind == Kind::Video && (t.width > 65_535 || t.height > 65_535)) {
        bail!("a display size of {}x{} does not fit an MP4 track header (at most 65535 either way): convert it to a smaller size first", t.width, t.height);
    }
    // A sample copied from an input is read whole into memory: the same bound as a decode.
    if let Some(s) = data.iter().flat_map(|t| &t.samples).find(|s| matches!(s.src, Src::File(..)) && s.size > MAX_SAMPLE_BYTES) {
        bail!("a sample of {} bytes is larger than the {} MiB a frame can be: the input's index is damaged", s.size, MAX_SAMPLE_BYTES >> 20);
    }
    // `ctts` holds 32-bit offsets.
    if tracks.iter().flat_map(|t| &t.samples).any(|s| i32::try_from(s.cto).is_err()) {
        bail!("a composition offset does not fit in 32 bits: the input's timestamps are damaged");
    }
    // Interleaving order: (track, sample) by decode time in seconds.
    let mut order: Vec<(f64, usize, usize)> = vec![];
    for (ti, t) in tracks.iter().enumerate() {
        let mut dts = 0u64;
        for (si, s) in t.samples.iter().enumerate() {
            order.push((dts as f64 / t.timescale.max(1) as f64, ti, si));
            dts += s.duration as u64;
        }
    }
    order.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let data_len: u64 = tracks.iter().flat_map(|t| &t.samples).map(|s| s.size as u64).sum();
    let brand = c.brand.unwrap_or(*b"isom");
    let ftyp = bx(b"ftyp", &[&brand[..], &512u32.to_be_bytes(), &brand, b"iso2avc1mp41"].concat());
    let mdat_hdr: u64 = if data_len + 8 > u32::MAX as u64 { 16 } else { 8 };
    let co64 = data_len + 1_000_000_000 > u32::MAX as u64;
    // First pass with zero offsets gives the size of the index.
    let zero: Vec<Vec<u64>> = tracks.iter().map(|t| vec![0; t.samples.len()]).collect();
    let moov_len = moov(tracks, &zero, co64, &udta, &c).len() as u64;
    let mut pos = ftyp.len() as u64 + moov_len + mdat_hdr;
    let mut offsets = zero;
    for &(_, ti, si) in &order {
        offsets[ti][si] = pos;
        pos += tracks[ti].samples[si].size as u64;
    }
    let moov = moov(tracks, &offsets, co64, &udta, &c);
    debug_assert_eq!(moov.len() as u64, moov_len);

    let mut tmp = super::TempFile::new(path).with_context(|| format!("create a temporary file next to {}", path.display()))?;
    let mut out = BufWriter::with_capacity(1 << 20, tmp.file());
    out.write_all(&ftyp)?;
    out.write_all(&moov)?;
    if mdat_hdr == 16 {
        out.write_all(&1u32.to_be_bytes())?;
        out.write_all(b"mdat")?;
        out.write_all(&(data_len + 16).to_be_bytes())?;
    } else {
        out.write_all(&((data_len + 8) as u32).to_be_bytes())?;
        out.write_all(b"mdat")?;
    }
    for &(_, ti, si) in &order {
        let s = &data[ti].samples[si];
        match &s.src {
            Src::Mem(b) => out.write_all(b)?,
            Src::File(i, off) => out.write_all(&inputs[*i].read(*off, s.size as usize)?)?,
        }
    }
    out.flush()?;
    drop(out);
    let readable = if tracks.iter().any(|t| t.kind == Kind::Video && !t.samples.is_empty()) {
        super::decode::Video::open(tmp.path()).map(|_| ())
    } else {
        Mp4::open(tmp.path()).map(|_| ())
    };
    readable.with_context(|| format!("the new {} could not be read back, so nothing was written (an existing file there is unchanged)", path.display()))?;
    tmp.persist(path).with_context(|| format!("write {}", path.display()))?;
    Ok(pos)
}

/// A visual sample entry `fourcc` with the given child boxes (`avcC`, `hvcC`, `vpcC`, ...).
pub fn visual_entry(fourcc: &[u8; 4], width: u32, height: u32, children: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut e = W(vec![]);
    e.bytes(&[0; 6]).u16(1).u16(0).u16(0).bytes(&[0; 12]).u16(width as u16).u16(height as u16);
    e.u32(0x0048_0000).u32(0x0048_0000).u32(0).u16(1);
    let mut name = [0u8; 32];
    let n = b"retina";
    name[0] = n.len() as u8;
    name[1..1 + n.len()].copy_from_slice(n);
    e.bytes(&name).u16(0x18).u16(0xFFFF);
    for (t, b) in children {
        if *t == b"vpcC" || *t == b"dfLa" {
            // Full boxes whose body is passed without version and flags.
            e.bytes(&full(t, if *t == b"vpcC" { 1 } else { 0 }, 0, b));
        } else {
            e.bytes(&bx(t, b));
        }
    }
    bx(fourcc, &e.0)
}

/// An audio sample entry `fourcc` with the given child boxes.
pub fn audio_entry(fourcc: &[u8; 4], channels: u16, rate: u32, sample_size: u16, children: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut e = W(vec![]);
    e.bytes(&[0; 6]).u16(1).u32(0).u32(0).u16(channels).u16(sample_size).u16(0).u16(0).u32(entry_rate(rate) << 16);
    // Child bodies are given whole (a full box such as `dfLa` or `esds` with its version and
    // flags).
    for (t, b) in children {
        e.bytes(&bx(t, b));
    }
    bx(fourcc, &e.0)
}

/// The rate a version 0 audio sample entry can state (16.16 fixed point, at most 65535 Hz):
/// the rate itself, or for a higher one its greatest whole division that fits (48000 for 96
/// and 192 kHz, 44100 for 88.2 kHz), as the FLAC-in-ISOBMFF mapping asks; 65535 when there is
/// none. Readers take the real rate from the codec configuration (FLAC's STREAMINFO) and the
/// media timescale, which Retina sets to the sample rate.
pub fn entry_rate(rate: u32) -> u32 {
    if rate <= 65_535 {
        return rate;
    }
    (2..=rate / 1000).find(|k| rate % k == 0 && rate / k <= 65_535).map_or(65_535, |k| rate / k)
}

/// An `mp4a` sample entry: MPEG-4 audio (`oti` 0x40, AAC, with its AudioSpecificConfig) or
/// MPEG-1/2 layer 3 (`oti` 0x6B).
pub fn mp4a_entry(channels: u16, rate: u32, oti: u8, asc: &[u8]) -> Vec<u8> {
    fn desc(tag: u8, body: &[u8]) -> Vec<u8> {
        let n = body.len();
        let mut v = vec![tag, 0x80 | ((n >> 21) & 0x7F) as u8, 0x80 | ((n >> 14) & 0x7F) as u8, 0x80 | ((n >> 7) & 0x7F) as u8, (n & 0x7F) as u8];
        v.extend_from_slice(body);
        v
    }
    let mut dcd = vec![oti, 0x15, 0, 0, 0];
    dcd.extend_from_slice(&0u32.to_be_bytes());
    dcd.extend_from_slice(&0u32.to_be_bytes());
    if !asc.is_empty() {
        dcd.extend(desc(5, asc));
    }
    let mut es = vec![0, 0, 0];
    es.extend(desc(4, &dcd));
    es.extend(desc(6, &[2]));
    let mut esds = vec![0, 0, 0, 0];
    esds.extend(desc(3, &es));
    audio_entry(b"mp4a", channels, rate, 16, &[(b"esds", &esds)])
}

/// An `avc1` sample entry for the given parameter sets, with a `pasp` box when the sample
/// aspect ratio is not 1:1.
pub fn avc1_entry(width: u32, height: u32, sps: &[u8], pps: &[u8], sar: (u32, u32)) -> Vec<u8> {
    avc_entry(b"avc1", width, height, sps, pps, sar)
}

/// An `avc1` or `avc3` (parameter sets may also be in the samples) sample entry.
pub fn avc_entry(fourcc: &[u8; 4], width: u32, height: u32, sps: &[u8], pps: &[u8], sar: (u32, u32)) -> Vec<u8> {
    let mut avcc = W(vec![]);
    avcc.u8(1).u8(sps[1]).u8(sps[2]).u8(sps[3]).u8(0xFF).u8(0xE1).u16(sps.len() as u16).bytes(sps).u8(1).u16(pps.len() as u16).bytes(pps);
    let mut pasp = W(vec![]);
    pasp.u32(sar.0).u32(sar.1);
    if sar.0 == sar.1 {
        visual_entry(fourcc, width, height, &[(b"avcC", &avcc.0)])
    } else {
        visual_entry(fourcc, width, height, &[(b"avcC", &avcc.0), (b"pasp", &pasp.0)])
    }
}

/// An `Opus` sample entry (ISO/IEC 14496-12 + the Opus-in-ISOBMFF mapping).
pub fn opus_entry(channels: u16, input_rate: u32, preskip: u16) -> Vec<u8> {
    let mut dops = W(vec![]);
    dops.u8(0).u8(channels as u8).u16(preskip).u32(input_rate).u16(0).u8(0);
    audio_entry(b"Opus", channels, 48000, 16, &[(b"dOps", &dops.0)])
}
