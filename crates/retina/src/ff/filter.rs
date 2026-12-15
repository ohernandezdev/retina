//! Frames, pads and the filter contract shared by every filter family.
//!
//! A filter has input and output pads. The executor configures it once with the formats of its
//! inputs ([`Filter::configure`] returns the formats of its outputs), then pushes frames into
//! its input pads in presentation order ([`Filter::push`]) and tells it when an input ended
//! ([`Filter::eof`]). The filter emits frames on its output pads through [`Ctx::emit`] and
//! writes FFmpeg-style log lines through [`Ctx::info`].
//!
//! A family adds filters by writing a `static FILTERS: &[FilterDef]` and listing it in
//! [`super::registry::families`]; nothing else changes.

use super::graph::Opts;
use crate::media::frame::Yuv;
use anyhow::Result;

/// A rational number (time bases, frame rates, aspect ratios).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Q {
    pub num: i64,
    pub den: i64,
}

impl Q {
    pub const fn new(num: i64, den: i64) -> Q {
        Q { num, den }
    }
    pub fn f(&self) -> f64 {
        if self.den == 0 {
            f64::NAN
        } else {
            self.num as f64 / self.den as f64
        }
    }
    pub fn inv(&self) -> Q {
        Q { num: self.den, den: self.num }
    }
    /// The nearest rational with a denominator up to `max_den` (av_d2q).
    pub fn from_f64(x: f64, max_den: i64) -> Q {
        if !x.is_finite() {
            return Q::new(0, 0);
        }
        // Continued fractions.
        let (mut h0, mut h1, mut k0, mut k1) = (0i64, 1i64, 1i64, 0i64);
        let mut v = x;
        for _ in 0..64 {
            let a = v.floor();
            let (h2, k2) = (a as i64 * h1 + h0, a as i64 * k1 + k0);
            if k2 > max_den || k2 <= 0 {
                break;
            }
            (h0, h1, k0, k1) = (h1, h2, k1, k2);
            let r = v - a;
            if r.abs() < 1e-12 {
                break;
            }
            v = 1.0 / r;
        }
        if k1 == 0 {
            return Q::new(x.round() as i64, 1);
        }
        Q::new(h1, k1).reduce()
    }
    pub fn reduce(self) -> Q {
        fn gcd(a: i64, b: i64) -> i64 {
            if b == 0 {
                a.abs()
            } else {
                gcd(b, a % b)
            }
        }
        let g = gcd(self.num, self.den).max(1);
        let s = if self.den < 0 { -1 } else { 1 };
        Q::new(s * self.num / g, s * self.den / g)
    }
}

impl std::fmt::Display for Q {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

/// Convert a timestamp between time bases, rounding to nearest (av_rescale_q).
pub fn rescale(ts: i64, from: Q, to: Q) -> i64 {
    let n = ts as i128 * from.num as i128 * to.den as i128;
    let d = from.den as i128 * to.num as i128;
    if d == 0 {
        return 0;
    }
    let (q, r) = (n / d, n % d);
    // Round half away from zero (AV_ROUND_NEAR_INF).
    if 2 * r.abs() >= d.abs() {
        (q + if (n < 0) ^ (d < 0) { -1 } else { 1 }) as i64
    } else {
        q as i64
    }
}

/// `av_ts2timestr` (FFmpeg 7.1+): seconds with six decimals (more below one second: five
/// significant), trailing zeros and point removed.
pub fn ts_str(ts: i64, tb: Q) -> String {
    let v = ts as f64 * tb.f();
    if v == 0.0 || !v.is_finite() {
        return if v.is_finite() { "0".into() } else { g6(v) };
    }
    let lg = v.abs().log10().floor();
    let prec = if lg < 0.0 { (5.0 - lg) as usize } else { 6 };
    trim_zeros(&format!("{v:.prec$}"))
}

/// C's `%.6g`.
pub fn g6(x: f64) -> String {
    gfmt(x, 6)
}

/// C's `%.<p>g`.
pub fn gfmt(x: f64, p: usize) -> String {
    if x == 0.0 {
        return if x.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    if !x.is_finite() {
        return if x.is_nan() {
            "nan".into()
        } else if x > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let p = p.max(1);
    let e = x.abs().log10().floor() as i32;
    // Rounding can carry into the next power of ten.
    let s = format!("{:.*e}", p - 1, x);
    let (mant, exp) = s.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap_or(e);
    if exp < -4 || exp >= p as i32 {
        let mant = trim_zeros(mant);
        format!("{mant}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    } else {
        let dec = (p as i32 - 1 - exp).max(0) as usize;
        trim_zeros(&format!("{x:.dec$}"))
    }
}

fn trim_zeros(s: &str) -> String {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s.to_string()
    }
}

/// Pixel layouts a video frame can carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pix {
    Yuv420p,
    Rgb24,
    Rgba,
    Gray,
}

impl Pix {
    pub fn name(&self) -> &'static str {
        match self {
            Pix::Yuv420p => "yuv420p",
            Pix::Rgb24 => "rgb24",
            Pix::Rgba => "rgba",
            Pix::Gray => "gray",
        }
    }
    pub fn parse(s: &str) -> Option<Pix> {
        Some(match s {
            "yuv420p" | "yuvj420p" => Pix::Yuv420p,
            "rgb24" => Pix::Rgb24,
            "rgba" => Pix::Rgba,
            "gray" | "gray8" | "y8" => Pix::Gray,
            _ => return None,
        })
    }
}

/// Picture data of a video frame.
#[derive(Clone, Debug)]
pub enum Img {
    /// Planar 4:2:0, limited range unless the stream says full.
    Yuv(Yuv),
    /// Packed 8-bit RGB (`bytes = w*h*3`) or RGBA (`w*h*4`), or gray (`w*h`).
    Packed { pix: Pix, w: usize, h: usize, data: Vec<u8> },
}

impl Img {
    pub fn w(&self) -> usize {
        match self {
            Img::Yuv(y) => y.w,
            Img::Packed { w, .. } => *w,
        }
    }
    pub fn h(&self) -> usize {
        match self {
            Img::Yuv(y) => y.h,
            Img::Packed { h, .. } => *h,
        }
    }
    pub fn pix(&self) -> Pix {
        match self {
            Img::Yuv(_) => Pix::Yuv420p,
            Img::Packed { pix, .. } => *pix,
        }
    }
}

/// The picture sizes FFmpeg accepts (av_image_check_size, measured: 16000x16000 passes,
/// 16384x16384 does not): both sides at least 1 and `(w + 128) * (h + 128)` below
/// `INT_MAX / 8`. Every source and every filter output is held to it before a frame is made,
/// so a hostile size fails at once instead of allocating gigabytes.
pub fn check_picture_size(w: usize, h: usize) -> Result<()> {
    if w == 0 || h == 0 || (w as u64).saturating_add(128).saturating_mul((h as u64).saturating_add(128)) >= (i32::MAX / 8) as u64 {
        anyhow::bail!("Picture size {w}x{h} is invalid");
    }
    Ok(())
}

/// Video stream format on a pad.
#[derive(Clone, Debug, PartialEq)]
pub struct VInfo {
    pub w: usize,
    pub h: usize,
    pub pix: Pix,
    /// Time base of the frames' `pts`.
    pub tb: Q,
    /// Nominal frame rate (0/1 when unknown or variable).
    pub fps: Q,
    pub sar: Q,
    /// Colour: full range and the matrix (1 = BT.709, 5/6 = BT.601, 9 = BT.2020).
    pub full_range: bool,
    pub matrix: u32,
    /// Chroma sited left (H.264/HEVC 4:2:0, FFmpeg's `cl:left`); unspecified otherwise.
    pub chroma_left: bool,
    /// Bits per sample of the source pictures (10 for a 10-bit decode; Retina's frames hold
    /// 8 bits): FFmpeg would carry the extra bits to an output that keeps them.
    pub depth: u32,
    /// Chroma of the source pictures: 1 4:2:0, 2 4:2:2, 3 4:4:4 (Retina's frames hold 4:2:0).
    pub chroma: u8,
    /// RGBA pictures of a yuva420p source (VP8/VP9 decoded with its alpha): what FFmpeg would
    /// carry as yuva420p, so a raw output with no -pix_fmt writes that.
    pub yuva: bool,
    /// The pixel format a `format` filter asked for, when `pix` is only how Retina holds it
    /// (bgr24 as RGB, nv12 as planar 4:2:0), with the `pix` it was asked on: a raw output with
    /// no -pix_fmt writes that format, as FFmpeg does.
    pub named: Option<(&'static str, Pix)>,
    /// Made inside the graph by a source that adapts to what reads it (`color`): FFmpeg's format
    /// negotiation then gives it the range, matrix and depth of the real stream beside it
    /// (concat).
    pub negotiable: bool,
    /// Primaries and transfer (ISO/IEC 23091-2) that `setparams` states, for the output's tags.
    pub prim_trc: (Option<u8>, Option<u8>),
}

impl VInfo {
    /// What the source's pictures hold when that is more than Retina's 8-bit 4:2:0: FFmpeg would
    /// keep it.
    pub fn reduced(&self) -> Option<String> {
        let chroma = match self.chroma {
            2 => "4:2:2",
            3 => "4:4:4",
            _ => "4:2:0",
        };
        let kind = match self.pix {
            Pix::Yuv420p => chroma,
            Pix::Rgb24 => "RGB",
            Pix::Rgba => "RGBA",
            Pix::Gray => "gray",
        };
        (self.depth > 8 || (self.pix == Pix::Yuv420p && self.chroma > 1)).then(|| format!("{}-bit {kind}", self.depth))
    }
}

/// Audio stream format on a pad: interleaved f32 at `rate`, time base 1/rate unless said.
#[derive(Clone, Debug, PartialEq)]
pub struct AInfo {
    pub rate: u32,
    pub channels: usize,
    pub tb: Q,
    /// The sample format FFmpeg would carry on this pad. Frames always hold f32 (integer
    /// formats scaled to -1..1); filters that report sample values in the format's own units
    /// (astats) or depend on it read this.
    pub fmt: SampleFmt,
}

/// FFmpeg sample formats, packed or planar alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SampleFmt {
    U8,
    S16,
    S32,
    #[default]
    Flt,
    Dbl,
}

impl SampleFmt {
    /// The format a decoder of `codec` outputs (FFmpeg's native decoders).
    pub fn of_codec(codec: &str, bits: u32) -> SampleFmt {
        match codec {
            "pcm_u8" => SampleFmt::U8,
            "pcm_s8" | "pcm_s16le" | "pcm_s16be" | "pcm_alaw" | "pcm_mulaw" => SampleFmt::S16,
            "pcm_s24le" | "pcm_s24be" | "pcm_s32le" | "pcm_s32be" => SampleFmt::S32,
            "pcm_f64le" | "pcm_f64be" => SampleFmt::Dbl,
            "flac" | "alac" => {
                if bits > 16 {
                    SampleFmt::S32
                } else {
                    SampleFmt::S16
                }
            }
            _ => SampleFmt::Flt,
        }
    }
    pub fn is_float(&self) -> bool {
        matches!(self, SampleFmt::Flt | SampleFmt::Dbl)
    }
    pub fn parse(s: &str) -> Option<SampleFmt> {
        Some(match s.trim_end_matches('p') {
            "u8" => SampleFmt::U8,
            "s16" => SampleFmt::S16,
            "s32" | "s64" => SampleFmt::S32,
            "flt" => SampleFmt::Flt,
            "dbl" => SampleFmt::Dbl,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PadInfo {
    V(VInfo),
    A(AInfo),
}

impl PadInfo {
    pub fn media(&self) -> Media {
        match self {
            PadInfo::V(_) => Media::Video,
            PadInfo::A(_) => Media::Audio,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Media {
    Video,
    Audio,
}

impl Media {
    pub fn letter(&self) -> char {
        match self {
            Media::Video => 'v',
            Media::Audio => 'a',
        }
    }
}

#[derive(Clone, Debug)]
pub struct VFrame {
    pub pts: i64,
    /// Duration in the pad's time base (0 when unknown).
    pub dur: i64,
    pub img: Img,
    /// A key frame of its source (showinfo's `iskey`).
    pub key: bool,
    /// Frame metadata (`lavfi.scd.score`, ...), as FFmpeg's `metadata` filter sees it.
    pub meta: Vec<(String, String)>,
    /// H.264/HEVC "user data unregistered" SEI side data (UUID, payload); read only while
    /// [`WANT_SEI`] is set.
    pub sei: Vec<([u8; 16], Vec<u8>)>,
    /// The scene score's mean absolute luma difference against the previous picture of the
    /// source, computed beside the decoder for a first filter that asked for it
    /// ([`Filter::scene_from_source`]); NaN: no previous picture of the same size. That
    /// filter takes it, so it never reaches another one.
    pub mafd: Option<f64>,
}

/// Set when a graph prints frame side data (showinfo): sources then read the SEI messages.
pub static WANT_SEI: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Clone, Debug)]
pub struct AFrame {
    /// In the pad's time base (1/rate by default).
    pub pts: i64,
    pub data: Vec<f32>,
    pub channels: usize,
    pub meta: Vec<(String, String)>,
}

impl AFrame {
    pub fn samples(&self) -> usize {
        self.data.len() / self.channels.max(1)
    }
}

#[derive(Clone, Debug)]
pub enum Frame {
    V(VFrame),
    A(AFrame),
}

/// What a filter can do while it runs: emit frames, log, stop early.
pub struct Ctx<'a> {
    pub(crate) out: &'a mut Vec<(usize, Frame)>,
    /// The instance's log name: `Parsed_<name>_<index>`, or its class name for filters that log
    /// under it (`[scdet @ 0x...]`).
    pub(crate) label: &'a str,
    pub(crate) addr: u64,
    pub(crate) class: &'a str,
    pub(crate) level: i32,
    pub(crate) json: Option<&'a mut Vec<serde_json::Value>>,
}

/// Log levels (FFmpeg's numbers).
pub const QUIET: i32 = -8;
pub const ERROR: i32 = 16;
pub const WARNING: i32 = 24;
pub const INFO: i32 = 32;
pub const VERBOSE: i32 = 40;

impl Ctx<'_> {
    pub fn emit(&mut self, pad: usize, f: Frame) {
        self.out.push((pad, f));
    }
    /// A log line under the instance name (`[Parsed_showinfo_2 @ 0x...] ...`).
    pub fn info(&mut self, msg: &str) {
        if self.level >= INFO {
            eprintln!("[{} @ 0x{:012x}] {msg}", self.label, self.addr);
        }
    }
    /// A log line under the filter's class name (`[blackdetect @ 0x...] ...`).
    pub fn info_class(&mut self, msg: &str) {
        if self.level >= INFO {
            eprintln!("[{} @ 0x{:012x}] {msg}", self.class, self.addr + 0x40);
        }
    }
    pub fn warn(&mut self, msg: &str) {
        if self.level >= WARNING {
            eprintln!("[{} @ 0x{:012x}] {msg}", self.label, self.addr);
        }
    }
    /// A structured event for `-retina_json` (detector results).
    pub fn event(&mut self, v: serde_json::Value) {
        if let Some(j) = self.json.as_deref_mut() {
            j.push(v);
        }
    }
}

/// A filter instance.
/// The time a stream ends, in a time base.
pub type End = (i64, Q);

pub trait Filter: Send {
    /// Media of each input pad.
    fn inputs(&self) -> Vec<Media>;
    /// Media of each output pad.
    fn outputs(&self) -> Vec<Media>;
    /// Given the formats of the inputs, the formats of the outputs.
    fn configure(&mut self, inputs: &[PadInfo]) -> Result<Vec<PadInfo>>;
    fn push(&mut self, pad: usize, frame: Frame, ctx: &mut Ctx) -> Result<()>;
    /// Input `pad` ended. Filters that hold frames emit them here.
    fn eof(&mut self, _pad: usize, _ctx: &mut Ctx) -> Result<()> {
        Ok(())
    }
    /// Whether what [`Filter::pull`] produces has no end of its own (apad without a length):
    /// something downstream has to stop it.
    fn endless(&self) -> bool {
        true
    }
    /// After its inputs ended, a filter that keeps producing (apad without a length) emits
    /// its next frame here; called while something downstream still wants frames. A generator
    /// (see [`Filter::pending`]) emits the frame it announced. Returns false when it has
    /// nothing more.
    fn pull(&mut self, _ctx: &mut Ctx) -> Result<bool> {
        Ok(false)
    }
    /// Whether the last push or eof left frames to emit: a filter that would otherwise emit a
    /// huge burst at once (fps repeating one picture thousands of times) emits a bounded
    /// chunk, and the executor calls [`Filter::resume`] once the frames already emitted went
    /// downstream, until this is false. Memory then stays at a few chunks.
    fn backlog(&self) -> bool {
        false
    }
    /// Which of the outputs are linked to something, told once before the first frame.
    fn connected(&mut self, _outputs: &[bool]) {}
    /// Emit the next chunk of the backlog (see [`Filter::backlog`]).
    fn resume(&mut self, _ctx: &mut Ctx) -> Result<()> {
        Ok(())
    }
    /// When input `pad` ended, told before [`Filter::eof`]: the end of its stream, which can be
    /// well after its last frame (`select` drops frames, not time). `None`: not known, the
    /// last frame's end counts.
    fn ends_at(&mut self, _pad: usize, _t: Option<End>) {}
    /// When the output ends, from the inputs' ends. A filter that keeps the timeline passes
    /// its input's end on.
    fn end_time(&mut self, ends: &[Option<End>]) -> Option<End> {
        match ends {
            [t] => *t,
            _ => None,
        }
    }
    /// After every input ended and every eof ran: final reports (volumedetect's summary).
    fn finish(&mut self, _ctx: &mut Ctx) -> Result<()> {
        Ok(())
    }
    /// A per-frame, stateless video transform the executor may run on the decoder's worker
    /// threads (scale, crop, format). None for everything else.
    fn as_map(&self) -> Option<&dyn MapFilter> {
        None
    }
    /// Whether the filter will emit nothing more whatever it receives (trim past its end,
    /// tile after its last sheet with `-frames`), so inputs can stop decoding.
    fn done(&self) -> bool {
        false
    }
    /// Plan-time pushdown, for a filter fed straight by a video input. `frames` lists the
    /// timestamp (in the input pad's time base) and key flag of every frame the input would
    /// deliver. Returns which of them the filter needs, and whether it must then pass the
    /// frames it gets through unchanged (its decision was made here: select, trim). The
    /// decoder then skips what is not needed, whole GOPs at a time.
    fn pushdown(&mut self, _frames: &[(i64, bool)]) -> Option<(Vec<bool>, bool)> {
        None
    }
    /// One frame out for each frame in, at the same time (drawtext, crop, format, ...): an
    /// output's `-frames:v N` then needs only the first N input frames.
    /// One frame out for every N frames in, from the first (tile without overlap): an output's
    /// `-frames:v M` then needs only the first M * N input frames.
    fn inputs_per_output(&self) -> Option<usize> {
        None
    }
    fn one_to_one(&self) -> bool {
        false
    }
    /// Changes only the timing or the colour tags, emits a frame for each one in (or more), and
    /// never makes pictures of its own (settb, setpts, setparams, null, tpad in clone mode, fps
    /// to an equal or higher rate). A stateless map ([`Filter::as_map`]) that follows it may
    /// then run before it, on the decoder's threads, with the same output.
    fn commutes_with_maps(&self) -> bool {
        false
    }
    /// Each output frame is made from its input frame alone (pixels, timestamp, flags), one for
    /// one at the same timestamp and time base, with nothing carried from frame to frame (no
    /// frame count, no expression registers): dropping a frame before it gives what dropping
    /// it after it gives. A decision on timestamps after it (fps, select on t or n, trim) may
    /// then be planned at the decoder ([`Filter::pushdown`]), so the frames it drops are not
    /// decoded or drawn on. Stateless maps are.
    fn per_frame(&self) -> bool {
        self.as_map().is_some()
    }
    /// Neither reads nor changes the pictures (select without scene, fps, trim, setpts, null):
    /// they may arrive at another size than the pad declares.
    fn picture_blind(&self) -> bool {
        false
    }
    /// Plan-time, for a first filter fed straight by a decoder: the filter scores scene changes
    /// on the pictures it gets (select with `scene`) and accepts the score from the source
    /// instead ([`VFrame::mafd`], computed on the decoder's worker threads from the decoded
    /// samples). Returns whether it does.
    fn scene_from_source(&mut self) -> bool {
        false
    }
    /// Reads only the luma plane of the pictures it gets (scdet, blackdetect), and passes them
    /// on unchanged.
    fn reads_luma_only(&self) -> bool {
        false
    }
    /// Plan-time: nothing after this filter reads chroma (only luma readers and picture-blind
    /// filters up to a null output). A filter that can then skip its chroma work (scale)
    /// returns true; the chroma it emits is then neutral grey, never read.
    fn luma_only(&mut self) -> bool {
        false
    }
    /// The size every picture is scaled to (scale, once configured): a hardware decoder may
    /// scale toward it on the GPU first.
    fn scales_to(&self) -> Option<(usize, usize)> {
        None
    }
    /// A generator (a source with no inputs, or loop/tpad after their input ended): the time
    /// in seconds of the next frame it would emit, None when it has nothing more. The executor
    /// schedules generators with the inputs by timestamp and calls [`Filter::pull`] for the frame.
    fn pending(&self) -> Option<f64> {
        None
    }
    /// Input `pad` wants no more frames (an input feeding only closed pads stops decoding).
    fn closed(&self, _pad: usize) -> bool {
        false
    }
    /// Whether input `pad` should get frames now (concat: only the current segment; xfade:
    /// the second input from the offset). The executor prefers other inputs meanwhile, so the
    /// waiting input is not decoded ahead into memory; when every input waits it goes on anyway.
    fn wants(&self, _pad: usize) -> bool {
        true
    }
    /// For a filter with several inputs: at most how many frames of input `pad` its first
    /// `out_frames` output frames use (an output's `-frames:v N` then reaches that decoder).
    fn input_frames_for(&self, _pad: usize, _out_frames: u64) -> Option<u64> {
        None
    }
}

/// A stateless video transform, safe to run on several frames at once.
pub trait MapFilter: Sync + Send {
    fn map(&self, f: VFrame) -> Result<VFrame>;
    /// The same transform read straight from a decoder's planes (saves copying a full-size
    /// picture first). None: not offered; the frame is copied and `map` is used.
    fn map_planes(&self, _p: &crate::media::frame::Planes) -> Option<Result<Img>> {
        None
    }
    /// What `map_planes` reads of the decoder's planes: (luma, chroma). The decoder may then
    /// leave the other planes unconverted.
    fn reads(&self) -> (bool, bool) {
        (true, true)
    }
}

/// Context given to a filter's constructor.
pub struct Env<'a> {
    /// Instance index in the whole graph (`Parsed_<name>_<index>`).
    pub index: usize,
    /// Number of inputs connected by labels, for filters whose pad count is an option.
    pub linked_inputs: usize,
    pub _p: std::marker::PhantomData<&'a ()>,
}

/// A registered filter.
pub struct FilterDef {
    pub name: &'static str,
    /// One line for the "supported filters" list.
    pub help: &'static str,
    /// Option names that positional values map to, in order (FFmpeg's shorthand).
    pub shorthand: &'static [&'static str],
    /// Every option name the filter accepts (aliases included). Others are refused.
    pub options: &'static [&'static str],
    /// Media of the default pads, for the supported list ("V->V", "A->A", "VV->V", ...).
    pub pads: &'static str,
    pub make: fn(&Opts, &Env) -> Result<Box<dyn Filter>>,
}

#[cfg(test)]
mod size_tests {
    use super::check_picture_size;
    /// FFmpeg's av_image_check_size, measured on the ffmpeg binary: 16000x16000 is a picture,
    /// 16384x16384 is not.
    #[test]
    fn picture_size_rule() {
        for (w, h) in [(1, 1), (16000, 16000), (7680, 4320), (1, 2_000_000), (2_000_000, 1)] {
            assert!(check_picture_size(w, h).is_ok(), "{w}x{h}");
        }
        for (w, h) in [(0, 1), (1, 0), (16384, 16384), (40000, 40000), (100_000, 100_000), (usize::MAX, usize::MAX)] {
            assert_eq!(check_picture_size(w, h).unwrap_err().to_string(), format!("Picture size {w}x{h} is invalid"));
        }
    }
}
